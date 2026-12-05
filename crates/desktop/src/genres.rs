use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum Genre {
    #[default]
    Other,
    Shooter,
    Moba,
    Racing,
    World,
}

impl Genre {
    #[cfg(windows)]
    pub const ALL: [Self; 5] = [
        Self::Other,
        Self::Shooter,
        Self::Moba,
        Self::Racing,
        Self::World,
    ];

    #[cfg(windows)]
    pub fn label(self) -> &'static str {
        match self {
            Self::Other => "Другой жанр",
            Self::Shooter => "Соревновательный шутер",
            Self::Moba => "MOBA",
            Self::Racing => "Гонки и спорт",
            Self::World => "Открытый мир, RPG, песочница или выживание",
        }
    }

    pub fn competitive(self) -> bool {
        matches!(self, Self::Shooter | Self::Moba | Self::Racing)
    }
}

pub fn detect(executable: &Path) -> Genre {
    let Some(name) = executable.file_name().and_then(|name| name.to_str()) else {
        return Genre::Other;
    };
    let genre = include_str!("../data/leanfps-genres.tsv")
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .find_map(|(exe, genre)| exe.eq_ignore_ascii_case(name).then_some(genre));
    match genre {
        Some("shooter") => Genre::Shooter,
        Some("moba") => Genre::Moba,
        Some("racing") => Genre::Racing,
        Some("open_world" | "rpg" | "sandbox" | "mmo" | "mmorpg") => Genre::World,
        _ => Genre::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tarkov_uses_rpg_rules_and_arena_uses_competitive_rules() {
        assert_eq!(detect(Path::new("ESCAPEFROMTARKOV.EXE")), Genre::World);
        assert!(detect(Path::new("EscapeFromTarkovArena.exe")).competitive());
    }

    #[test]
    fn unknown_executables_do_not_receive_genre_actions() {
        assert_eq!(detect(Path::new("unknown.exe")), Genre::Other);
        assert!(!Genre::Other.competitive());
    }
}
