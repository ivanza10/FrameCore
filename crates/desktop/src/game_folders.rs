use std::{
    collections::VecDeque,
    ffi::OsStr,
    fs::{self, DirEntry},
    path::{Component, Path, PathBuf},
};

const MAX_DEPTH: usize = 4;
const MAX_ENTRIES: usize = 10_000;

pub const BATTLESTATE_GAMES: [(&str, &str, &[&str]); 2] = [
    (
        "Escape from Tarkov",
        "EscapeFromTarkov.exe",
        &["EFT", "Escape from Tarkov"],
    ),
    (
        "Escape from Tarkov: Arena",
        "EscapeFromTarkovArena.exe",
        &["Arena", "EFT Arena", "Escape from Tarkov Arena"],
    ),
];

pub fn battlestate_name(executable: &OsStr) -> Option<&'static str> {
    BATTLESTATE_GAMES
        .iter()
        .find(|(_, filename, _)| executable.eq_ignore_ascii_case(filename))
        .map(|(name, _, _)| *name)
}

pub fn known_steam_executable(app_id: &str, directory: &Path) -> Option<PathBuf> {
    let relative = match app_id {
        "570" => "game/bin/win64/dota2.exe",
        "730" => "game/bin/win64/cs2.exe",
        _ => return None,
    };
    let executable = directory.join(relative);
    executable.is_file().then_some(executable)
}

pub fn packaged_player(root: &Path) -> Option<PathBuf> {
    let unity = root.join("UnityPlayer.dll").is_file();
    let mut candidates = Vec::new();
    // Inspect only the install root and Unreal's exact project player path.
    for (index, entry) in fs::read_dir(root).ok()?.enumerate() {
        if index == 512 {
            return None;
        }
        let entry = entry.ok()?;
        let kind = entry.file_type().ok()?;
        let path = entry.path();
        if kind.is_file() && unity && is_game_executable(&path, true) {
            candidates.push(path);
        } else if kind.is_dir() && !is_link(&entry) {
            let mut exe = entry.file_name();
            exe.push("-Win64-Shipping.exe");
            let player = path.join("Binaries/Win64").join(exe);
            if player.is_file() && is_game_executable(&player, false) {
                candidates.push(player);
            }
        }
    }
    let [candidate] = candidates.as_slice() else {
        return None;
    };
    player_in_install(root, candidate)
}

pub fn player_in_install(root: &Path, path: &Path) -> Option<PathBuf> {
    let root = root.canonicalize().ok()?;
    let path = path.canonicalize().ok()?;
    let name = path.file_stem()?.to_str()?.to_ascii_lowercase();
    let launcher = [
        "unins",
        "uninstall",
        "setup",
        "crashreport",
        "unitycrash",
        "launcher",
        "easyanticheat",
        "playgtav",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix));
    (!launcher
        && path.starts_with(root)
        && path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
        && path.is_file())
    .then_some(path)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct GogInfo {
    #[serde(default)]
    play_tasks: Vec<GogPlayTask>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct GogPlayTask {
    #[serde(default)]
    is_primary: bool,
    #[serde(default)]
    path: String,
    #[serde(default)]
    working_dir: String,
    #[serde(default, rename = "type")]
    kind: String,
}

pub fn gog_player(root: &Path, info: &str) -> Option<PathBuf> {
    let info: GogInfo = serde_json::from_str(info.trim_start_matches('\u{feff}')).ok()?;
    let mut candidates = info
        .play_tasks
        .into_iter()
        .filter_map(|task| {
            if !task.is_primary || !task.kind.eq_ignore_ascii_case("FileTask") {
                return None;
            }
            let relative = task.path.replace('\\', "/");
            let relative = Path::new(&relative);
            if !relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            {
                return None;
            }
            player_in_install(root, &root.join(relative)).or_else(|| {
                let folder = task.working_dir.replace('\\', "/");
                let folder = Path::new(&folder);
                if !folder
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
                {
                    return None;
                }
                player_in_install(root, &root.join(folder).join(relative))
            })
        })
        .collect::<Vec<_>>();
    candidates.sort_unstable();
    candidates.dedup();
    let [candidate] = candidates.as_slice() else {
        return None;
    };
    Some(candidate.clone())
}

pub fn find_executables(root: &Path) -> Vec<PathBuf> {
    let mut pending = VecDeque::from([(root.to_path_buf(), 0)]);
    let mut executables = Vec::new();
    let mut remaining = MAX_ENTRIES;
    while let Some((directory, depth)) = pending.pop_front() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        let unity_install = directory.join("UnityPlayer.dll").is_file();
        for entry in entries.take(remaining) {
            remaining -= 1;
            let Ok(entry) = entry else { continue };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            let unity_data =
                unity_install && entry.file_name().to_string_lossy().ends_with("_Data");
            if kind.is_dir() && depth < MAX_DEPTH && !unity_data && !is_link(&entry) {
                pending.push_back((path, depth + 1));
            } else if kind.is_file() && is_game_executable(&path, unity_install) {
                executables.push(path);
            }
        }
        if remaining == 0 {
            break;
        }
    }
    executables.sort_unstable();
    executables
}

fn is_game_executable(path: &Path, unity_install: bool) -> bool {
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return false;
    }
    if path.file_name().and_then(battlestate_name).is_some() {
        return true;
    }
    let Some(stem) = path.file_stem() else {
        return false;
    };
    let mut data = stem.to_os_string();
    data.push("_Data");
    (unity_install && path.with_file_name(data).is_dir()) || is_unreal_shipping(path, stem)
}

fn is_unreal_shipping(path: &Path, stem: &OsStr) -> bool {
    let Some(stem) = stem.to_str() else {
        return false;
    };
    let lower = stem.to_ascii_lowercase();
    let Some(project_name) = lower.strip_suffix("-win64-shipping") else {
        return false;
    };
    let Some(win64) = path.parent() else {
        return false;
    };
    let Some(binaries) = win64.parent() else {
        return false;
    };
    let Some(project) = binaries.parent() else {
        return false;
    };
    win64
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("Win64"))
        && binaries
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("Binaries"))
        && project
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(project_name))
        && !project_name.contains("crashreport")
        && project.join("Content/Paks").is_dir()
}

fn is_link(entry: &DirEntry) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Symlinks and junctions can lead out of the selected folder or create a cycle.
        const REPARSE_POINT: u32 = 0x400;
        entry.metadata().map_or(true, |metadata| {
            metadata.file_attributes() & REPARSE_POINT != 0
        })
    }
    #[cfg(not(windows))]
    {
        entry.file_type().map_or(true, |kind| kind.is_symlink())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::File, io};

    #[test]
    fn resolves_the_steam_dota_player_in_its_library() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let directory = root.path().join("steamapps/common/dota 2 beta");
        let binary_dir = directory.join("game/bin/win64");
        fs::create_dir_all(&binary_dir)?;
        File::create(binary_dir.join("dota2cfg.exe"))?;
        assert_eq!(known_steam_executable("570", &directory), None);

        let player = binary_dir.join("dota2.exe");
        File::create(&player)?;
        assert_eq!(known_steam_executable("570", &directory), Some(player));
        assert_eq!(known_steam_executable("9999", &directory), None);
        Ok(())
    }

    #[test]
    fn finds_both_battlestate_titles_and_unity_player_without_helpers() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path();
        let eft = root.join("Battlestate Games/EFT");
        let arena = root.join("Battlestate Games/Arena");
        let standalone = root.join("Indie/Fears To Fathom - Home Alone");
        fs::create_dir_all(&eft)?;
        fs::create_dir_all(&arena)?;
        fs::create_dir_all(standalone.join("Fears To Fathom_Data"))?;
        let main = eft.join("EscapeFromTarkov.exe");
        let arena_exe = arena.join("EscapeFromTarkovArena.exe");
        let indie = standalone.join("Fears To Fathom.exe");
        for path in [
            main.clone(),
            arena_exe.clone(),
            indie.clone(),
            eft.join("Uninstall.exe"),
            arena.join("BsgLauncher.exe"),
            standalone.join("UnityPlayer.dll"),
            standalone.join("UnityCrashHandler64.exe"),
            standalone.join("Setup.exe"),
        ] {
            File::create(path)?;
        }
        assert_eq!(find_executables(root), [arena_exe, main, indie]);
        assert_eq!(
            battlestate_name(OsStr::new("ESCAPEFROMTARKOVARENA.EXE")),
            Some("Escape from Tarkov: Arena")
        );
        Ok(())
    }

    #[test]
    fn confirms_cs2_and_packaged_unreal_games_without_the_bootstrapper() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path();
        let steam = root.join("steam");
        let cs2 = steam.join("game/bin/win64/cs2.exe");
        fs::create_dir_all(cs2.parent().unwrap())?;
        File::create(&cs2)?;
        assert_eq!(known_steam_executable("730", &steam), Some(cs2));

        let install = root.join("Unreal");
        let project = install.join("Example");
        let player = project.join("Binaries/Win64/Example-Win64-Shipping.exe");
        fs::create_dir_all(player.parent().unwrap())?;
        fs::create_dir_all(project.join("Content/Paks"))?;
        File::create(&player)?;
        File::create(install.join("Example.exe"))?;
        File::create(player.with_file_name("Another-Win64-Shipping.exe"))?;
        File::create(player.with_file_name("CrashReportClient.exe"))?;
        assert_eq!(find_executables(&install), std::slice::from_ref(&player));
        assert_eq!(packaged_player(&install), Some(player.canonicalize()?));
        Ok(())
    }

    #[test]
    fn gog_uses_only_unambiguous_primary_executables_inside_the_installation() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let install = root.path().join("Game");
        fs::create_dir_all(install.join("bin"))?;
        let game = install.join("bin/game.exe");
        File::create(&game)?;
        File::create(install.join("other.exe"))?;
        File::create(install.join("setup.exe"))?;
        File::create(root.path().join("external.exe"))?;
        let manifest = r#"{"playTasks":[
            {"isPrimary":true,"type":"FileTask","path":"bin\\game.exe"},
            {"isPrimary":true,"type":"FileTask","path":"../external.exe"},
            {"isPrimary":true,"type":"FileTask","path":"setup.exe"},
            {"isPrimary":true,"type":"URLTask","path":"other.exe"},
            {"isPrimary":false,"type":"FileTask","path":"other.exe"}
        ]}"#;
        assert_eq!(gog_player(&install, manifest), Some(game.canonicalize()?));
        assert_eq!(
            gog_player(&install, &manifest.replace("false", "true")),
            None
        );
        assert_eq!(gog_player(&install, "{}"), None);
        Ok(())
    }
}
