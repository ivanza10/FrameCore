use crate::{
    booster::{Booster, ac_powered},
    catalog::data_dir,
    power_trial::{AutomaticAction, automatic_action},
    priority::{self, BackgroundPriority},
    priority_policy::SyncApp,
    watch,
};
use std::{
    fs::{self, File},
    io,
    path::PathBuf,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MANUAL_LIMIT: Duration = Duration::from_secs(60 * 60);
const CHECK_INTERVAL: Duration = Duration::from_secs(3);
const DETECTION_GRACE: Duration = Duration::from_secs(9);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Off,
    Waiting,
    ActiveAutomatic,
    ActiveManual,
    RestoreRequired,
    Unavailable,
}

impl Mode {
    pub fn active(self) -> bool {
        matches!(self, Self::ActiveAutomatic | Self::ActiveManual)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Status {
    pub automatic: bool,
    pub keep_power_plan: bool,
    pub running: bool,
    pub power_active: bool,
    pub background: Result<priority::Status, String>,
    pub mode: Mode,
    pub notice: Option<(String, bool)>,
}

pub enum Command {
    Sessions(watch::State),
    GamePaths(Vec<PathBuf>),
    AddBackground(String),
    RemoveBackground(PathBuf),
    SetSyncApp(SyncApp, bool),
    SetAutomatic(bool),
    KeepPowerPlan(bool),
    StartManual,
    Stop,
    Exit,
}

pub struct Service {
    pub input: Sender<Command>,
    worker: Option<JoinHandle<()>>,
}

impl Service {
    pub fn start(report: impl FnMut(Status) + Send + 'static) -> Self {
        let (input, commands) = mpsc::channel();
        let worker = thread::spawn(move || supervise(commands, report));
        Self {
            input,
            worker: Some(worker),
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.input.send(Command::Exit);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

enum Run {
    Automatic,
    Manual {
        until: Instant,
        following_games: bool,
    },
}

struct Session {
    device: Result<Booster, String>,
    active: Option<Run>,
    power_active: bool,
    priority: Result<BackgroundPriority, String>,
    game_paths: Option<Vec<PathBuf>>,
    automatic: bool,
    suppressed: bool,
    games: Vec<watch::Session>,
    detection_lost_at: Option<Instant>,
    preference: io::Result<PathBuf>,
    power_preference: io::Result<PathBuf>,
    keep_power_plan: bool,
    power_setting_error: Option<String>,
    setting_error: Option<String>,
}

fn supervise(commands: Receiver<Command>, mut report: impl FnMut(Status)) {
    let preference = data_dir().map(|dir| dir.join("booster-auto.json"));
    let setting = match &preference {
        Ok(path) => read_preference(path),
        Err(err) => Err(io::Error::other(err.to_string())),
    };
    let power_preference = data_dir().map(|dir| dir.join("booster-keep-power.json"));
    let power_setting = power_preference
        .as_ref()
        .map_err(|error| io::Error::other(error.to_string()))
        .and_then(|path| read_preference(path));
    let mut session = Session {
        device: Booster::open().map_err(|err| err.to_string()),
        active: None,
        power_active: false,
        priority: BackgroundPriority::open().map_err(|error| error.to_string()),
        game_paths: None,
        automatic: setting.as_ref().copied().unwrap_or(false),
        suppressed: false,
        games: Vec::new(),
        detection_lost_at: None,
        preference,
        power_preference,
        keep_power_plan: power_setting.as_ref().copied().unwrap_or(true),
        power_setting_error: power_setting.err().map(|error| error.to_string()),
        setting_error: setting.err().map(|err| err.to_string()),
    };
    let mut last_status = None;
    loop {
        let status = session.status();
        if last_status.as_ref() != Some(&status) {
            report(status.clone());
            last_status = Some(status);
        }
        let message = if session.active.is_some() {
            commands.recv_timeout(CHECK_INTERVAL)
        } else {
            commands.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        match message {
            Ok(Command::Exit) | Err(RecvTimeoutError::Disconnected) => return,
            Ok(Command::Sessions(state)) => session.update_games(state),
            Ok(Command::GamePaths(paths)) => {
                session.game_paths = Some(paths);
                session.refresh_priority();
            }
            Ok(Command::AddBackground(path)) => session.add_background(&path),
            Ok(Command::RemoveBackground(path)) => session.remove_background(&path),
            Ok(Command::SetSyncApp(app, enabled)) => session.set_sync_app(app, enabled),
            Ok(Command::SetAutomatic(enabled)) => session.set_automatic(enabled),
            Ok(Command::KeepPowerPlan(keep)) => session.set_keep_power_plan(keep),
            Ok(Command::StartManual) => session.start_manual(),
            Ok(Command::Stop) => session.stop(),
            Err(RecvTimeoutError::Timeout) => session.check_active(),
        }
    }
}

impl Session {
    fn status(&self) -> Status {
        let background = self
            .priority
            .as_ref()
            .map(BackgroundPriority::status)
            .map_err(Clone::clone);
        let lowered = background.as_ref().is_ok_and(|status| status.lowered != 0);
        let pending = self.device.as_ref().is_ok_and(Booster::pending);
        let mode = match &self.active {
            Some(Run::Automatic) if self.power_active || lowered => Mode::ActiveAutomatic,
            Some(Run::Manual { .. }) if self.power_active || lowered => Mode::ActiveManual,
            None if pending || lowered => Mode::RestoreRequired,
            _ if self.device.is_err() && self.priority.is_err() => Mode::Unavailable,
            _ if self.automatic && !self.suppressed => Mode::Waiting,
            _ => Mode::Off,
        };
        let notice = match &self.device {
            Err(error) => Some((error.clone(), true)),
            Ok(device) => device
                .notice()
                .map(|(text, error)| (text.to_owned(), error)),
        };
        Status {
            automatic: self.automatic,
            keep_power_plan: self.keep_power_plan,
            running: self.active.is_some(),
            power_active: self.power_active,
            background,
            mode,
            notice: self
                .setting_error
                .as_ref()
                .or(self.power_setting_error.as_ref())
                .map(|error| {
                    (
                        format!("Не удалось сохранить или прочитать настройку Booster: {error}"),
                        true,
                    )
                })
                .or(notice),
        }
    }

    fn set_keep_power_plan(&mut self, keep: bool) {
        if self.active.is_some() {
            return;
        }
        let result = self
            .power_preference
            .as_ref()
            .map_err(|error| io::Error::other(error.to_string()))
            .and_then(|path| store_preference(path, keep));
        match result {
            Ok(()) => {
                self.keep_power_plan = keep;
                self.power_setting_error = None;
            }
            Err(error) => self.power_setting_error = Some(error.to_string()),
        }
    }

    fn set_automatic(&mut self, enabled: bool) {
        let result = match &self.preference {
            Ok(path) => store_preference(path, enabled),
            Err(err) => Err(io::Error::other(err.to_string())),
        };
        if !enabled {
            self.automatic = false;
            self.reconcile();
        }
        match result {
            Ok(()) => {
                self.setting_error = None;
                self.automatic = enabled;
                self.suppressed = false;
                self.reconcile();
            }
            Err(err) => self.setting_error = Some(err.to_string()),
        }
    }

    fn update_games(&mut self, state: watch::State) {
        match state.1 {
            Ok(games) => {
                self.detection_lost_at = None;
                self.games = games;
                if self.games.is_empty() {
                    self.suppressed = false;
                    if matches!(
                        self.active,
                        Some(Run::Manual {
                            following_games: true,
                            ..
                        })
                    ) {
                        self.stop();
                    }
                }
                self.reconcile();
            }
            Err(_) => {
                self.detection_lost_at.get_or_insert_with(Instant::now);
                if let Ok(priority) = &mut self.priority {
                    priority.restore_all();
                }
                self.check_active();
            }
        }
    }

    fn reconcile(&mut self) {
        if matches!(self.active, Some(Run::Manual { .. })) {
            self.refresh_priority();
            return;
        }
        match automatic_action(
            self.automatic,
            self.active.is_some(),
            !self.games.is_empty() && (self.detection_lost_at.is_none() || self.active.is_some()),
            self.suppressed,
        ) {
            AutomaticAction::Start => {
                let game = self.games[0].name.clone();
                if !self.start(Run::Automatic, &game) {
                    self.suppressed = true;
                }
            }
            AutomaticAction::Stop => self.stop(),
            AutomaticAction::NoChange => self.refresh_priority(),
        }
    }

    fn start_manual(&mut self) {
        if self.active.is_none() {
            self.start(
                Run::Manual {
                    until: Instant::now() + MANUAL_LIMIT,
                    following_games: self.detection_lost_at.is_none() && !self.games.is_empty(),
                },
                "ручной сеанс",
            );
        }
    }

    fn start(&mut self, run: Run, game: &str) -> bool {
        if self.device.as_ref().is_ok_and(Booster::pending)
            || self
                .priority
                .as_ref()
                .is_ok_and(BackgroundPriority::has_changes)
        {
            return false;
        }
        self.power_active =
            !self.keep_power_plan && self.device.as_mut().is_ok_and(|device| device.start(game));
        if self.power_active
            || self
                .priority
                .as_ref()
                .is_ok_and(BackgroundPriority::has_rules)
        {
            self.active = Some(run);
            self.refresh_priority();
        }
        self.active.is_some()
    }

    fn add_background(&mut self, path: &str) {
        if let (Ok(priority), Some(games)) = (&mut self.priority, &self.game_paths) {
            priority.add(path, games);
            if self.active.is_none() && self.automatic && !self.games.is_empty() && !self.suppressed
            {
                self.reconcile();
            } else {
                self.refresh_priority();
            }
        }
    }

    fn remove_background(&mut self, path: &std::path::Path) {
        if let Ok(priority) = &mut self.priority {
            priority.remove(path);
            if self.active.is_some() && !self.power_active && !priority.has_rules() {
                self.stop();
            }
        }
    }

    fn set_sync_app(&mut self, app: SyncApp, enabled: bool) {
        let Ok(priority) = &mut self.priority else {
            return;
        };
        priority.set_sync_app(app, enabled);
        if self.active.is_some() && !self.power_active && !priority.has_rules() {
            self.stop();
        } else {
            self.reconcile();
        }
    }

    fn refresh_priority(&mut self) {
        if self.active.is_some()
            && self.detection_lost_at.is_none()
            && let (Ok(priority), Some(games)) = (&mut self.priority, &self.game_paths)
        {
            priority.refresh(games);
        }
    }

    fn stop(&mut self) {
        self.active = None;
        self.power_active = false;
        self.suppressed = !self.games.is_empty();
        if let Ok(device) = &mut self.device {
            device.restore();
        }
        if let Ok(priority) = &mut self.priority {
            priority.restore_all();
        }
    }

    fn check_active(&mut self) {
        if let Some(active) = &self.active {
            let expired = matches!(active, Run::Manual { until, .. } if Instant::now() >= *until);
            let detection_timeout = matches!(active, Run::Automatic)
                && self
                    .detection_lost_at
                    .is_some_and(|lost| lost.elapsed() >= DETECTION_GRACE);
            if expired || detection_timeout {
                self.stop();
                return;
            }
            if self.power_active
                && (!ac_powered() || !self.device.as_ref().is_ok_and(Booster::applied_now))
            {
                if let Ok(device) = &mut self.device {
                    device.restore();
                }
                self.power_active = false;
                if !self
                    .priority
                    .as_ref()
                    .is_ok_and(BackgroundPriority::has_rules)
                {
                    self.stop();
                    return;
                }
            }
            self.refresh_priority();
        }
    }
}

fn read_preference(path: &std::path::Path) -> io::Result<bool> {
    match File::open(path) {
        Ok(file) => Ok(serde_json::from_reader(file)?),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

fn store_preference(path: &std::path::Path, value: bool) -> io::Result<()> {
    if !value {
        return match fs::remove_file(path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        };
    }
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::other("Нет папки настроек Booster."))?;
    fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(file.as_file_mut(), &value)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}
