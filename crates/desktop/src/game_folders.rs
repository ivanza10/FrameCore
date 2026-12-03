use std::{
    collections::VecDeque,
    ffi::OsStr,
    fs::{self, DirEntry},
    path::{Path, PathBuf},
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
        assert_eq!(find_executables(&install), [player]);
        Ok(())
    }
}
