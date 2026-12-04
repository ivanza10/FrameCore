use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Profile {
    Windows,
    FrameCore,
    Cortex,
    LeanFps,
}

impl Profile {
    pub const ALL: [Self; 4] = [Self::Windows, Self::FrameCore, Self::Cortex, Self::LeanFps];
    pub const MIN_ROUNDS: usize = 3;

    pub fn label(self) -> &'static str {
        match self {
            Self::Windows => "Windows без буста",
            Self::FrameCore => "FrameCore",
            Self::Cortex => "Razer Cortex",
            Self::LeanFps => "LeanFPS",
        }
    }

    pub fn requires_framecore(self) -> bool {
        self == Self::FrameCore
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conditions {
    pub executable: PathBuf,
    pub presentmon: PathBuf,
    pub seconds: u64,
    pub diagnostics: bool,
    pub version: String,
}

#[derive(Serialize, Deserialize)]
pub struct Run {
    pub profile: Profile,
    pub csv: PathBuf,
    pub average_fps: f64,
    pub low_fps: f64,
    pub slow_per_minute: f64,
    pub available_memory_bytes: Option<u64>,
    pub framecore: Option<FrameCoreActions>,
    pub lowered_at_start: usize,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameCoreActions {
    pub power_active: bool,
    pub background_paths: Vec<PathBuf>,
    pub sync_apps: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Series {
    conditions: Conditions,
    runs: Vec<Run>,
}

pub struct Summary {
    pub average_fps: f64,
    pub low_fps: f64,
    pub slow_per_minute: f64,
    pub available_memory_bytes: Option<u64>,
}

impl Series {
    pub fn next(&self) -> Profile {
        // Swap which profile goes first each round to reduce order effects.
        let round = self.rounds();
        let position = self.runs.len() % Profile::ALL.len();
        Profile::ALL[(round + position) % Profile::ALL.len()]
    }

    pub fn completed(&self) -> usize {
        self.runs.len()
    }

    pub fn rounds(&self) -> usize {
        self.completed() / Profile::ALL.len()
    }

    pub fn check(&self, conditions: &Conditions) -> Result<(), &'static str> {
        if &self.conditions != conditions {
            return Err(
                "Для этой серии нужны та же игра, версия FrameCore, файл PresentMon, длительность и настройка записи нагрузки. Для других условий укажите новое название серии.",
            );
        }
        Ok(())
    }

    pub fn check_framecore(&self, actions: &FrameCoreActions) -> Result<(), &'static str> {
        if self
            .runs
            .iter()
            .filter_map(|run| run.framecore.as_ref())
            .any(|previous| previous != actions)
        {
            return Err(
                "Действия Booster отличаются от предыдущего прогона FrameCore. Верните прежние настройки или начните отдельную серию.",
            );
        }
        Ok(())
    }

    pub fn summary(&self, profile: Profile) -> Option<Summary> {
        let rounds = self.rounds();
        if rounds < Profile::MIN_ROUNDS {
            return None;
        }
        let runs: Vec<_> = self.runs[..rounds * Profile::ALL.len()]
            .iter()
            .filter(|run| run.profile == profile)
            .collect();
        if runs.len() != rounds {
            return None;
        }
        let median = |field: fn(&Run) -> f64| {
            let mut values: Vec<_> = runs.iter().map(|run| field(run)).collect();
            values.sort_unstable_by(f64::total_cmp);
            f64::midpoint(values[(rounds - 1) / 2], values[rounds / 2])
        };
        let available_memory_bytes = runs
            .iter()
            .map(|run| run.available_memory_bytes)
            .collect::<Option<Vec<_>>>()
            .map(|mut bytes| {
                bytes.sort_unstable();
                u64::midpoint(bytes[(rounds - 1) / 2], bytes[rounds / 2])
            });
        Some(Summary {
            average_fps: median(|run| run.average_fps),
            low_fps: median(|run| run.low_fps),
            slow_per_minute: median(|run| run.slow_per_minute),
            available_memory_bytes,
        })
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct Journal {
    series: BTreeMap<String, Series>,
}

impl Journal {
    pub fn load(dir: &Path) -> io::Result<Self> {
        match File::open(dir.join("comparison-series.json")) {
            Ok(file) => Ok(serde_json::from_reader(file)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    pub fn get(&self, name: &str) -> Option<&Series> {
        self.series.get(name)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.series.keys().map(String::as_str)
    }

    pub fn append(dir: &Path, name: String, conditions: Conditions, run: Run) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("comparison-series.lock"))?;
        lock.try_lock()?;
        let mut journal = Self::load(dir)?;
        journal
            .add(name, conditions, run)
            .map_err(io::Error::other)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(file.as_file_mut(), &journal)?;
        file.as_file().sync_all()?;
        file.persist(dir.join("comparison-series.json"))?;
        Ok(journal)
    }

    fn add(&mut self, name: String, conditions: Conditions, run: Run) -> Result<(), &'static str> {
        let series = self.series.entry(name).or_insert_with(|| Series {
            conditions: conditions.clone(),
            runs: Vec::new(),
        });
        series.check(&conditions)?;
        if let Some(actions) = &run.framecore {
            series.check_framecore(actions)?;
        }
        if series.next() != run.profile || series.runs.iter().any(|saved| saved.csv == run.csv) {
            return Err("Серия изменилась или этот замер уже добавлен. CSV сохранён отдельно.");
        }
        series.runs.push(run);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_three_complete_rounds_and_omits_incomplete_ones() {
        let dir = tempfile::tempdir().unwrap();
        let conditions = Conditions {
            executable: "game.exe".into(),
            presentmon: "presentmon.exe".into(),
            seconds: 60,
            diagnostics: false,
            version: "1".into(),
        };
        let mut journal = Journal::load(dir.path()).unwrap();
        for index in 0..13 {
            let series = journal.get("scene");
            let profile = series.map_or(Profile::Windows, Series::next);
            assert!(!profile.label().is_empty());
            assert_eq!(profile.requires_framecore(), profile == Profile::FrameCore);
            if index == 4 {
                assert_eq!(profile, Profile::FrameCore);
            }
            if index == 8 {
                assert_eq!(profile, Profile::Cortex);
            }
            let low_fps = if index == 12 {
                1000.0
            } else {
                (index / 4 + 20) as f64
            };
            journal = Journal::append(
                dir.path(),
                "scene".into(),
                conditions.clone(),
                Run {
                    profile,
                    csv: format!("{index}.csv").into(),
                    average_fps: 60.0,
                    low_fps,
                    slow_per_minute: 3.0,
                    available_memory_bytes: Some(4096),
                    framecore: profile.requires_framecore().then(|| FrameCoreActions {
                        power_active: true,
                        background_paths: Vec::new(),
                        sync_apps: Vec::new(),
                    }),
                    lowered_at_start: 0,
                },
            )
            .unwrap();
            if index == 10 {
                assert!(
                    journal
                        .get("scene")
                        .unwrap()
                        .summary(Profile::FrameCore)
                        .is_none()
                );
            }
        }
        assert!(journal.names().eq(["scene"]));
        let series = journal.get("scene").unwrap();
        assert_eq!(series.rounds(), 3);
        assert!(
            series
                .check_framecore(&FrameCoreActions {
                    power_active: false,
                    background_paths: Vec::new(),
                    sync_apps: Vec::new(),
                })
                .is_err()
        );
        for profile in Profile::ALL {
            let summary = series.summary(profile).unwrap();
            assert_eq!(summary.low_fps, 21.0);
            assert_eq!(summary.average_fps, 60.0);
            assert_eq!(summary.slow_per_minute, 3.0);
            assert_eq!(summary.available_memory_bytes, Some(4096));
        }
        assert!(
            series
                .check(&Conditions {
                    seconds: 30,
                    ..conditions
                })
                .is_err()
        );
    }
}
