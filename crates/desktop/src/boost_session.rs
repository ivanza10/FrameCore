use crate::{
    background_actions::{AppStatus, Apps, SearchPause, SearchStatus},
    booster::{Booster, ac_powered},
    catalog::data_dir,
    memory_check::{self, StandbyTrim},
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
const MEMORY_COOLDOWN: Duration = Duration::from_secs(5 * 60);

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
    pub recommended: bool,
    pub keep_power_plan: bool,
    pub auto_trim: bool,
    pub can_trim: bool,
    pub memory_result: Option<Result<StandbyTrim, String>>,
    pub running: bool,
    pub power_active: bool,
    pub background: Result<priority::Status, String>,
    pub mode: Mode,
    pub notice: Option<(String, bool)>,
    pub last_session: Option<SessionReport>,
    pub comparison_hold: bool,
    pub closing: Result<AppStatus, String>,
    pub search: Result<SearchStatus, String>,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct SessionReport {
    pub game: String,
    pub seconds: u64,
    pub power: bool,
    pub cpu_processes: usize,
    pub eco_processes: usize,
    pub memory_processes: usize,
    pub standby: bool,
    pub closed_apps: Vec<String>,
    pub search_stopped: bool,
    pub adaptive_apps: std::collections::BTreeSet<String>,
}

pub enum Command {
    Sessions(watch::State),
    GamePaths(Vec<PathBuf>),
    AddBackground(String),
    RemoveBackground(PathBuf),
    SetSyncApp(SyncApp, bool),
    SetSyncProfile(bool),
    SetBrowsers(bool),
    SetEfficiency(bool),
    SetMemoryPriority(bool),
    SetAdaptiveBackground(bool),
    AddClosingApp(String),
    RemoveClosingApp(PathBuf),
    PauseWindowsSearch(bool),
    PrepareComparison(bool),
    EndComparison,
    EnableRecommended,
    SetAutomatic(bool),
    KeepPowerPlan(bool),
    AutoTrim(bool),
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
    recommended: bool,
    power_preference: io::Result<PathBuf>,
    keep_power_plan: bool,
    power_setting_error: Option<String>,
    auto_trim: bool,
    can_trim: bool,
    memory_result: Option<Result<StandbyTrim, String>>,
    last_trim: Option<Instant>,
    setting_error: Option<String>,
    session_report: Option<(Instant, SessionReport)>,
    last_session: Option<SessionReport>,
    comparison_hold: bool,
    closing: Result<Apps, String>,
    search: Result<SearchPause, String>,
    extra_actions_started: bool,
    closing_started: bool,
    search_started: bool,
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
    let memory_setting =
        data_dir().and_then(|dir| read_preference(&dir.join("booster-auto-trim.json")));
    let recommended = data_dir()
        .and_then(|dir| read_preference(&dir.join("booster-recommended.json")))
        .unwrap_or(false);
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
        recommended,
        power_preference,
        keep_power_plan: power_setting.as_ref().copied().unwrap_or(true),
        power_setting_error: power_setting.err().map(|error| error.to_string()),
        auto_trim: memory_setting.as_ref().copied().unwrap_or(false),
        can_trim: memory_check::can_trim_standby(),
        memory_result: memory_setting.err().map(|error| Err(error.to_string())),
        last_trim: None,
        setting_error: setting.err().map(|err| err.to_string()),
        session_report: None,
        last_session: None,
        comparison_hold: false,
        closing: Apps::open().map_err(|error| error.to_string()),
        search: SearchPause::open().map_err(|error| error.to_string()),
        extra_actions_started: false,
        closing_started: false,
        search_started: false,
    };
    let mut last_status = None;
    loop {
        let status = session.status();
        if last_status.as_ref() != Some(&status) {
            report(status.clone());
            last_status = Some(status);
        }
        let message =
            if session.active.is_some() || session.closing.as_ref().is_ok_and(Apps::pending) {
                commands.recv_timeout(CHECK_INTERVAL)
            } else {
                commands.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
        match message {
            Ok(Command::Exit) | Err(RecvTimeoutError::Disconnected) => {
                session.stop();
                return;
            }
            Ok(Command::Sessions(state)) => session.update_games(state),
            Ok(Command::GamePaths(paths)) => {
                session.game_paths = Some(paths);
                session.refresh_priority();
            }
            Ok(Command::AddBackground(path)) => session.add_background(&path),
            Ok(Command::RemoveBackground(path)) => session.remove_background(&path),
            Ok(Command::SetSyncApp(app, enabled)) => {
                session.configure_priority(|priority| priority.set_sync_app(app, enabled))
            }
            Ok(Command::SetSyncProfile(enabled)) => {
                if session.active.is_none() {
                    session.configure_priority(|priority| priority.set_sync_profile(enabled));
                }
            }
            Ok(Command::SetBrowsers(enabled)) => {
                session.configure_priority(|priority| priority.set_browsers(enabled))
            }
            Ok(Command::SetEfficiency(enabled)) => {
                if session.active.is_none() {
                    session.configure_priority(|priority| priority.set_efficiency(enabled));
                }
            }
            Ok(Command::SetMemoryPriority(enabled)) => {
                if session.active.is_none() {
                    session.configure_priority(|priority| priority.set_memory_priority(enabled));
                }
            }
            Ok(Command::SetAdaptiveBackground(enabled)) => {
                if enabled && session.active.is_none() {
                    session.suppressed = false;
                }
                session.configure_priority(|priority| priority.set_adaptive(enabled));
            }
            Ok(Command::AddClosingApp(path)) => session.add_closing_app(&path),
            Ok(Command::RemoveClosingApp(path)) => {
                if session.active.is_none()
                    && let Ok(apps) = &mut session.closing
                {
                    apps.set_rule(path, false);
                }
            }
            Ok(Command::PauseWindowsSearch(enabled)) => {
                if session.active.is_none()
                    && let Ok(search) = &mut session.search
                {
                    search.set_enabled(enabled);
                }
            }
            Ok(Command::SetAutomatic(enabled)) => session.set_automatic(enabled),
            Ok(Command::EnableRecommended) => session.enable_recommended(),
            Ok(Command::KeepPowerPlan(keep)) => session.set_keep_power_plan(keep),
            Ok(Command::AutoTrim(enabled)) => session.set_auto_trim(enabled),
            Ok(Command::StartManual) => session.start_manual(),
            Ok(Command::PrepareComparison(on)) => session.prepare_comparison(on),
            Ok(Command::EndComparison) => session.end_comparison(),
            Ok(Command::Stop) => session.stop(),
            Err(RecvTimeoutError::Timeout) => session.check_active(),
        }
    }
}

impl Session {
    fn status(&mut self) -> Status {
        let mut closing = self
            .closing
            .as_mut()
            .map(Apps::status)
            .map_err(|error| error.clone());
        let search = self
            .search
            .as_ref()
            .map(SearchPause::status)
            .map_err(Clone::clone);
        let background = self
            .priority
            .as_ref()
            .map(BackgroundPriority::status)
            .map_err(Clone::clone);
        let lowered = background.as_ref().is_ok_and(|status| status.lowered != 0);
        let trimmed = self.memory_result.as_ref().is_some_and(Result::is_ok);
        if let Some((_, report)) = &mut self.session_report {
            report.power |= self.power_active;
            report.standby |= trimmed;
            if let Ok(background) = &background {
                report.cpu_processes = report.cpu_processes.max(background.lowered);
                report.eco_processes = report.eco_processes.max(background.efficient_processes);
                report.memory_processes =
                    report.memory_processes.max(background.low_memory_processes);
                report
                    .adaptive_apps
                    .extend(background.adaptive_paths.iter().filter_map(|path| {
                        path.file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                    }));
            }
        }
        let pending = self.device.as_ref().is_ok_and(Booster::pending);
        let service_stopped =
            self.search_started && search.as_ref().is_ok_and(|status| status.stopped);
        if self.active.is_some()
            && !self.closing_started
            && let Ok(status) = &mut closing
        {
            status.closed.clear();
        }
        let closed = self.closing_started
            && closing
                .as_ref()
                .is_ok_and(|status| !status.closed.is_empty());
        let changed = self.power_active || lowered || trimmed || service_stopped || closed;
        let extra_pending = search.as_ref().is_ok_and(|status| status.pending)
            || closing.as_ref().is_ok_and(|status| status.restoring);
        if let Some((_, report)) = &mut self.session_report {
            report.search_stopped |= service_stopped;
            if self.closing_started
                && let Ok(status) = &closing
            {
                report.closed_apps.clone_from(&status.closed);
            }
        }
        let mode = match &self.active {
            Some(Run::Automatic) if changed => Mode::ActiveAutomatic,
            Some(Run::Manual { .. }) if changed => Mode::ActiveManual,
            None if pending || lowered || extra_pending => Mode::RestoreRequired,
            _ if self.device.is_err() && self.priority.is_err() => Mode::Unavailable,
            _ if self.automatic && !self.suppressed && !self.comparison_hold => Mode::Waiting,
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
            recommended: self.recommended,
            keep_power_plan: self.keep_power_plan,
            auto_trim: self.auto_trim,
            can_trim: self.can_trim,
            memory_result: self.memory_result.clone(),
            running: self.active.is_some(),
            power_active: self.power_active,
            background,
            mode,
            last_session: self.last_session.clone(),
            comparison_hold: self.comparison_hold,
            closing,
            search,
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

    fn save_auto_trim(&mut self, enabled: bool) -> io::Result<()> {
        store_preference(&data_dir()?.join("booster-auto-trim.json"), enabled)?;
        self.auto_trim = enabled;
        self.memory_result = None;
        Ok(())
    }

    fn set_auto_trim(&mut self, enabled: bool) {
        match self.save_auto_trim(enabled) {
            Ok(()) => {
                if self.active.is_some() && !self.has_actions() {
                    self.stop();
                } else {
                    self.reconcile();
                }
            }
            Err(error) => {
                self.memory_result =
                    Some(Err(format!("Не удалось сохранить настройку RAM: {error}")))
            }
        }
    }

    fn has_actions(&self) -> bool {
        self.power_active
            || (self.auto_trim && self.can_trim)
            || self
                .closing
                .as_ref()
                .is_ok_and(|apps| !apps.paths().is_empty())
            || self.search.as_ref().is_ok_and(SearchPause::enabled)
            || self
                .priority
                .as_ref()
                .is_ok_and(BackgroundPriority::has_rules)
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
                if enabled && let Ok(priority) = &mut self.priority {
                    priority.initialize_sync_profile();
                }
                self.automatic = enabled;
                self.suppressed = false;
                self.reconcile();
            }
            Err(err) => self.setting_error = Some(err.to_string()),
        }
    }

    fn enable_recommended(&mut self) {
        if self.active.is_some() || self.comparison_hold {
            return;
        }
        let result = (|| {
            let priority = self
                .priority
                .as_mut()
                .map_err(|error| io::Error::other(error.clone()))?;
            priority.set_sync_profile(true);
            if let Some(error) = priority.status().error {
                return Err(io::Error::other(error));
            }
            priority.set_memory_priority(true);
            if let Some(error) = priority.status().error {
                return Err(io::Error::other(error));
            }
            self.save_auto_trim(true)?;
            store_preference(&data_dir()?.join("booster-recommended.json"), true)
        })();
        match result {
            Ok(()) => {
                self.recommended = true;
                self.set_automatic(true);
            }
            Err(error) => self.setting_error = Some(error.to_string()),
        }
    }

    fn update_games(&mut self, state: watch::State) {
        match state.1 {
            Ok(games) => {
                self.detection_lost_at = None;
                let game_closed = games.is_empty() && !self.games.is_empty();
                self.games = games;
                if self.games.is_empty() {
                    if game_closed && self.comparison_hold {
                        self.end_comparison();
                    }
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
            self.automatic && !self.comparison_hold,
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

    fn prepare_comparison(&mut self, on: bool) {
        self.comparison_hold = true;
        if on {
            if matches!(self.active, Some(Run::Automatic)) {
                self.active = Some(Run::Manual {
                    until: Instant::now() + MANUAL_LIMIT,
                    following_games: true,
                });
            } else {
                self.start_manual();
            }
        } else {
            self.stop();
        }
    }

    fn end_comparison(&mut self) {
        if self.comparison_hold {
            self.stop();
            self.comparison_hold = false;
            self.suppressed = false;
            self.reconcile();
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
        if self.has_actions() {
            self.extra_actions_started = false;
            self.closing_started = false;
            self.search_started = false;
            self.memory_result = None;
            self.session_report = Some((
                Instant::now(),
                SessionReport {
                    game: game.into(),
                    ..Default::default()
                },
            ));
            self.active = Some(run);
            self.refresh_priority();
            self.apply_extra_actions();
        }
        self.active.is_some()
    }

    fn add_closing_app(&mut self, path: &str) {
        if self.active.is_some() {
            return;
        }
        if let (Ok(apps), Ok(priority), Some(games)) =
            (&mut self.closing, &self.priority, &self.game_paths)
        {
            match priority.validate_close_path(path, games) {
                Ok(path) => apps.set_rule(path, true),
                Err(error) => apps.notice(error.to_string()),
            }
        }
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
            if self.active.is_some() && !self.has_actions() {
                self.stop();
            }
        }
    }

    fn configure_priority(&mut self, configure: impl FnOnce(&mut BackgroundPriority)) {
        let Ok(priority) = &mut self.priority else {
            return;
        };
        configure(priority);
        if self.active.is_some() && !self.has_actions() {
            self.stop();
        } else {
            self.reconcile();
        }
    }

    fn refresh_priority(&mut self) {
        let game_in_front = self.foreground_game();
        if self.active.is_some()
            && self.detection_lost_at.is_none()
            && let (Ok(priority), Some(games)) = (&mut self.priority, &self.game_paths)
        {
            priority.refresh(games, game_in_front);
        }
    }

    fn stop(&mut self) {
        if let Some((started, mut report)) = self.session_report.take() {
            report.seconds = started.elapsed().as_secs();
            self.last_session = Some(report);
        }
        self.active = None;
        self.extra_actions_started = false;
        self.closing_started = false;
        self.search_started = false;
        self.power_active = false;
        self.suppressed = !self.games.is_empty();
        if let Ok(device) = &mut self.device {
            device.restore();
        }
        if let Ok(priority) = &mut self.priority {
            priority.restore_all();
        }
        if let Ok(apps) = &mut self.closing {
            apps.stop();
        }
        if let Ok(search) = &mut self.search {
            search.restore();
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
                if !self.has_actions() {
                    self.stop();
                    return;
                }
            }
            self.refresh_priority();
            self.apply_extra_actions();
            if let Ok(search) = &mut self.search {
                search.observe();
            }
            self.check_memory_pressure();
        }
    }

    fn apply_extra_actions(&mut self) {
        if self.extra_actions_started || self.detection_lost_at.is_some() {
            return;
        }
        let Some(game_pid) = self.foreground_game() else {
            return;
        };
        self.extra_actions_started = true;
        if let (Ok(apps), Ok(priority), Some(games)) =
            (&mut self.closing, &self.priority, &self.game_paths)
            && !apps.paths().is_empty()
        {
            match priority.close_targets(apps.paths(), games) {
                Ok(targets) => self.closing_started = apps.start(targets, game_pid),
                Err(error) => {
                    apps.notice(format!("Не удалось проверить фоновые приложения: {error}"))
                }
            }
        }
        if let Ok(search) = &mut self.search
            && !search.pending()
        {
            search.pause();
            self.search_started = search.pending();
        }
    }

    fn foreground_game(&self) -> Option<u32> {
        if self.games.is_empty() {
            return None;
        }
        let pid = crate::background_actions::foreground_pid();
        self.games.iter().any(|game| game.pid == pid).then_some(pid)
    }

    fn check_memory_pressure(&mut self) {
        if !self.auto_trim
            || !self.can_trim
            || self.memory_result.is_some()
            || self.detection_lost_at.is_some()
            || self.games.is_empty()
            || self
                .last_trim
                .is_some_and(|attempt| attempt.elapsed() < MEMORY_COOLDOWN)
        {
            return;
        }
        if self.foreground_game().is_some() && memory_check::windows_low_memory() == Some(true) {
            self.last_trim = Some(Instant::now());
            self.memory_result = Some(memory_check::trim_low_priority_standby());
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
