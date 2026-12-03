use keyvalues_parser::{Obj, Value};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    env,
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Write},
    path::{Component, Path, PathBuf},
};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY},
};

const TARKOV_EXE: &str = "EscapeFromTarkov.exe";
const BATTLESTATE_SOURCE: &str = "Battlestate Games";
pub const MANUAL_SOURCE: &str = "Вручную";

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Game {
    pub name: String,
    pub source: String,
    pub directory: PathBuf,
    pub executable: Option<PathBuf>,
}

impl Game {
    pub fn confirmed_executable(&self) -> Option<&Path> {
        // A launcher manifest can point at a bootstrapper instead of the game.
        match self.source.as_str() {
            MANUAL_SOURCE | BATTLESTATE_SOURCE => self.executable.as_deref(),
            _ => None,
        }
    }
}

pub fn data_dir() -> io::Result<PathBuf> {
    env::var_os("LOCALAPPDATA")
        .filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(path).join("FrameCore"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Windows не вернула LOCALAPPDATA"))
}

fn manual_path() -> io::Result<PathBuf> {
    Ok(data_dir()?.join("games.json"))
}

pub fn read_manual() -> io::Result<Vec<Game>> {
    match File::open(manual_path()?) {
        Ok(file) => Ok(serde_json::from_reader(file)?),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}

pub fn add_manual(game: Game) -> io::Result<()> {
    let dir = data_dir()?;
    fs::create_dir_all(&dir)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("games.lock"))?;
    lock.try_lock()?;
    let mut games = read_manual()?;
    games.retain(|existing| existing.executable != game.executable);
    games.push(game);
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    let mut writer = BufWriter::new(file.as_file_mut());
    serde_json::to_writer_pretty(&mut writer, &games)?;
    writer.flush()?;
    drop(writer);
    file.as_file().sync_all()?;
    file.persist(manual_path()?)?;
    Ok(())
}

pub fn exe_path(text: &str) -> Option<PathBuf> {
    let path = Path::new(text.trim().trim_matches('"'));
    if !path.is_absolute() || !path.extension()?.eq_ignore_ascii_case("exe") || !path.is_file() {
        return None;
    }
    Some(path.to_path_buf())
}

pub fn discover() -> (Vec<Game>, Option<String>) {
    let mut games = steam();
    games.extend(epic());
    games.extend(tarkov());
    let error = match read_manual() {
        Ok(manual) => {
            games.extend(manual);
            None
        }
        Err(err) => Some(format!("Не удалось прочитать сохранённые игры: {err}")),
    };
    games.sort_by_cached_key(|game| (game.name.to_lowercase(), game.source.clone()));
    (games, error)
}

fn last<'a, 'text>(object: &'a Obj<'text>, key: &str) -> Option<&'a Value<'text>> {
    object.get(key)?.last()
}

fn read_vdf(path: &Path) -> Option<Value<'static>> {
    let text = fs::read_to_string(path).ok()?;
    let parsed = keyvalues_parser::parse(text.trim_start_matches('\u{feff}')).ok()?;
    Some(parsed.into_owned().value)
}

fn steam() -> Vec<Game> {
    let roots = [
        (
            HKEY_CURRENT_USER,
            r"Software\Valve\Steam",
            "SteamPath",
            KEY_READ,
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Valve\Steam",
            "InstallPath",
            KEY_READ | KEY_WOW64_32KEY,
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Valve\Steam",
            "InstallPath",
            KEY_READ | KEY_WOW64_64KEY,
        ),
    ];
    let mut libraries = BTreeSet::new();
    for (hive, key, value, flags) in roots {
        let Some(root) = RegKey::predef(hive)
            .open_subkey_with_flags(key, flags)
            .ok()
            .and_then(|key| key.get_value::<String, _>(value).ok())
            .map(PathBuf::from)
        else {
            continue;
        };
        if let Some(folders) = read_vdf(&root.join("steamapps/libraryfolders.vdf"))
            && let Some(folders) = folders.get_obj()
        {
            for (key, values) in folders.iter() {
                if key.parse::<u32>().is_ok() {
                    for value in values {
                        let path = value
                            .get_str()
                            .or_else(|| last(value.get_obj()?, "path")?.get_str());
                        if let Some(path) = path {
                            libraries.insert(PathBuf::from(path).join("steamapps"));
                        }
                    }
                }
            }
        }
        libraries.insert(root.join("steamapps"));
    }

    libraries
        .into_iter()
        .filter_map(|folder| fs::read_dir(folder).ok())
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let filename = path.file_name()?.to_str()?;
            if !filename.starts_with("appmanifest_") || !filename.ends_with(".acf") {
                return None;
            }
            let value = read_vdf(&path)?;
            let manifest = value.get_obj()?;
            let name = last(manifest, "name")?.get_str()?.to_owned();
            let leaf = last(manifest, "installdir")?.get_str()?;
            let [Component::Normal(leaf)] = Path::new(leaf).components().collect::<Vec<_>>()[..]
            else {
                return None;
            };
            let directory = path.parent()?.join("common").join(leaf);
            directory.is_dir().then_some(Game {
                name,
                directory,
                source: "Steam".into(),
                executable: None,
            })
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct EpicManifest {
    display_name: String,
    install_location: PathBuf,
    launch_executable: PathBuf,
}

fn epic() -> Vec<Game> {
    let Some(program_data) = env::var_os("ProgramData") else {
        return Vec::new();
    };
    let manifests = PathBuf::from(program_data).join("Epic/EpicGamesLauncher/Data/Manifests");
    let Ok(entries) = fs::read_dir(manifests) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension()? != "item" {
                return None;
            }
            let text = fs::read_to_string(path).ok()?;
            let manifest: EpicManifest =
                serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
            let executable = manifest.install_location.join(manifest.launch_executable);
            let executable = executable.is_file().then_some(executable);
            manifest.install_location.is_dir().then_some(Game {
                name: manifest.display_name,
                directory: manifest.install_location,
                source: "Epic Games".into(),
                executable,
            })
        })
        .collect()
}

fn tarkov() -> Vec<Game> {
    let mut directories = BTreeSet::new();
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        for view in [KEY_WOW64_32KEY, KEY_WOW64_64KEY] {
            let reg = RegKey::predef(hive);
            let uninstall = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
            if let Ok(entries) = reg.open_subkey_with_flags(uninstall, KEY_READ | view) {
                for name in entries.enum_keys().filter_map(Result::ok) {
                    let Ok(key) = entries.open_subkey(&name) else {
                        continue;
                    };
                    let title: String = key.get_value("DisplayName").unwrap_or_default();
                    if title.eq_ignore_ascii_case("Escape from Tarkov")
                        && let Ok(path) = key.get_value::<String, _>("InstallLocation")
                    {
                        directories.insert(PathBuf::from(path.trim_matches('"')));
                    }
                }
            }
        }
    }
    if let Some(drive) = env::var_os("SystemDrive") {
        let mut default_path = drive;
        default_path.push(r"\Battlestate Games\EFT");
        directories.insert(PathBuf::from(default_path));
    }
    directories
        .into_iter()
        .filter_map(|directory| {
            let executable = directory.join(TARKOV_EXE);
            (directory.is_absolute() && executable.is_file()).then_some(Game {
                name: "Escape from Tarkov".into(),
                directory,
                source: BATTLESTATE_SOURCE.into(),
                executable: Some(executable),
            })
        })
        .collect()
}
