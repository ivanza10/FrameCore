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
    MemoryBaseline,
    MemoryBoost,
    MemoryTrim,
    MemoryBoth,
    BaselineOff,
    BaselineOn,
    QuickFrameCore,
    QuickLeanFps,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Suite {
    Effect,
    Quick,
    Memory,
    Full,
}

impl Suite {
    pub fn profiles(self) -> &'static [Profile] {
        match self {
            Self::Effect => &[Profile::BaselineOff, Profile::BaselineOn],
            Self::Quick => &[Profile::QuickFrameCore, Profile::QuickLeanFps],
            Self::Memory => &Profile::MEMORY,
            Self::Full => &Profile::ALL,
        }
    }
}

impl Profile {
    pub const ALL: [Self; 4] = [Self::Windows, Self::FrameCore, Self::Cortex, Self::LeanFps];
    pub const MEMORY: [Self; 4] = [
        Self::MemoryBaseline,
        Self::MemoryBoost,
        Self::MemoryTrim,
        Self::MemoryBoth,
    ];
    pub const MIN_ROUNDS: usize = 3;

    pub fn label(self) -> &'static str {
        match self {
            Self::Windows => "Windows без буста",
            Self::BaselineOff => "FrameCore выключен",
            Self::BaselineOn => "FrameCore включён",
            Self::FrameCore | Self::QuickFrameCore => "FrameCore",
            Self::Cortex => "Razer Cortex",
            Self::LeanFps | Self::QuickLeanFps => "LeanFPS",
            Self::MemoryBaseline => "Без буста и очистки",
            Self::MemoryBoost => "Только буст",
            Self::MemoryTrim => "Только очистка RAM",
            Self::MemoryBoth => "Буст и очистка RAM",
        }
    }

    pub fn requires_framecore(self) -> bool {
        matches!(
            self,
            Self::BaselineOn
                | Self::FrameCore
                | Self::QuickFrameCore
                | Self::MemoryBoost
                | Self::MemoryBoth
        )
    }

    pub fn requires_trim(self) -> bool {
        matches!(self, Self::MemoryTrim | Self::MemoryBoth)
    }

    pub fn memory_series(self) -> bool {
        matches!(self, Self::MemoryBaseline | Self::MemoryBoost) || self.requires_trim()
    }

    pub fn suite(self) -> Suite {
        if matches!(self, Self::BaselineOff | Self::BaselineOn) {
            Suite::Effect
        } else if self.memory_series() {
            Suite::Memory
        } else if matches!(self, Self::QuickFrameCore | Self::QuickLeanFps) {
            Suite::Quick
        } else {
            Suite::Full
        }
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionSample {
    pub qpc: Option<i64>,
    pub awake: bool,
    pub priority: bool,
    pub unrestricted_speed: bool,
    pub cpu_sets: bool,
    pub pointer: bool,
    pub laptop_performance: bool,
    pub power: bool,
    pub lowered: usize,
    pub closed: usize,
    pub search_paused: bool,
    pub trim_completed: bool,
    #[serde(default)]
    pub efficient_processes: usize,
    #[serde(default)]
    pub low_memory_priority_processes: usize,
    #[serde(default)]
    pub process_settings_error: bool,
    #[serde(default)]
    pub ram_status: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Run {
    #[serde(default)]
    pub events: Vec<ActionSample>,
    pub profile: Profile,
    pub csv: PathBuf,
    pub average_fps: f64,
    pub low_fps: f64,
    pub slow_per_minute: f64,
    pub available_memory_bytes: Option<u64>,
    pub framecore: Option<FrameCoreActions>,
    pub lowered_at_start: usize,
    #[serde(default)]
    pub trim_available_bytes: Option<[Option<u64>; 2]>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameCoreActions {
    pub power_active: bool,
    pub background_paths: Vec<PathBuf>,
    pub sync_apps: Vec<String>,
    #[serde(default)]
    pub browsers: Vec<String>,
    #[serde(default)]
    pub efficiency: bool,
    #[serde(default)]
    pub sync_profile: bool,
    #[serde(default)]
    pub memory_priority: bool,
    #[serde(default)]
    pub closing_apps: Vec<PathBuf>,
    #[serde(default)]
    pub pause_windows_search: bool,
    #[serde(default)]
    pub adaptive_background: bool,
    #[serde(default)]
    pub game_runtime: serde_json::Value,
}

#[derive(Serialize, Deserialize)]
pub struct Series {
    #[serde(default)]
    pub excluded: Vec<String>,
    #[serde(default)]
    first_profile: Option<Profile>,
    pub conditions: Conditions,
    pub runs: Vec<Run>,
}

pub struct Summary {
    pub average_fps: f64,
    pub low_fps: f64,
    pub slow_per_minute: f64,
    pub available_memory_bytes: Option<u64>,
}

impl Series {
    pub fn suite(&self) -> Suite {
        self.runs
            .first()
            .map(|run| run.profile)
            .or(self.first_profile)
            .map_or(Suite::Full, Profile::suite)
    }

    pub fn profiles(&self) -> &'static [Profile] {
        self.suite().profiles()
    }

    pub fn minimum_rounds(&self) -> usize {
        if self.suite() == Suite::Full {
            Profile::MIN_ROUNDS
        } else {
            1
        }
    }

    pub fn next(&self) -> Profile {
        // Swap which profile goes first each round to reduce order effects.
        let round = self.rounds();
        let profiles = self.profiles();
        let position = self.runs.len() % profiles.len();
        profiles[(round + position) % profiles.len()]
    }

    pub fn completed(&self) -> usize {
        self.runs.len()
    }

    pub fn rounds(&self) -> usize {
        self.completed() / self.profiles().len()
    }

    pub fn paired(&self) -> Option<String> {
        let profiles = self.profiles();
        if profiles.len() != 2 {
            return None;
        }
        let pairs: Vec<(f64, f64)> = self
            .runs
            .as_chunks::<2>()
            .0
            .iter()
            .filter_map(|pair| {
                let a = pair.iter().find(|r| r.profile == profiles[0])?;
                let b = pair.iter().find(|r| r.profile == profiles[1])?;
                Some((b.low_fps - a.low_fps, b.slow_per_minute - a.slow_per_minute))
            })
            .collect();
        if pairs.is_empty() {
            return None;
        }
        let mut lows: Vec<_> = pairs.iter().map(|pair| pair.0).collect();
        let mut slow: Vec<_> = pairs.iter().map(|pair| pair.1).collect();
        lows.sort_by(f64::total_cmp);
        slow.sort_by(f64::total_cmp);
        let n = pairs.len();
        let median = |values: &[f64]| f64::midpoint(values[(n - 1) / 2], values[n / 2]);
        let delta = median(&lows);
        let slow_delta = median(&slow);
        let range = lows[n - 1] - lows[0];
        let verdict = if n < Profile::MIN_ROUNDS {
            "Предварительный результат"
        } else if delta * slow_delta > 0.0 {
            "1% low и длинные кадры изменились в разные стороны по плавности"
        } else if delta.abs() <= range {
            "Разница не подтверждена"
        } else if delta > 0.0 {
            profiles[1].label()
        } else {
            profiles[0].label()
        };
        Some(format!(
            "{verdict} · Δ 1% low {delta:+.1} FPS · Δ кадров ≥ 50 мс/мин {slow_delta:+.1} · размах 1% low {range:.1} FPS · пар {n}. Разности: второй режим минус первый."
        ))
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
        if rounds < self.minimum_rounds() {
            return None;
        }
        let runs: Vec<_> = self.runs[..rounds * self.profiles().len()]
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
        Self::update(dir, |journal| {
            journal.add(name, conditions, run).map_err(io::Error::other)
        })
    }
    pub fn exclude(
        dir: &Path,
        name: String,
        conditions: Conditions,
        profile: Profile,
        reason: &str,
    ) -> io::Result<Self> {
        Self::update(dir, |j| {
            let s = j.series.entry(name).or_insert_with(|| Series {
                conditions: conditions.clone(),
                runs: vec![],
                first_profile: Some(profile),
                excluded: vec![],
            });
            s.check(&conditions).map_err(io::Error::other)?;
            s.excluded.push(format!("{} · {reason}", profile.label()));
            Ok(())
        })
    }
    fn update(dir: &Path, change: impl FnOnce(&mut Self) -> io::Result<()>) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("comparison-series.lock"))?;
        lock.try_lock()?;
        let mut journal = Self::load(dir)?;
        change(&mut journal)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(file.as_file_mut(), &journal)?;
        file.as_file().sync_all()?;
        file.persist(dir.join("comparison-series.json"))?;
        Ok(journal)
    }

    fn add(&mut self, name: String, conditions: Conditions, run: Run) -> Result<(), &'static str> {
        let series = self.series.entry(name).or_insert_with(|| Series {
            conditions: conditions.clone(),
            excluded: Vec::new(),
            first_profile: Some(run.profile),
            runs: Vec::new(),
        });
        series.check(&conditions)?;
        if run.profile.requires_trim() != run.trim_available_bytes.is_some() {
            return Err("Факт очистки RAM не соответствует режиму этого прогона.");
        }
        let expected = if series.runs.is_empty() {
            run.profile.suite().profiles()[0]
        } else {
            series.next()
        };
        if let Some(actions) = &run.framecore {
            series.check_framecore(actions)?;
        }
        if expected != run.profile || series.runs.iter().any(|saved| saved.csv == run.csv) {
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
    fn framecore_pairs_alternate_and_report_conflicting_metrics() {
        let conditions = Conditions {
            executable: "game.exe".into(),
            presentmon: "presentmon.exe".into(),
            seconds: 60,
            diagnostics: false,
            version: "0.8.2".into(),
        };
        let mut journal = Journal::default();
        for (index, profile) in [
            Profile::BaselineOff,
            Profile::BaselineOn,
            Profile::BaselineOn,
            Profile::BaselineOff,
            Profile::BaselineOff,
            Profile::BaselineOn,
        ]
        .into_iter()
        .enumerate()
        {
            let on = profile == Profile::BaselineOn;
            journal
                .add(
                    "match".into(),
                    conditions.clone(),
                    Run {
                        profile,
                        events: vec![],
                        csv: format!("{index}.csv").into(),
                        average_fps: 90.0,
                        low_fps: if on { 60.0 } else { 50.0 },
                        slow_per_minute: if on { 5.0 } else { 1.0 },
                        available_memory_bytes: None,
                        framecore: None,
                        lowered_at_start: 0,
                        trim_available_bytes: None,
                    },
                )
                .unwrap();
        }
        let series = journal.get("match").unwrap();
        assert_eq!(series.rounds(), 3);
        assert!(series.paired().unwrap().contains("по плавности"));
    }

    #[test]
    fn quick_pair_reports_after_two_runs_and_alternates_order() {
        let conditions = Conditions {
            executable: "game.exe".into(),
            presentmon: "presentmon.exe".into(),
            seconds: 60,
            diagnostics: true,
            version: "1".into(),
        };
        let mut journal = Journal::default();
        let name = "quick".to_owned();
        for (index, profile) in [
            Profile::QuickFrameCore,
            Profile::QuickLeanFps,
            Profile::QuickLeanFps,
            Profile::QuickFrameCore,
        ]
        .into_iter()
        .enumerate()
        {
            journal
                .add(
                    name.clone(),
                    conditions.clone(),
                    Run {
                        events: vec![],
                        profile,
                        csv: format!("{index}.csv").into(),
                        average_fps: 60.0,
                        low_fps: 40.0,
                        slow_per_minute: index as f64,
                        available_memory_bytes: Some(1000),
                        framecore: None,
                        lowered_at_start: 0,
                        trim_available_bytes: None,
                    },
                )
                .unwrap();
            let series = journal.get(&name).unwrap();
            assert_eq!(series.rounds(), [0, 1, 1, 2][index]);
            assert_eq!(
                series.summary(Profile::QuickFrameCore).is_some(),
                index >= 1
            );
            assert!(series.summary(Profile::Cortex).is_none());
            if index == 2 {
                assert_eq!(
                    series
                        .summary(Profile::QuickLeanFps)
                        .unwrap()
                        .slow_per_minute,
                    1.0
                );
            }
        }
    }

    #[test]
    fn separates_all_four_memory_cases_and_rejects_missing_trim() {
        let conditions = Conditions {
            executable: "game.exe".into(),
            presentmon: "presentmon.exe".into(),
            seconds: 60,
            diagnostics: true,
            version: "1".into(),
        };
        let mut journal = Journal::default();
        let name = "memory".to_owned();
        for (index, profile) in Profile::MEMORY.into_iter().enumerate() {
            let run = |trim_available_bytes| Run {
                events: vec![],
                profile,
                csv: format!("memory{index}.csv").into(),
                average_fps: 60.0,
                low_fps: 20.0 + index as f64,
                slow_per_minute: 3.0,
                available_memory_bytes: Some(1000),
                framecore: None,
                lowered_at_start: 0,
                trim_available_bytes,
            };
            if profile.requires_trim() {
                assert!(
                    journal
                        .add(name.clone(), conditions.clone(), run(None))
                        .is_err()
                );
            }
            let sample = profile.requires_trim().then_some([Some(1000), Some(1100)]);
            journal
                .add(name.clone(), conditions.clone(), run(sample))
                .unwrap();
        }
        let series = journal.get(&name).unwrap();
        assert_eq!(series.next(), Profile::MemoryBoost);
        assert_eq!(series.rounds(), 1);
        for (i, profile) in Profile::MEMORY.into_iter().enumerate() {
            assert_eq!(series.summary(profile).unwrap().low_fps, 20.0 + i as f64);
        }
        assert!(series.summary(Profile::Cortex).is_none());
    }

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
                    events: vec![],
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
                        browsers: Vec::new(),
                        efficiency: false,
                        sync_profile: false,
                        memory_priority: false,
                        closing_apps: Vec::new(),
                        pause_windows_search: false,
                        adaptive_background: false,
                        game_runtime: serde_json::Value::Null,
                    }),
                    lowered_at_start: 0,
                    trim_available_bytes: None,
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
                    browsers: Vec::new(),
                    efficiency: false,
                    sync_profile: false,
                    memory_priority: false,
                    closing_apps: Vec::new(),
                    pause_windows_search: false,
                    adaptive_background: false,
                    game_runtime: serde_json::Value::Null,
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
