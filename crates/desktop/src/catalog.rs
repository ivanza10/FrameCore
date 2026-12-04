use crate::game_folders;
use keyvalues_parser::{Obj, Value};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeSet,
    env,
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Read, Write},
    path::{Component, Path, PathBuf},
};
use windows_sys::Win32::{
    Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives},
    System::WindowsProgramming::DRIVE_FIXED,
};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY},
};

const BATTLESTATE_SOURCE: &str = "Battlestate Games";
pub const MANUAL_SOURCE: &str = "Вручную";
const FOLDER_SOURCE: &str = "Папка с играми";
const STEAM_SOURCE: &str = "Steam";
const GOG_SOURCE: &str = "GOG";
const UBISOFT_SOURCE: &str = "Ubisoft Connect";
const ROCKSTAR_SOURCE: &str = "Rockstar Games";
const STEAM_REDISTRIBUTABLES: &str = "228980";
const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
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
            MANUAL_SOURCE | BATTLESTATE_SOURCE | FOLDER_SOURCE | STEAM_SOURCE | GOG_SOURCE
            | UBISOFT_SOURCE | ROCKSTAR_SOURCE => self.executable.as_deref(),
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

fn read_list<T: DeserializeOwned>(file: &str) -> io::Result<Vec<T>> {
    match File::open(data_dir()?.join(file)) {
        Ok(file) => Ok(serde_json::from_reader(file)?),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}

fn update_list<T: DeserializeOwned + Serialize>(
    filename: &str,
    update: impl FnOnce(&mut Vec<T>),
) -> io::Result<()> {
    let dir = data_dir()?;
    fs::create_dir_all(&dir)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(Path::new(filename).with_extension("lock")))?;
    lock.try_lock()?;
    let mut values = read_list(filename)?;
    update(&mut values);
    let mut file = tempfile::NamedTempFile::new_in(&dir)?;
    let mut writer = BufWriter::new(file.as_file_mut());
    serde_json::to_writer_pretty(&mut writer, &values)?;
    writer.flush()?;
    drop(writer);
    file.as_file().sync_all()?;
    file.persist(dir.join(filename))?;
    Ok(())
}

pub fn add_manual(game: Game) -> io::Result<()> {
    update_list("games.json", |games: &mut Vec<Game>| {
        games.retain(|existing| existing.executable != game.executable);
        games.push(game);
    })
}

pub fn remove_manual(game: &Game) -> io::Result<()> {
    update_list("games.json", |games: &mut Vec<Game>| {
        games.retain(|entry| entry != game);
    })
}

pub fn add_folder(text: &str) -> io::Result<()> {
    let path = Path::new(text.trim().trim_matches('"'));
    if !path.is_absolute() || !path.is_dir() || path.parent().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            r"Укажите существующую папку с играми, например D:\Games.",
        ));
    }
    let canonical = path.canonicalize()?;
    if canonical.parent().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Укажите папку внутри диска.",
        ));
    }
    update_list("game-folders.json", |folders: &mut Vec<PathBuf>| {
        if !folders
            .iter()
            .any(|folder| folder.canonicalize().ok().as_ref() == Some(&canonical))
        {
            folders.push(path.to_path_buf());
        }
    })
}

pub fn remove_folder(path: &Path) -> io::Result<()> {
    update_list("game-folders.json", |folders: &mut Vec<PathBuf>| {
        folders.retain(|folder| folder != path)
    })
}

pub fn exe_path(text: &str) -> Option<PathBuf> {
    let path = Path::new(text.trim().trim_matches('"'));
    if !path.is_absolute() || !path.extension()?.eq_ignore_ascii_case("exe") || !path.is_file() {
        return None;
    }
    Some(path.to_path_buf())
}

pub struct Inventory {
    pub games: Vec<Game>,
    pub manual: Vec<Game>,
    pub folders: Vec<PathBuf>,
    pub error: Option<String>,
}

pub fn discover() -> Inventory {
    let mut games = battlestate();
    let mut errors = Vec::new();
    let mut manual = match read_list::<Game>("games.json") {
        Ok(manual) => manual,
        Err(err) => {
            errors.push(format!("Не удалось прочитать сохранённые игры: {err}"));
            Vec::new()
        }
    };
    games.extend(manual.iter().cloned());
    games.extend(steam());
    games.extend(epic());
    games.extend(gog());
    games.extend(ubisoft());
    games.extend(rockstar());
    let folders = match read_list::<PathBuf>("game-folders.json") {
        Ok(folders) => folders,
        Err(err) => {
            errors.push(format!("Не удалось прочитать папки с играми: {err}"));
            Vec::new()
        }
    };
    for folder in &folders {
        if folder.is_absolute() && folder.parent().is_some() {
            games.extend(
                game_folders::find_executables(folder)
                    .into_iter()
                    .filter_map(folder_game),
            );
        }
    }
    let mut known = BTreeSet::new();
    games.retain(|game| {
        let location = game.executable.as_ref().unwrap_or(&game.directory);
        known.insert(location.canonicalize().unwrap_or_else(|_| location.clone()))
    });
    games.sort_by_cached_key(|game| (game.name.to_lowercase(), game.source.clone()));
    manual.sort_by_cached_key(|game| game.name.to_lowercase());
    let error = (!errors.is_empty()).then(|| errors.join("\n"));
    Inventory {
        games,
        manual,
        folders,
        error,
    }
}

fn folder_game(executable: PathBuf) -> Option<Game> {
    let filename = executable.file_name()?;
    let directory = executable.parent()?.to_path_buf();
    let battlestate = game_folders::battlestate_name(filename);
    let (name, source) = match battlestate {
        Some(name) => (name.to_owned(), BATTLESTATE_SOURCE),
        None => (
            executable.file_stem()?.to_string_lossy().into_owned(),
            FOLDER_SOURCE,
        ),
    };
    Some(Game {
        name,
        source: source.into(),
        directory,
        executable: Some(executable),
    })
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
            let app_id = filename
                .strip_prefix("appmanifest_")?
                .strip_suffix(".acf")?;
            if app_id == STEAM_REDISTRIBUTABLES {
                return None;
            }
            let value = read_vdf(&path)?;
            let manifest = value.get_obj()?;
            let name = last(manifest, "name")?.get_str()?.to_owned();
            if name.eq_ignore_ascii_case("Steamworks Common Redistributables") {
                return None;
            }
            let leaf = last(manifest, "installdir")?.get_str()?;
            let [Component::Normal(leaf)] = Path::new(leaf).components().collect::<Vec<_>>()[..]
            else {
                return None;
            };
            let directory = path.parent()?.join("common").join(leaf);
            let executable = game_folders::known_steam_executable(app_id, &directory)
                .or_else(|| game_folders::packaged_player(&directory));
            directory.is_dir().then_some(Game {
                name,
                directory,
                source: STEAM_SOURCE.into(),
                executable,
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

fn registered_games(path: &str, read: impl Fn(&str, &RegKey) -> Option<Game>) -> Vec<Game> {
    let mut matches = Vec::new();
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        for view in [KEY_WOW64_32KEY, KEY_WOW64_64KEY] {
            let flags = KEY_READ | view;
            let Ok(entries) = RegKey::predef(hive).open_subkey_with_flags(path, flags) else {
                continue;
            };
            for name in entries.enum_keys().filter_map(Result::ok) {
                if let Ok(key) = entries.open_subkey_with_flags(&name, flags)
                    && let Some(game) = read(&name, &key)
                {
                    matches.push(game);
                }
            }
        }
    }
    matches
}

fn installed_directory(key: &RegKey, value: &str) -> Option<PathBuf> {
    let value: String = key.get_value(value).ok()?;
    let directory = Path::new(value.trim().trim_matches('"'));
    if !local_drive_path(directory) {
        return None;
    }
    let directory = directory.canonicalize().ok()?;
    let windows = PathBuf::from(env::var_os("SystemRoot")?)
        .canonicalize()
        .ok()?;
    (local_drive_path(&directory)
        && directory.parent().is_some()
        && directory.is_dir()
        && !directory.starts_with(windows))
    .then_some(directory)
}

fn local_drive_path(path: &Path) -> bool {
    let mut components = path.components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Prefix(prefix)), Some(Component::RootDir))
            if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_))
    )
}

fn gog() -> Vec<Game> {
    // Also supports GOG offline installers with no Galaxy service.
    registered_games(UNINSTALL, |name, key| {
        let id = name.strip_suffix("_is1")?;
        if id.is_empty()
            || !id.bytes().all(|byte| byte.is_ascii_digit())
            || !key
                .get_value::<String, _>("Publisher")
                .ok()?
                .eq_ignore_ascii_case("GOG.com")
        {
            return None;
        }
        let directory = installed_directory(key, "InstallLocation")?;
        let manifest = directory.join(format!("goggame-{id}.info"));
        let mut json = String::new();
        File::open(manifest)
            .ok()?
            .take(1024 * 1024)
            .read_to_string(&mut json)
            .ok()?;
        let executable = game_folders::gog_player(&directory, &json)?;
        let name = key.get_value("DisplayName").ok()?;
        Some(Game {
            name,
            source: GOG_SOURCE.into(),
            directory,
            executable: Some(executable),
        })
    })
}

fn ubisoft() -> Vec<Game> {
    registered_games(r"SOFTWARE\Ubisoft\Launcher\Installs", |id, key| {
        if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let directory = installed_directory(key, "InstallDir")?;
        let name = directory.file_name()?.to_string_lossy().into_owned();
        let known = match name.to_ascii_lowercase().as_str() {
            "tom clancy's rainbow six siege" | "rainbow six siege" => Some("RainbowSix.exe"),
            "far cry 6" => Some("bin/FarCry6.exe"),
            "assassin's creed valhalla" | "assassins creed valhalla" => Some("ACValhalla.exe"),
            _ => None,
        };
        let executable = known
            .and_then(|name| game_folders::player_in_install(&directory, &directory.join(name)))
            .or_else(|| game_folders::packaged_player(&directory));
        Some(Game {
            name,
            source: UBISOFT_SOURCE.into(),
            directory,
            executable,
        })
    })
}

fn rockstar() -> Vec<Game> {
    registered_games(r"SOFTWARE\Rockstar Games", |name, key| {
        let relative = match name.to_ascii_lowercase().as_str() {
            "grand theft auto v" => "GTA5.exe",
            "grand theft auto v enhanced" | "gta v enhanced" => "GTA5_Enhanced.exe",
            "grand theft auto iv" => "GTAIV.exe",
            "red dead redemption 2" => "RDR2.exe",
            _ => return None,
        };
        let directory = installed_directory(key, "InstallFolder")?;
        let executable = game_folders::player_in_install(&directory, &directory.join(relative));
        Some(Game {
            name: name.into(),
            source: ROCKSTAR_SOURCE.into(),
            directory,
            executable,
        })
    })
}

fn battlestate() -> Vec<Game> {
    let mut directories = BTreeSet::new();
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        for view in [KEY_WOW64_32KEY, KEY_WOW64_64KEY] {
            let reg = RegKey::predef(hive);
            let Ok(entries) = reg.open_subkey_with_flags(UNINSTALL, KEY_READ | view) else {
                continue;
            };
            for name in entries.enum_keys().filter_map(Result::ok) {
                let Ok(key) = entries.open_subkey(&name) else {
                    continue;
                };
                let launcher_key = name.to_ascii_lowercase().starts_with("escapefromtarkov");
                let title: String = key.get_value("DisplayName").unwrap_or_default();
                if (launcher_key
                    || game_folders::BATTLESTATE_GAMES
                        .iter()
                        .any(|(name, _, _)| title.eq_ignore_ascii_case(name)))
                    && let Ok(path) = key.get_value::<String, _>("InstallLocation")
                {
                    directories.insert(PathBuf::from(path.trim().trim_matches('"')));
                }
            }
        }
    }
    // Probe only known installation paths on fixed local drives.
    let drive_mask = unsafe { GetLogicalDrives() };
    for index in 0..26 {
        if drive_mask & (1 << index) == 0 {
            continue;
        }
        let letter = b'A' + index;
        let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
        // GetDriveTypeW receives a terminated drive root and performs no recursive scan.
        if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED {
            continue;
        }
        let base = PathBuf::from(format!(r"{}:\Battlestate Games", char::from(letter)));
        for (_, _, names) in game_folders::BATTLESTATE_GAMES {
            directories.extend(names.iter().map(|name| base.join(name)));
        }
    }
    directories
        .into_iter()
        .filter(|directory| directory.is_absolute())
        .flat_map(|directory| {
            game_folders::BATTLESTATE_GAMES
                .iter()
                .filter_map(move |(_, exe, _)| {
                    let executable = directory.join(exe);
                    executable
                        .is_file()
                        .then(|| folder_game(executable))
                        .flatten()
                })
        })
        .collect()
}
