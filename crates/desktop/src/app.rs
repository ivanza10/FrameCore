use crate::{
    background, boost_session, capture, catalog, comparison, design, hardware, memory_check, tray,
    update, watch,
};
use eframe::egui::{
    self, ComboBox, Context, Frame, Label, RichText, ScrollArea, Stroke, TextEdit, Ui,
    ViewportBuilder, ViewportCommand,
};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

pub fn run() -> eframe::Result {
    let hidden_start = std::env::args_os().any(|arg| arg == background::START_IN_TRAY);
    let (instance, startup_error) = match background::Instance::acquire(!hidden_start) {
        Ok(Some(instance)) => (Some(instance), None),
        Ok(None) => return Ok(()),
        Err(err) => (
            None,
            Some(format!("Проверка второго экземпляра недоступна: {err}")),
        ),
    };
    let (sender, events) = mpsc::channel();
    let wake = Arc::new(OnceLock::<Context>::new());
    let make_notifier = || {
        let (sender, wake) = (sender.clone(), Arc::clone(&wake));
        move |event| {
            let delivered = sender.send(event).is_ok();
            if delivered && let Some(ctx) = wake.get() {
                ctx.request_repaint();
            }
            delivered
        }
    };
    let notify = make_notifier();
    let tray = tray::Tray::new(move |action| {
        notify(Event::Tray(action));
    })
    .map_err(|err| err.to_string());
    let activation_error = instance.as_ref().and_then(|instance| {
        let notify = make_notifier();
        instance
            .listen(move || notify(Event::Tray(tray::Action::Open)))
            .err()
            .map(|err| format!("Повторный запуск не сможет открыть текущее окно: {err}"))
    });

    let notify = make_notifier();
    let tray_status = tray.as_ref().ok().map(tray::Tray::status_handle);
    let history = Arc::new(std::sync::Mutex::new(crate::history::History::open()));
    let worker_history = history.clone();
    let booster = boost_session::Service::start(move |status| {
        if let Some(tray_status) = tray_status {
            use boost_session::Mode;
            let indicator = match status.mode {
                Mode::ActiveAutomatic | Mode::ActiveManual => tray::Indicator::Active,
                Mode::RestoreRequired | Mode::Unavailable => tray::Indicator::Problem,
                _ if status.notice.as_ref().is_some_and(|(_, failure)| *failure) => {
                    tray::Indicator::Problem
                }
                Mode::Waiting => tray::Indicator::Waiting,
                Mode::Off => tray::Indicator::Off,
            };
            tray_status.set(indicator);
        }
        if let Ok(mut log) = worker_history.lock() {
            log.observe(action_sample(&status));
        }
        notify(Event::BoostStatus(Box::new(status)));
    });
    let boost_input = booster.input.clone();
    let (watch_targets, targets) = mpsc::channel();
    let notify = make_notifier();
    thread::spawn(move || {
        watch::watch(targets, |state| {
            let _ = boost_input.send(boost_session::Command::Sessions(state.clone()));
            notify(Event::Sessions(state));
        });
    });
    let notify = make_notifier();
    scan_inventory(watch_targets.clone(), booster.input.clone(), move |event| {
        notify(event);
    });
    let notify = make_notifier();
    thread::spawn(move || {
        let status = match update::check() {
            Ok(Some(release)) => update::Status::Available(release),
            Ok(None) => update::Status::Current,
            Err(error) => update::Status::Error(error),
        };
        notify(Event::Update(status));
    });

    let mut latest_inventory = None;
    let mut latest_sessions = None;
    let mut latest_boost = None;
    let mut latest_update = None;
    if hidden_start && tray.is_ok() {
        // Keep only the newest state while no GUI exists. The watcher runs in this mode too.
        loop {
            match events.recv() {
                Ok(Event::Tray(tray::Action::Open)) => break,
                Ok(event @ Event::Inventory(..)) => latest_inventory = Some(event),
                Ok(event @ Event::Sessions(..)) => latest_sessions = Some(event),
                Ok(event @ Event::BoostStatus(..)) => latest_boost = Some(event),
                Ok(event @ Event::Update(..)) => latest_update = Some(event),
                Ok(Event::Tray(tray::Action::Exit)) | Err(_) => return Ok(()),
                Ok(_) => {}
            }
        }
    }
    let startup_events = [
        latest_inventory,
        latest_sessions,
        latest_boost,
        latest_update,
    ]
    .into_iter()
    .flatten()
    .collect();
    let background = Background {
        history,
        startup_events,
        sender,
        events,
        watch_targets,
        tray,
        booster,
        startup_error: startup_error.or(activation_error),
    };
    eframe::run_native(
        "FrameCore",
        eframe::NativeOptions {
            viewport: ViewportBuilder::default()
                .with_inner_size([1040.0, 720.0])
                .with_min_inner_size([460.0, 400.0]),
            ..Default::default()
        },
        Box::new(move |cc| {
            let _ = wake.set(cc.egui_ctx.clone());
            design::setup(&cc.egui_ctx);
            Ok(Box::new(App::new(background)))
        }),
    )
}

fn scan_inventory(
    watch_targets: Sender<Vec<watch::Target>>,
    boost_input: Sender<boost_session::Command>,
    notify: impl FnOnce(Event) + Send + 'static,
) {
    thread::spawn(move || {
        let inventory = catalog::discover();
        let targets: Vec<_> = inventory
            .games
            .iter()
            .filter_map(|game| {
                watch::Target::new(game.name.clone(), game.confirmed_executable()?).ok()
            })
            .collect();
        let mut protected = inventory
            .games
            .iter()
            .filter_map(|game| game.directory.canonicalize().ok())
            .filter(|directory| directory.parent().is_some())
            .collect::<Vec<_>>();
        protected.extend(
            targets
                .iter()
                .map(|target| target.executable().to_path_buf()),
        );
        let _ = boost_input.send(boost_session::Command::GamePaths(protected));
        let _ = watch_targets.send(targets);
        notify(Event::Inventory(inventory));
    });
}

struct Background {
    history: Arc<std::sync::Mutex<crate::history::History>>,
    startup_events: VecDeque<Event>,
    sender: Sender<Event>,
    events: Receiver<Event>,
    watch_targets: Sender<Vec<watch::Target>>,
    tray: Result<tray::Tray, String>,
    booster: boost_session::Service,
    startup_error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Page {
    Testing,
    Games,
    Booster,
    System,
    Maintenance,
}

enum Event {
    Export(Result<PathBuf, String>),
    Tray(tray::Action),
    Inventory(catalog::Inventory),
    Sessions(watch::State),
    BoostStatus(Box<boost_session::Status>),
    MemorySnapshot(bool, Result<memory_check::Snapshot, String>),
    OwnMemoryTrim(Result<memory_check::OwnTrim, String>),
    OpenWindows(Result<Vec<watch::Session>, String>),
    SystemSnapshot(u64, Result<(hardware::Hardware, hardware::Usage), String>),
    Benchmark(Result<capture::Benchmark, String>),
    Update(update::Status),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecordedBoost {
    On,
    Off,
    Mixed,
    Unknown,
}

impl RecordedBoost {
    fn from_status(status: Option<&boost_session::Status>) -> Self {
        match status {
            Some(status) if status.mode.active() => Self::On,
            Some(status)
                if matches!(
                    status.mode,
                    boost_session::Mode::Off | boost_session::Mode::Waiting
                ) =>
            {
                Self::Off
            }
            _ => Self::Unknown,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::On => "Booster включён",
            Self::Off => "Booster выключен",
            Self::Mixed => "Booster включали или выключали во время замера",
            Self::Unknown => "Состояние Booster неизвестно",
        }
    }
}

struct Baseline {
    csv: PathBuf,
    executable: PathBuf,
    name: String,
    mode: RecordedBoost,
    diagnostics: bool,
    seconds: f64,
    average_fps: f64,
    low_fps: Option<f64>,
    slow_per_minute: f64,
}

struct SeriesRun {
    events: Vec<comparison::ActionSample>,
    name: String,
    conditions: comparison::Conditions,
    profile: comparison::Profile,
    framecore: Option<comparison::FrameCoreActions>,
    lowered_at_start: usize,
}

impl Baseline {
    fn from_result(result: &capture::Benchmark, mode: RecordedBoost) -> Self {
        Self {
            csv: result.csv.clone(),
            executable: result.executable.clone(),
            name: result.name.clone(),
            mode,
            diagnostics: result.diagnostics.is_some(),
            seconds: result.capture.duration_seconds(),
            average_fps: result.capture.average_fps,
            low_fps: result.capture.low_1_fps,
            slow_per_minute: result.capture.slow_frames_per_minute(),
        }
    }
}

struct App {
    page: Page,
    backdrop: design::Backdrop,
    startup_events: VecDeque<Event>,
    events: Receiver<Event>,
    sender: Sender<Event>,
    sampler_generation: u64,
    sample_pending: bool,
    inventory_pending: bool,
    inventory_error: Option<String>,
    folders: Vec<PathBuf>,
    folder_path: String,
    folder_error: Option<String>,
    watch_targets: Sender<Vec<watch::Target>>,
    tray: Result<tray::Tray, String>,
    window_hidden: bool,
    window_behavior: background::WindowBehavior,
    window_behavior_error: Option<String>,
    exit_requested: bool,
    update_status: update::Status,
    previous_update_failure: Option<String>,
    startup_error: Option<String>,
    exit_message: bool,
    sessions: Option<watch::State>,
    booster: boost_session::Service,
    boost_status: Option<boost_session::Status>,
    background_exe: String,
    closing_exe: String,
    memory_before: Option<memory_check::Snapshot>,
    memory_after: Option<memory_check::Snapshot>,
    memory_pending: bool,
    maintenance: crate::maintenance::Panel,
    windows_tuning: crate::windows_tuning::Panel,
    game_profile_target: Option<PathBuf>,
    memory_error: Option<String>,
    own_trim: Option<memory_check::OwnTrim>,
    baseline: Option<Baseline>,
    comparison: comparison::Journal,
    comparison_loaded: bool,
    comparison_name: String,
    comparison_suite: comparison::Suite,
    armed: Option<(comparison::Profile, Instant, PathBuf)>,
    external_confirmed: bool,
    external_running: bool,
    exporting: bool,
    restore_open: bool,
    recovery_requested: Option<u64>,
    restore_result: Option<String>,
    history: Arc<std::sync::Mutex<crate::history::History>>,
    comparison_status: Option<(String, bool)>,
    series_run: Option<SeriesRun>,
    recorded_boost: RecordedBoost,
    games: Vec<catalog::Game>,
    manual_games: Vec<catalog::Game>,
    selected: Option<usize>,
    manual_target: bool,
    executable: String,
    manual_name: String,
    manual_executable: String,
    open_windows: Option<Result<Vec<watch::Session>, String>>,
    windows_pending: bool,
    presentmon: String,
    seconds: u64,
    comparison_with_load: bool,
    started: Option<Instant>,
    cancel: Arc<AtomicBool>,
    result: Option<capture::Benchmark>,
    error: Option<String>,
    manual_error: Option<String>,
    hardware: Option<Result<hardware::Hardware, String>>,
    usage: Option<hardware::Usage>,
}

impl App {
    fn new(background: Background) -> Self {
        let Background {
            history,
            startup_events,
            sender,
            events,
            watch_targets,
            tray,
            booster,
            startup_error,
        } = background;
        let window_behavior = background::WindowBehavior::load();
        let window_behavior_error = window_behavior.as_ref().err().map(ToString::to_string);
        Self {
            page: Page::Booster,
            backdrop: design::Backdrop::default(),
            startup_events,
            events,
            sender,
            sampler_generation: 0,
            sample_pending: false,
            inventory_pending: true,
            inventory_error: None,
            folders: Vec::new(),
            folder_path: String::new(),
            folder_error: None,
            watch_targets,
            tray,
            window_hidden: false,
            window_behavior: window_behavior.unwrap_or_default(),
            window_behavior_error,
            exit_requested: false,
            update_status: update::Status::Checking,
            previous_update_failure: update::previous_failure(),
            startup_error,
            exit_message: false,
            sessions: None,
            booster,
            boost_status: None,
            background_exe: String::new(),
            closing_exe: String::new(),
            memory_before: None,
            memory_after: None,
            memory_pending: false,
            maintenance: crate::maintenance::Panel::default(),
            windows_tuning: crate::windows_tuning::Panel::default(),
            game_profile_target: None,
            memory_error: None,
            own_trim: None,
            baseline: None,
            comparison: comparison::Journal::default(),
            comparison_loaded: false,
            comparison_name: String::new(),
            comparison_suite: comparison::Suite::Effect,
            armed: None,
            external_confirmed: false,
            external_running: false,
            exporting: false,
            restore_open: false,
            recovery_requested: None,
            restore_result: None,
            history,
            comparison_status: None,
            series_run: None,
            recorded_boost: RecordedBoost::Unknown,
            games: Vec::new(),
            manual_games: Vec::new(),
            selected: None,
            manual_target: false,
            executable: String::new(),
            manual_name: String::new(),
            manual_executable: String::new(),
            open_windows: None,
            windows_pending: false,
            presentmon: capture::packaged_presentmon()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            seconds: 60,
            comparison_with_load: false,
            started: None,
            cancel: Arc::new(AtomicBool::new(false)),
            result: None,
            error: None,
            manual_error: None,
            hardware: None,
            usage: None,
        }
    }

    fn refresh_games(&mut self, ctx: &Context) {
        self.inventory_pending = true;
        let (sender, ctx) = (self.sender.clone(), ctx.clone());
        scan_inventory(
            self.watch_targets.clone(),
            self.booster.input.clone(),
            move |event| post(&sender, &ctx, event),
        );
    }

    fn request_sample(&mut self, ctx: &Context) {
        if self.sample_pending || self.started.is_some() || self.memory_pending {
            return;
        }
        self.sampler_generation = self.sampler_generation.wrapping_add(1);
        self.sample_pending = true;
        let generation = self.sampler_generation;
        let (sender, ctx) = (self.sender.clone(), ctx.clone());
        thread::spawn(move || {
            let snapshot = hardware::Scanner::new()
                .map(|(mut scanner, hardware)| (hardware, scanner.sample()));
            post(&sender, &ctx, Event::SystemSnapshot(generation, snapshot));
        });
    }

    fn clear_snapshot(&mut self) {
        if self.sample_pending {
            // Discard a snapshot that finishes after leaving the screen.
            self.sampler_generation = self.sampler_generation.wrapping_add(1);
            self.sample_pending = false;
        }
        self.hardware = None;
        self.usage = None;
    }

    fn select(&mut self, index: usize) {
        self.selected = Some(index);
        self.manual_target = false;
        self.executable = self.games[index]
            .executable
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        self.error = None;
    }

    fn automatic_recording_target(&self) -> Option<&watch::Session> {
        if self.selected.is_some() || self.manual_target {
            return None;
        }
        let (_, Ok(sessions)) = self.sessions.as_ref()? else {
            return None;
        };
        match sessions.as_slice() {
            [session] => Some(session),
            _ => None,
        }
    }

    fn start(&mut self, ctx: &Context, profile: Option<comparison::Profile>, with_load: bool) {
        if matches!(self.update_status, update::Status::Downloading) {
            self.error = Some("Дождитесь загрузки обновления перед замером.".into());
            return;
        }
        if self.memory_pending {
            self.error = Some("Дождитесь завершения операции с памятью.".into());
            return;
        }
        let (executable, name) = if let Some(session) = self.automatic_recording_target() {
            (session.executable.clone(), session.name.clone())
        } else if let Some(executable) = catalog::exe_path(&self.executable) {
            let name = self
                .selected
                .and_then(|i| self.games.get(i))
                .map(|game| game.name.clone())
                .unwrap_or_else(|| {
                    executable
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                });
            (executable, name)
        } else {
            self.error = Some("Выберите игру из списка или укажите её .exe в разделе «Параметры замера». Если распознана только одна запущенная игра, FrameCore может выбрать её автоматически.".into());
            return;
        };
        let Some(presentmon) = catalog::exe_path(&self.presentmon) else {
            self.error = Some("Не найден файл для записи FPS. Укажите путь в разделе «Тестирование» → «Разовый замер и путь к PresentMon».".into());
            return;
        };
        if executable == presentmon {
            self.error = Some(
                "В настройках записи FPS укажите PresentMon.exe, а в поле игры — файл .exe игры."
                    .into(),
            );
            return;
        }
        let boost = RecordedBoost::from_status(self.boost_status.as_ref());
        self.series_run = if let Some(profile) = profile {
            match self.prepare_series(profile, &executable, &presentmon, boost, with_load) {
                Ok(run) => Some(run),
                Err(error) => {
                    self.comparison_status = Some((error, true));
                    return;
                }
            }
        } else {
            None
        };
        if self.series_run.is_some() {
            self.comparison_status = None;
        }
        let (sender, ctx, seconds) = (self.sender.clone(), ctx.clone(), self.seconds);
        let memory_profile = profile.is_some_and(comparison::Profile::memory_series);
        let collect_diagnostics = with_load || memory_profile;
        let trim_standby = profile.is_some_and(comparison::Profile::requires_trim);
        self.cancel.store(false, Ordering::Relaxed);
        let cancel = Arc::clone(&self.cancel);
        self.started = Some(Instant::now());
        self.error = None;
        self.result = None;
        self.recorded_boost = boost;
        thread::spawn(move || {
            let result = capture::run(
                name,
                executable,
                presentmon,
                seconds,
                collect_diagnostics,
                trim_standby,
                &cancel,
            );
            post(&sender, &ctx, Event::Benchmark(result));
        });
    }

    fn prepare_series(
        &self,
        profile: comparison::Profile,
        executable: &std::path::Path,
        presentmon: &std::path::Path,
        boost: RecordedBoost,
        with_load: bool,
    ) -> Result<SeriesRun, String> {
        let status = self
            .boost_status
            .as_ref()
            .ok_or("Дождитесь статуса Booster.")?;
        if !status.comparison_hold && status.auto_trim && (status.can_trim || status.helper_ready) {
            return Err("Перед серией отключите автоочистку во вкладке «Ускорение». Серия сама управляет очисткой по сценарию прогона.".into());
        }
        if profile.requires_framecore() {
            if boost != RecordedBoost::On {
                return Err(
                    "Для прогона FrameCore дождитесь, пока Booster применит хотя бы одно действие."
                        .into(),
                );
            }
        } else if boost != RecordedBoost::Off
            || status.running
            || (status.automatic && !status.comparison_hold)
        {
            return Err(
                "Остановите Booster FrameCore и отключите его автозапуск для этого прогона.".into(),
            );
        }
        let name = self.comparison_name.trim().to_owned();
        let canonical =
            |path: &std::path::Path| path.canonicalize().map_err(|error| error.to_string());
        let conditions = comparison::Conditions {
            executable: canonical(executable)?,
            presentmon: canonical(presentmon)?,
            seconds: self.seconds,
            diagnostics: with_load || profile.memory_series(),
            version: env!("CARGO_PKG_VERSION").into(),
        };
        let framecore = profile
            .requires_framecore()
            .then(|| comparison::FrameCoreActions {
                power_active: status.power_active,
                efficiency: status
                    .background
                    .as_ref()
                    .is_ok_and(|background| background.efficiency),
                sync_profile: status
                    .background
                    .as_ref()
                    .is_ok_and(|background| background.sync_profile == Some(true)),
                memory_priority: status
                    .background
                    .as_ref()
                    .is_ok_and(|background| background.memory_priority),
                closing_apps: status
                    .closing
                    .as_ref()
                    .map_or_else(|_| Vec::new(), |apps| apps.paths.clone()),
                pause_windows_search: status.search.as_ref().is_ok_and(|search| search.enabled),
                adaptive_background: status
                    .background
                    .as_ref()
                    .is_ok_and(|background| background.adaptive_enabled),
                game_runtime: status.runtime.as_ref().map_or_else(
                    |_| serde_json::Value::Null,
                    |runtime| {
                        let rule = runtime
                            .overrides
                            .iter()
                            .find(|rule| rule.executable == executable);
                        let policy = rule.and_then(|rule| rule.policy).unwrap_or(runtime.policy);
                        let genre = rule
                            .and_then(|rule| rule.genre)
                            .unwrap_or_else(|| crate::genres::detect(executable));
                        serde_json::json!({ "policy": policy, "genre": genre })
                    },
                ),
                background_paths: status
                    .background
                    .as_ref()
                    .map_or_else(|_| Vec::new(), |background| background.paths.clone()),
                sync_apps: status.background.as_ref().map_or_else(
                    |_| Vec::new(),
                    |background| {
                        background
                            .sync_apps
                            .iter()
                            .map(|app| app.label().to_owned())
                            .collect()
                    },
                ),
                browsers: status.background.as_ref().map_or_else(
                    |_| Vec::new(),
                    |background| {
                        background
                            .browsers
                            .iter()
                            .map(|app| app.label().to_owned())
                            .collect()
                    },
                ),
            });
        if let Some(series) = self.comparison.get(&name) {
            if series.next() != profile {
                return Err(
                    "Это название уже используется другой серией. Укажите новое название.".into(),
                );
            }
            series.check(&conditions)?;
            if let Some(actions) = &framecore {
                series.check_framecore(actions)?;
            }
        }
        Ok(SeriesRun {
            events: vec![action_sample(status)],
            name,
            conditions,
            profile,
            framecore,
            lowered_at_start: status
                .background
                .as_ref()
                .map_or(0, |background| background.lowered),
        })
    }

    fn finish_series(&mut self, run: SeriesRun, result: &capture::Benchmark) -> Result<(), String> {
        let expected = if run.profile.requires_framecore() {
            RecordedBoost::On
        } else {
            RecordedBoost::Off
        };
        result.capture.validate_run(run.conditions.seconds)?;
        if self.recorded_boost != expected {
            return Err(
                "Состояние Booster изменилось. Прогон не добавлен в серию, CSV сохранён.".into(),
            );
        }
        if result.cancelled
            || result.executable != run.conditions.executable
            || (run.conditions.diagnostics && !matches!(&result.diagnostics, Some(Ok(_))))
        {
            return Err(
                "Прогон неполный или не удалось записать показатели ПК. CSV сохранён отдельно."
                    .into(),
            );
        }
        let low_fps = result
            .capture
            .low_1_fps
            .ok_or("Кадров недостаточно для расчёта 1% Low.")?;
        let trim_available_bytes = if run.profile.requires_trim() {
            match &result.standby_trim {
                Some(Ok(trim)) => Some([trim.available_before_bytes, trim.available_after_bytes]),
                Some(Err(error)) => {
                    return Err(format!("{error} Прогон не добавлен, CSV сохранён."));
                }
                None => return Err("Очистка не успела выполниться. Прогон не добавлен.".into()),
            }
        } else {
            None
        };
        let dir = catalog::data_dir().map_err(|error| error.to_string())?;
        self.comparison = comparison::Journal::append(
            &dir,
            run.name,
            run.conditions,
            comparison::Run {
                events: run.events,
                profile: run.profile,
                csv: result.csv.clone(),
                average_fps: result.capture.average_fps,
                low_fps,
                slow_per_minute: result.capture.slow_frames_per_minute(),
                available_memory_bytes: result.median_available_memory,
                framecore: run.framecore,
                lowered_at_start: run.lowered_at_start,
                trim_available_bytes,
            },
        )
        .map_err(|error| format!("Не удалось добавить прогон: {error}"))?;
        Ok(())
    }

    fn save_game(&mut self, ctx: &Context) {
        let name = self.manual_name.trim();
        let Some(executable) = catalog::exe_path(&self.manual_executable) else {
            self.manual_error = Some("Укажите путь к существующему файлу .exe игры.".into());
            return;
        };
        if name.is_empty() {
            self.manual_error = Some("Введите название игры.".into());
            return;
        }
        let game = catalog::Game {
            name: name.to_owned(),
            source: catalog::MANUAL_SOURCE.into(),
            directory: executable.parent().map(PathBuf::from).unwrap_or_default(),
            executable: Some(executable),
        };
        match catalog::add_manual(game) {
            Ok(()) => {
                self.manual_error = None;
                self.manual_name.clear();
                self.manual_executable.clear();
                self.open_windows = None;
                self.refresh_games(ctx);
            }
            Err(err) => self.manual_error = Some(format!("Не удалось сохранить игру: {err}")),
        }
    }

    fn scan_open_windows(&mut self, ctx: &Context) {
        self.windows_pending = true;
        let (sender, ctx) = (self.sender.clone(), ctx.clone());
        thread::spawn(move || {
            let windows = watch::open_windows().map_err(|error| error.to_string());
            post(&sender, &ctx, Event::OpenWindows(windows));
        });
    }

    fn window_picker(&mut self, ui: &mut Ui, closing: bool) {
        if ui
            .add_enabled(
                !self.windows_pending,
                egui::Button::new("Выбрать из открытых окон"),
            )
            .clicked()
        {
            self.scan_open_windows(ui.ctx());
        }
        if self.windows_pending {
            ui.weak("Ищем открытые окна…");
            return;
        }
        let Some(windows) = &self.open_windows else {
            return;
        };
        match windows {
            Ok(windows) if windows.is_empty() => {
                ui.weak("Окна с доступным путём к файлу не найдены.");
            }
            Ok(windows) => {
                ui.weak(if closing {
                    "Выберите фоновое приложение, которое можно закрыть во время игры."
                } else {
                    "Выберите окно самой игры. Выбранный путь можно проверить перед добавлением."
                });
                let mut selected = None;
                ComboBox::from_id_salt(("choose_running_window", closing))
                    .selected_text("Открытые окна")
                    .width(ui.available_width())
                    .show_ui(ui, |ui| {
                        for window in windows {
                            let executable = window.executable.file_name().unwrap_or_default();
                            if ui
                                .selectable_label(
                                    false,
                                    format!("{} · {}", window.name, executable.to_string_lossy()),
                                )
                                .clicked()
                            {
                                selected = Some(window);
                            }
                        }
                    });
                if let Some(window) = selected {
                    let path = window.executable.display().to_string();
                    if closing {
                        self.closing_exe = path;
                    } else {
                        self.manual_name = window.name.clone();
                        self.manual_executable = path;
                        self.manual_error = None;
                    }
                    self.open_windows = None;
                }
            }
            Err(error) => {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("Не удалось прочитать список окон: {error}"),
                );
            }
        }
    }

    fn benchmark_target(&mut self, ui: &mut Ui) {
        ui.label("Игра для замера");
        let current = if self.manual_target {
            "Указать EXE для замера"
        } else {
            self.selected
                .and_then(|i| self.games.get(i))
                .map(|game| game.name.as_str())
                .unwrap_or("Из автообнаружения")
        };
        enum Choice {
            Auto,
            Manual,
            Game(usize),
        }
        let mut choice = None;
        ComboBox::from_id_salt("games")
            .width(ui.available_width())
            .selected_text(current)
            .truncate()
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(
                        self.selected.is_none() && !self.manual_target,
                        "Из автообнаружения",
                    )
                    .clicked()
                {
                    choice = Some(Choice::Auto);
                }
                if ui
                    .selectable_label(self.manual_target, "Указать EXE для замера")
                    .clicked()
                {
                    choice = Some(Choice::Manual);
                }
                for (i, game) in self.games.iter().enumerate() {
                    if ui
                        .selectable_label(
                            self.selected == Some(i),
                            format!("{} · {}", game.name, game.source),
                        )
                        .clicked()
                    {
                        choice = Some(Choice::Game(i));
                    }
                }
            });
        match choice {
            Some(Choice::Auto) => {
                self.selected = None;
                self.manual_target = false;
                self.executable.clear();
                self.error = None;
            }
            Some(Choice::Manual) => {
                if !self.manual_target {
                    self.selected = None;
                    self.manual_target = true;
                    self.executable.clear();
                }
                self.error = None;
            }
            Some(Choice::Game(i)) => self.select(i),
            None => {}
        }
    }

    fn benchmark_duration(&mut self, ui: &mut Ui) {
        ui.label("Длительность");
        ComboBox::from_id_salt("duration")
            .selected_text(format!("{} секунд", self.seconds))
            .show_ui(ui, |ui| {
                for seconds in [60, 90, 120] {
                    ui.selectable_value(&mut self.seconds, seconds, format!("{seconds} секунд"));
                }
            });
    }

    fn games(&mut self, ui: &mut Ui) {
        design::title(ui, "Игры", false);
        match &self.sessions {
            None => {
                ui.weak("Проверяем, какие игры запущены…");
            }
            Some((_, Err(error))) => {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("Обнаружение игр недоступно: {error}"),
                );
            }
            Some((_, Ok(sessions))) if sessions.is_empty() => {
                ui.weak("Запущенных игр не обнаружено");
            }
            Some((_, Ok(sessions))) => {
                for session in sessions {
                    ui.label(format!("Запущена: {}", session.name));
                }
            }
        }
        ui.add_space(16.0);
        self.discovery_settings(ui);
    }

    fn testing(&mut self, ui: &mut Ui) {
        design::title(ui, "Тестирование", false);
        if self.external_running && self.armed.is_none() && self.started.is_none() {
            ui.label("Проверка LeanFPS завершена или прервана. FrameCore приостановлен.");
            if ui
                .button("Я выключил LeanFPS · вернуть режим FrameCore")
                .clicked()
            {
                self.external_running = false;
                self.cancel_preparation();
            }
            return;
        }
        if self.armed.is_some() {
            ui.label("Режим готовится. Вернитесь в игру. Запись начнётся после обнаружения игрового окна и подтверждения режима.");
            if ui.button("Отменить подготовку").clicked() {
                self.cancel_preparation();
            }
        } else {
            ui.add_enabled_ui(self.started.is_none(), |ui| {
                self.benchmark_target(ui);
                if self.manual_target {
                    ui.text_edit_singleline(&mut self.executable);
                }
                self.benchmark_duration(ui);
            });
            if let Some(game) = self.automatic_recording_target() {
                ui.label(format!("Распознана игра · {}", game.name));
            }
            self.comparison_ui(ui);
        }
        ui.collapsing("Разовый замер и путь к PresentMon", |ui| {
            ui.add_enabled(
                self.armed.is_none() && self.started.is_none(),
                TextEdit::singleline(&mut self.presentmon),
            );
            design::sheet(ui, |ui| {
                design::section_title(ui, "Замер во время игры");
                ui.add_space(5.0);
                let recording = self.started.is_some() || self.armed.is_some();
                ui.add_enabled_ui(!recording, |ui| {
                    if let Some(session) = self.automatic_recording_target() {
                        ui.label(format!("{} · {} с", session.name, self.seconds));
                    } else if let Some(game) = self.selected.and_then(|i| self.games.get(i)) {
                        ui.label(format!("{} · {} с", game.name, self.seconds));
                    } else if self.manual_target {
                        ui.label(format!("Игра по указанному EXE · {} с", self.seconds));
                    } else {
                        ui.weak("Запусти игру или выбери её в параметрах замера.");
                    }
                    if ui
                        .add(design::primary("Записать FPS и нагрузку ПК"))
                        .clicked()
                    {
                        self.comparison_status = None;
                        self.start(ui.ctx(), None, true);
                    }
                    ui.weak("Время кадра, процессор, видеокарта, память и диск.");
                    ui.collapsing("Параметры замера", |ui| {
                        self.benchmark_target(ui);
                        if self.manual_target {
                            ui.label("Путь к файлу игры");
                            if ui
                                .add(
                                    TextEdit::singleline(&mut self.executable)
                                        .desired_width(f32::INFINITY)
                                        .hint_text(r"D:\Games\Game.exe"),
                                )
                                .changed()
                            {
                                self.error = None;
                            }
                        }
                        self.benchmark_duration(ui);
                        if ui.button("Записать только FPS").clicked() {
                            self.comparison_status = None;
                            self.start(ui.ctx(), None, false);
                        }
                    });
                });
            });
        });
        design::sheet(ui, |ui| {
            if let Some(started) = self.started {
                let seconds = started.elapsed().as_secs_f32();
                let stopping = self.cancel.load(Ordering::Relaxed);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(!stopping, egui::Button::new("Остановить замер"))
                        .clicked()
                    {
                        self.cancel.store(true, Ordering::Relaxed);
                    }
                    ui.add(
                        egui::ProgressBar::new((seconds / self.seconds as f32).min(1.0))
                            .fill(ui.visuals().hyperlink_color)
                            .text(if stopping {
                                "Останавливаем замер…"
                            } else if seconds < self.seconds as f32 {
                                "Идёт замер"
                            } else {
                                "Готовим результаты…"
                            }),
                    );
                });
                ui.ctx().request_repaint_after(Duration::from_millis(300));
            }
            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
        });
        ui.add_space(9.0);
        let result_status = if self.result.is_some() {
            "Готов"
        } else if self.started.is_some() {
            "Идёт замер"
        } else {
            "Нет записи"
        };
        design::row(
            ui,
            "Результат замера",
            result_status,
            self.result.is_some(),
            |ui| {
                if let Some(result) = &self.result {
                    show_result(ui, result);
                    ui.label(self.recorded_boost.label());
                    if let Some(baseline) = &self.baseline {
                        show_comparison(ui, baseline, result, self.recorded_boost);
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(
                                !result.cancelled,
                                egui::Button::new("Использовать этот замер для сравнения"),
                            )
                            .clicked()
                        {
                            self.baseline =
                                Some(Baseline::from_result(result, self.recorded_boost));
                        }
                        if self.baseline.is_some()
                            && ui.button("Убрать замер из сравнения").clicked()
                        {
                            self.baseline = None;
                        }
                    });
                } else {
                    ui.weak(
                        "Здесь появятся показатели FPS, график времени кадра и сравнение замеров.",
                    );
                }
            },
        );
    }

    fn cancel_preparation(&mut self) {
        self.armed = None;
        self.external_confirmed = false;
        if self.external_running {
            return;
        }
        let _ = self
            .booster
            .input
            .send(boost_session::Command::EndComparison);
    }

    fn comparison_ui(&mut self, ui: &mut Ui) {
        use comparison::{Profile, Series, Suite};
        if !self.comparison_loaded {
            self.comparison_loaded = true;
            match catalog::data_dir().and_then(|dir| comparison::Journal::load(&dir)) {
                Ok(journal) => self.comparison = journal,
                Err(error) => {
                    self.comparison_status = Some((
                        format!("Не удалось открыть журнал сравнений: {error}"),
                        true,
                    ));
                }
            }
        }
        ui.add_enabled_ui(self.started.is_none(), |ui| {
            ui.horizontal_wrapped(|ui| {
                let before = self.comparison_suite;
                ui.selectable_value(
                    &mut self.comparison_suite,
                    Suite::Effect,
                    "Проверить эффект FrameCore",
                );
                ui.selectable_value(
                    &mut self.comparison_suite,
                    Suite::Quick,
                    "Сравнить с LeanFPS",
                );
                ui.selectable_value(
                    &mut self.comparison_suite,
                    Suite::Memory,
                    "Проверить очистку RAM",
                );

                if before != self.comparison_suite {
                    self.comparison_name.clear();
                    self.external_confirmed = false;
                    self.comparison_status = None;
                }
            });
            ui.label("Карта и сцена · это название войдёт в отчёт");
            ui.add(
                TextEdit::singleline(&mut self.comparison_name)
                    .char_limit(120)
                    .desired_width(f32::INFINITY)
                    .hint_text("Например, Tarkov PvE · Таможня · один маршрут"),
            );
            if self.comparison.names().next().is_some() {
                ComboBox::from_id_salt("comparison_series")
                    .selected_text("Открыть сохранённую серию")
                    .show_ui(ui, |ui| {
                        for name in self.comparison.names() {
                            if self
                                .comparison
                                .get(name)
                                .is_some_and(|series| series.suite() != self.comparison_suite)
                            {
                                continue;
                            }
                            if ui
                                .selectable_label(self.comparison_name == name, name)
                                .clicked()
                            {
                                self.comparison_name = name.to_owned();
                                self.comparison_status = None;
                            }
                        }
                    });
            }
        });
        match self.comparison_suite {
            Suite::Effect => {
                ui.label("Дважды пройдите один маршрут. Сначала обычный игровой сеанс, затем с FrameCore.");
            }
            Suite::Quick => {
                ui.label("Запишите один маршрут дважды: с FrameCore и с LeanFPS.");
                ui.weak("Для первичной оценки достаточно двух прогонов. Следующий раунд меняет порядок. Сохраняйте настройки игры, карты и фона.");
            }
            Suite::Memory => {
                ui.label("Четыре прогона в одной сцене. Очистка выполняется на пятой секунде двух нужных прогонов. Нагрузка ПК запишется во всех четырёх.");
                ui.weak("Для очистки откройте FrameCore от имени администратора до начала серии. Перед каждым прогоном одинаково разогрейте игру.");
            }
            Suite::Full => {
                ui.label("Режимы Windows, FrameCore, Cortex и LeanFPS. Медианы появятся после трёх полных раундов.");
                ui.add_enabled(
                    self.started.is_none(),
                    egui::Checkbox::new(
                        &mut self.comparison_with_load,
                        "Записывать нагрузку ПК в серии",
                    ),
                );
            }
        }
        ui.weak("Сохраните одинаковыми графику, лимит FPS, фоновые вкладки и постоянные настройки Windows. В Tarkov PvE повторите разогретый маршрут от одного ориентира до другого. Для более стабильной сцены подойдёт реплей Dota 2.");
        if self.comparison_suite != Suite::Memory {
            ui.add_enabled(
                self.started.is_none(),
                egui::Checkbox::new(
                    &mut self.comparison_with_load,
                    "Записать нагрузку ПК и расход памяти",
                ),
            );
        } else {
            ui.weak("Очищенный кэш нельзя вернуть. Разогрейте сцену заново перед каждым прогоном.");
        }
        if !self.comparison_name.trim().is_empty() {
            let series = self
                .comparison
                .get(self.comparison_name.trim())
                .filter(|series| series.suite() == self.comparison_suite);
            let profile = series.map_or(self.comparison_suite.profiles()[0], Series::next);
            let completed = series.map_or(0, Series::completed);
            ui.label(format!(
                "Следующий прогон · {} · раунд {}",
                profile.label(),
                completed / self.comparison_suite.profiles().len() + 1
            ));
            let external = matches!(profile, Profile::QuickLeanFps | Profile::LeanFps);
            let paused = self.boost_status.as_ref().is_some_and(|s| {
                s.comparison_hold && !s.running && s.mode == boost_session::Mode::Off
            });
            if external && !paused {
                if ui
                    .button("Приостановить FrameCore перед включением LeanFPS")
                    .clicked()
                {
                    let _ = self
                        .booster
                        .input
                        .send(boost_session::Command::PrepareComparison(false, false));
                }
                ui.weak("Включайте LeanFPS после подтверждения паузы FrameCore.");
            }
            ui.add_enabled(
                self.started.is_none() && (!external || paused),
                egui::Checkbox::new(
                    &mut self.external_confirmed,
                    if external {
                        "Я включил LeanFPS. Другие внешние бустеры выключены"
                    } else {
                        "Внешние бустеры выключены"
                    },
                ),
            );
            if ui
                .add_enabled(
                    self.started.is_none() && self.external_confirmed && (!external || paused),
                    design::primary("Подготовить режим и начать замер"),
                )
                .clicked()
            {
                let target = self
                    .automatic_recording_target()
                    .map(|g| g.executable.clone())
                    .or_else(|| catalog::exe_path(&self.executable));
                if let Some(target) = target {
                    let Ok(target) = target.canonicalize() else {
                        self.error = Some("EXE игры больше недоступен.".into());
                        return;
                    };
                    self.external_running = external;
                    self.armed = Some((profile, Instant::now(), target));
                    self.external_confirmed = false;
                    self.comparison_status = None;
                    let _ = self
                        .booster
                        .input
                        .send(boost_session::Command::PrepareComparison(
                            profile.requires_framecore(),
                            !profile.memory_series() && profile.requires_framecore(),
                        ));
                    ui.ctx().request_repaint();
                } else {
                    self.comparison_status =
                        Some(("Запустите игру или выберите её EXE.".into(), true));
                }
            }
            if let Some(series) = self.comparison.get(self.comparison_name.trim()) {
                ui.weak(format!(
                    "Сохранено прогонов: {} · полных раундов: {}",
                    series.completed(),
                    series.rounds()
                ));
                if let Some(verdict) = series.paired() {
                    ui.label(verdict);
                }
                ui.weak(format!("В архив войдут report.txt, series.json, {} CSV{} и название сцены. Из диагностики исключаются пути и имена процессов.",series.completed(),if series.conditions.diagnostics {" и системные JSON"}else{""}));
                if ui
                    .add_enabled(
                        !self.exporting && self.started.is_none(),
                        egui::Button::new("Сохранить ZIP для анализа"),
                    )
                    .clicked()
                {
                    let scene = self.comparison_name.trim().to_owned();
                    let sender = self.sender.clone();
                    let ctx = ui.ctx().clone();
                    self.exporting = true;
                    thread::spawn(move || {
                        let outcome = catalog::data_dir()
                            .and_then(|dir| {
                                let journal = comparison::Journal::load(&dir)?;
                                let series = journal
                                    .get(&scene)
                                    .ok_or_else(|| std::io::Error::other("Серия отсутствует"))?;
                                crate::export::save(&dir, series, &scene)
                            })
                            .map_err(|e| e.to_string());
                        post(&sender, &ctx, Event::Export(outcome));
                    });
                }
                if series.suite() == self.comparison_suite
                    && series.rounds() >= series.minimum_rounds()
                {
                    egui::Grid::new("profile_rounds")
                        .striped(true)
                        .show(ui, |ui| {
                            for heading in [
                                "Режим",
                                "Средний FPS",
                                "1% Low",
                                "Кадры ≥ 50 мс / мин",
                                "Доступно RAM",
                            ] {
                                ui.label(heading);
                            }
                            ui.end_row();
                            for &profile in series.profiles() {
                                if let Some(summary) = series.summary(profile) {
                                    ui.label(profile.label());
                                    ui.label(format!("{:.1}", summary.average_fps));
                                    ui.label(format!("{:.1}", summary.low_fps));
                                    ui.label(format!("{:.1}", summary.slow_per_minute));
                                    ui.label(summary.available_memory_bytes.map_or_else(
                                        || "—".into(),
                                        |bytes| format!("{:.0} МиБ", bytes as f64 / 1_048_576.0),
                                    ));
                                    ui.end_row();
                                }
                            }
                        });
                    ui.weak("Медианы по полным раундам. Выше 1% Low и меньше длинных кадров обычно означают более плавную игру.");
                    if self.comparison_suite != Suite::Full && series.rounds() == 1 {
                        ui.weak("Пока по одному прогону на режим. Повторите раунды, чтобы проверить, сохраняется ли разница.");
                    }
                }
            }
        }
        if let Some((message, error)) = &self.comparison_status {
            if *error {
                ui.colored_label(ui.visuals().error_fg_color, message);
            } else {
                ui.label(message);
            }
        }
        if !self.external_running
            && self
                .boost_status
                .as_ref()
                .is_some_and(|status| status.comparison_hold)
            && ui
                .add_enabled(
                    self.started.is_none(),
                    egui::Button::new("Завершить сравнение и вернуть обычный режим"),
                )
                .clicked()
        {
            let _ = self
                .booster
                .input
                .send(boost_session::Command::EndComparison);
            self.external_confirmed = false;
        }
    }

    fn request_memory(&mut self, ctx: &Context, before: bool) {
        self.memory_pending = true;
        self.memory_error = None;
        let (sender, ctx) = (self.sender.clone(), ctx.clone());
        thread::spawn(move || {
            post(
                &sender,
                &ctx,
                Event::MemorySnapshot(before, memory_check::take_snapshot(before)),
            );
        });
    }

    fn trim_own_memory(&mut self, ctx: &Context) {
        self.memory_pending = true;
        self.memory_error = None;
        self.own_trim = None;
        self.clear_snapshot();
        let (sender, ctx) = (self.sender.clone(), ctx.clone());
        thread::spawn(move || {
            let result = memory_check::trim_own_working_set().map_err(|error| error.to_string());
            post(&sender, &ctx, Event::OwnMemoryTrim(result));
        });
    }

    fn memory_check(&mut self, ui: &mut Ui) {
        ui.weak("Измерьте доступную память до и после изменения. Например, закройте ненужную программу между замерами.");
        ui.add_enabled_ui(!self.memory_pending && self.started.is_none(), |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Снимок до").clicked() {
                    self.request_memory(ui.ctx(), true);
                }
                if ui
                    .add_enabled(
                        self.memory_before.is_some(),
                        egui::Button::new("Снимок после"),
                    )
                    .clicked()
                {
                    self.request_memory(ui.ctx(), false);
                }
            });
        });
        if self.memory_pending {
            ui.spinner();
        }
        if let Some(error) = &self.memory_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        if let Some(before) = &self.memory_before {
            let pressure = match before.low_memory {
                Some(true) => "Windows сообщила о нехватке доступной RAM.",
                Some(false) => "На момент снимка сигнал нехватки RAM от Windows был выключен.",
                None => "Сигнал давления на память недоступен.",
            };
            ui.weak(pressure);
            ui.label(format!(
                "Подтверждённая виртуальная память (commit) · {} из {} ГиБ",
                hardware::gib(before.memory.commit_bytes),
                hardware::gib(before.memory.commit_limit_bytes),
            ));
            ui.label(format!(
                "До изменения доступно {} ГиБ",
                hardware::gib(before.memory.available_bytes)
            ));
            if let Some(after) = &self.memory_after {
                let delta =
                    after.memory.available_bytes as i128 - before.memory.available_bytes as i128;
                let commit = after.memory.commit_bytes as i128 - before.memory.commit_bytes as i128;
                ui.label(format!(
                    "После изменения доступно {} ГиБ ({:+.0} МиБ)",
                    hardware::gib(after.memory.available_bytes),
                    delta as f64 / 1_048_576.0
                ));
                ui.collapsing(
                    "Дополнительные показатели памяти",
                    |ui| {
                        ui.label(format!(
                            "Изменение объёма выделенной виртуальной памяти (commit) · {:+.0} МиБ",
                            commit as f64 / 1_048_576.0
                        ));
                    },
                );
                ui.weak("Разница относится ко всему ПК. Windows и другие процессы могут менять расход памяти между снимками.");
            }
            ui.collapsing(
                "Процессы с наибольшим частным commit",
                |ui| {
                    for process in &before.largest_processes {
                        ui.label(format!(
                            "{} · PID {} · в RAM {} МиБ · частный commit {} МиБ",
                            process.name,
                            process.pid,
                            process.bytes / 1_048_576,
                            process.private_bytes / 1_048_576,
                        ));
                    }
                    ui.weak("Часть этой памяти может использоваться несколькими программами.");
                },
            );
        }
        ui.collapsing("Эксперимент с памятью FrameCore", |ui| {
            ui.weak("Windows вытеснит часть страниц только из памяти FrameCore. При повторном обращении страницы могут вернуться. Это проверка рабочего набора, её лучше проводить вне игры.");
            let no_detected_games = matches!(&self.sessions, Some((_, Ok(games))) if games.is_empty());
            if ui.add_enabled(
                no_detected_games && !self.memory_pending && self.started.is_none(),
                egui::Button::new("Сократить рабочий набор FrameCore"),
            ).clicked() {
                self.trim_own_memory(ui.ctx());
            }
            if let Some(result) = &self.own_trim {
                ui.label(format!(
                    "Рабочий набор FrameCore · {} → {} МиБ",
                    result.resident_before_bytes / 1_048_576, result.resident_after_bytes / 1_048_576,
                ));
                if let Some(delta) = result.available_delta_bytes {
                    ui.weak(format!("Изменение доступной RAM всего ПК · {:+.1} МиБ", delta as f64 / 1_048_576.0));
                }
            }
        });
    }

    fn booster(&mut self, ui: &mut Ui) {
        use boost_session::{Command, Mode};

        let mode = self.boost_status.as_ref().map(|status| status.mode);
        let active = mode.is_some_and(Mode::active);
        let automatic = self
            .boost_status
            .as_ref()
            .is_some_and(|status| status.automatic);
        let recommended = self
            .boost_status
            .as_ref()
            .is_some_and(|status| status.recommended);
        let comparison_hold = self
            .boost_status
            .as_ref()
            .is_some_and(|status| status.comparison_hold);
        let startup = background::startup();
        let recognized = matches!(&self.sessions, Some((_, Ok(games))) if !games.is_empty());
        let running = self
            .boost_status
            .as_ref()
            .is_some_and(|status| status.running);
        let restore = mode == Some(Mode::RestoreRequired);
        let attempts = self
            .boost_status
            .as_ref()
            .map_or(0, |status| status.recovery_attempts);
        let recovering = self.recovery_requested == Some(attempts);
        let accent = ui.visuals().hyperlink_color;
        let muted = ui.visuals().weak_text_color();
        let warning = ui.visuals().warn_fg_color;
        let (text, color, filled) = match mode {
            None => ("Проверяем состояние Booster…", muted, false),
            Some(Mode::Off | Mode::Waiting) if running => {
                ("Игра запущена · ждём подходящих задач", accent, false)
            }
            Some(Mode::Off) => ("Booster выключен", muted, false),
            Some(Mode::Waiting) => ("Ждёт запуска игры", accent, false),
            Some(Mode::ActiveAutomatic) => ("Booster включён автоматически", accent, true),
            Some(Mode::ActiveManual) => ("Booster включён вручную", accent, true),
            Some(Mode::RestoreRequired) => ("Требуется восстановление настроек", warning, true),
            Some(Mode::Unavailable) => ("Booster недоступен", muted, false),
        };
        let mut retry_clicked = false;
        design::hero(
            ui,
            |ui| {
                design::title(ui, "Игровое ускорение", true);
                ui.weak(if comparison_hold {
                    "Автоускорение временно приостановлено на время сравнения."
                } else if automatic {
                    "FrameCore сам включает ускорение при запуске распознанной игры."
                } else {
                    "Включи один раз. FrameCore будет работать в трее и ждать запуска игры."
                });
                ui.add_space(14.0);
                let enabled = mode.is_some_and(|mode| mode != Mode::Unavailable);
                let label = if recovering {
                    "Проверяем восстановление…"
                } else if restore {
                    "Повторить восстановление"
                } else if comparison_hold {
                    "Открыть тестирование"
                } else if automatic {
                    "Выключить автоускорение"
                } else if recommended {
                    "Включить автоускорение"
                } else {
                    "Включить игровой режим FrameCore"
                };
                if design::power(
                    ui,
                    label,
                    enabled
                        && !recovering
                        && self.started.is_none()
                        && !(running && !automatic && !recommended),
                    automatic,
                )
                .clicked()
                {
                    if restore {
                        retry_clicked = true;
                    } else if comparison_hold {
                        self.page = Page::Testing;
                    } else {
                        if !automatic
                            && self.tray.is_ok()
                            && matches!(
                                &startup,
                                Ok(background::Startup::Disabled | background::Startup::OtherCopy)
                            )
                        {
                            self.startup_error = background::change_startup(true)
                                .err()
                                .map(|error| error.to_string());
                            ui.ctx().request_repaint();
                        }
                        let command = if !automatic && !recommended {
                            Command::EnableRecommended
                        } else {
                            Command::SetAutomatic(!automatic)
                        };
                        let _ = self.booster.input.send(command);
                    }
                }
                if !automatic
                    && self.tray.is_ok()
                    && matches!(&startup, Ok(background::Startup::Disabled))
                {
                    ui.weak("FrameCore также будет запускаться в трее вместе с Windows.");
                }
                if !recommended && !comparison_hold && !restore {
                    ui.weak("Готовый профиль ограничивает OneDrive, Dropbox и Google Drive во время игры и разрешает очистку кэша при нехватке RAM. Браузер остаётся открыт.");
                    if automatic
                        && ui
                            .add_enabled(
                                !running && self.started.is_none(),
                                egui::Button::new("Применить готовый профиль"),
                            )
                            .clicked()
                    {
                        let _ = self.booster.input.send(Command::EnableRecommended);
                    }
                }
                if matches!(&startup, Ok(background::Startup::OtherCopy)) {
                    ui.weak("В автозапуске указана другая копия FrameCore.");
                    if automatic
                        && self.tray.is_ok()
                        && ui.button("Запускать эту копию с Windows").clicked()
                    {
                        self.startup_error = background::change_startup(true)
                            .err()
                            .map(|error| error.to_string());
                        ui.ctx().request_repaint();
                    }
                }
                if let Some(error) = &self.startup_error {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        format!("Автозапуск Windows: {error}"),
                    );
                }
                if matches!(&startup, Ok(background::Startup::ThisCopy)) {
                    ui.weak("Запуск с Windows включён.");
                }
                if !automatic || !recognized || running && mode == Some(Mode::ActiveManual) {
                    let manual = mode == Some(Mode::ActiveManual) || running && !automatic;
                    if ui
                        .add_enabled(
                            self.started.is_none() && (manual || enabled && !running && !restore),
                            egui::Button::new(if manual {
                                "Остановить ручной сеанс"
                            } else {
                                "Включить вручную"
                            }),
                        )
                        .clicked()
                    {
                        let _ = self.booster.input.send(if manual {
                            Command::Stop
                        } else {
                            Command::StartManual
                        });
                    }
                }
            },
            |ui| {
                design::section_title(ui, "Состояние сеанса");
                ui.add_space(5.0);
                design::status(ui, text, color, filled);
                if self.recovery_requested.is_some() {
                    if recovering {
                        ui.weak("Проверяем, какие изменения ещё действуют.");
                    } else if restore {
                        ui.colored_label(
                            warning,
                            "Часть изменений ещё ожидает восстановления. Причина указана ниже.",
                        );
                    } else if !running {
                        ui.label("Все временные изменения, ожидавшие восстановления, обработаны.");
                    }
                }
                if let Some((_, Ok(games))) = &self.sessions {
                    for game in games {
                        ui.label(&game.name);
                    }
                }
                ui.weak(if matches!(startup, Ok(background::Startup::ThisCopy)) {
                    "Автозапуск с Windows включён"
                } else {
                    "Автозапуск этой копии не подтверждён"
                });
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(5.0);
                if let Some(status) = &self.boost_status {
                    if let Ok(runtime) = &status.runtime {
                        for action in runtime.actions() {
                            ui.label(action);
                        }
                        if let Some(error) = &runtime.notice {
                            ui.colored_label(ui.visuals().warn_fg_color, error);
                        }
                    }
                    if status.power_active {
                        ui.label("Схема питания: высокая производительность");
                    }
                    if let Ok(background) = &status.background
                        && background.lowered != 0
                    {
                        ui.label(format!(
                            "Снижен приоритет у {} фоновых процессов",
                            background.lowered
                        ));
                        if background.efficient_processes != 0 {
                            ui.label(format!(
                                "Режим эффективности: {} фоновых процессов",
                                background.efficient_processes
                            ));
                        }
                        if background.low_memory_processes != 0 {
                            ui.label(format!(
                                "Снижен приоритет RAM у {} процессов синхронизации",
                                background.low_memory_processes
                            ));
                        }
                    }
                    if status.running
                        && let Some(Ok(trim)) = &status.memory_result
                    {
                        show_standby_result(ui, trim);
                    }
                    if let Some(wait) = status.memory_wait {
                        ui.weak(wait);
                    }
                    if status.running
                        && let Ok(apps) = &status.closing
                        && !apps.closed.is_empty()
                    {
                        ui.label(format!("Закрыты приложения: {}", apps.closed.join(", ")));
                    }
                    if status.search.as_ref().is_ok_and(|search| search.stopped) {
                        ui.label("Индексация Windows Search приостановлена");
                    }
                    if !active && !restore && automatic && !running {
                        ui.weak(if recognized {
                            "Игра найдена. Подходящих действий для этого сеанса пока нет."
                        } else {
                            "Ждём запуска распознанной игры."
                        });
                    }
                    if status.auto_trim && !(status.can_trim || status.helper_ready) {
                        if status.helper_pending {
                            ui.weak("Ожидаем ответ на запрос прав Windows.");
                        } else if ui.button("Разрешить автоочистку RAM").clicked()
                        {
                            let _ = self.booster.input.send(Command::MemoryHelper(true));
                        }
                        if let Some(notice) = &status.helper_notice {
                            ui.weak(notice);
                        }
                    }
                    if !running && let Some(report) = &status.last_session {
                        ui.collapsing(
                            "Что изменилось за последний сеанс",
                            |ui| {
                                ui.label(format!(
                                    "{} · {} мин {} с",
                                    report.game,
                                    report.seconds / 60,
                                    report.seconds % 60
                                ));
                                for action in &report.runtime_actions {
                                    ui.label(*action);
                                }
                                if report.power {
                                    ui.label(
                                        "Временно применялась схема высокой производительности.",
                                    );
                                }
                                if report.cpu_processes != 0 {
                                    ui.label(format!(
                                        "Сниженный приоритет CPU одновременно до {} процессов.",
                                        report.cpu_processes
                                    ));
                                }
                                if report.eco_processes != 0 {
                                    ui.label(format!(
                                        "EcoQoS одновременно до {} процессов.",
                                        report.eco_processes
                                    ));
                                }
                                if report.memory_processes != 0 {
                                    ui.label(format!(
                                        "Сниженный приоритет RAM одновременно до {} процессов.",
                                        report.memory_processes
                                    ));
                                }
                                if report.standby {
                                    ui.label(
                                        "Выполнялась очистка низкоприоритетного standby-кэша.",
                                    );
                                }
                                if !report.closed_apps.is_empty() {
                                    ui.label(format!(
                                        "Закрывались приложения: {}",
                                        report.closed_apps.join(", ")
                                    ));
                                }
                                if !report.adaptive_apps.is_empty() {
                                    let names: Vec<_> =
                                        report.adaptive_apps.iter().map(String::as_str).collect();
                                    ui.label(format!(
                                        "Замедлялись автоматически: {}",
                                        names.join(", ")
                                    ));
                                }
                                if report.search_stopped {
                                    ui.label("Индексация Windows Search приостанавливалась.");
                                }
                                if report.runtime_actions.is_empty()
                                    && report.cpu_processes == 0
                                    && !report.power
                                    && !report.standby
                                    && report.closed_apps.is_empty()
                                    && !report.search_stopped
                                {
                                    ui.weak("Дополнительных изменений за сеанс не было.");
                                }
                            },
                        );
                    }
                }
            },
        );
        if retry_clicked {
            self.retry_recovery();
        }
        let notice = self
            .boost_status
            .as_ref()
            .and_then(|status| status.notice.clone());
        if let Some((message, true)) = &notice {
            ui.add_space(10.0);
            Frame::new()
                .inner_margin(10)
                .corner_radius(8)
                .fill(ui.visuals().window_fill)
                .stroke(Stroke::new(1.0, warning))
                .show(ui, |ui| {
                    ui.add(Label::new(RichText::new(message).color(warning)).wrap())
                });
        }
        if let Some((message, false)) = &notice {
            ui.add_space(7.0);
            ui.add(Label::new(RichText::new(message).weak()).wrap());
        }
        ui.add_space(18.0);

        if let Some(background) = self
            .boost_status
            .as_ref()
            .and_then(|status| status.background.as_ref().ok())
        {
            let mut enabled = background.adaptive_enabled;
            if ui
                .add_enabled(
                    self.started.is_none() && !comparison_hold,
                    egui::Checkbox::new(&mut enabled, "Умный контроль фоновой нагрузки"),
                )
                .changed()
            {
                let _ = self
                    .booster
                    .input
                    .send(Command::SetAdaptiveBackground(enabled));
            }
            ui.weak("Во время игры измеряет, какие фоновые процессы долго нагружают процессор, и временно снижает их приоритет.");
            ui.weak("Замеры используются только для принятия решения и не сохраняются.");
            if !background.adaptive_paths.is_empty() {
                let names: Vec<_> = background
                    .adaptive_paths
                    .iter()
                    .filter_map(|path| path.file_name())
                    .map(|name| name.to_string_lossy())
                    .collect();
                ui.label(format!("Замедлены автоматически: {}", names.join(", ")));
            }
        }
        self.resource_actions(ui);
        design::row(
            ui,
            "Дополнительные настройки",
            "",
            false,
            |ui| {
                self.booster_options(ui, startup);
            },
        );
        ui.collapsing("История действий за 7 дней", |ui| {
            if let Ok(mut history) = self.history.lock() {
                history.show(ui);
            }
        });
        if ui
            .add_enabled(
                self.started.is_none() && self.armed.is_none(),
                egui::Button::new("Восстановить изменения FrameCore"),
            )
            .clicked()
        {
            self.restore_open = true;
        }
        if self.restore_open {
            ui.label("Сеанс: приоритеты, сон и экран, питание, фоновые задачи и указатель. Постоянные изменения: питание и парковка ядер, настройки игр Windows, GPU, HAGS и MPO. Для системных параметров Windows запросит права.");
            if ui.button("Вернуть настройки игрового сеанса").clicked()
            {
                self.retry_recovery();
                self.restore_open = false;
            }
            if ui
                .add_enabled(
                    !running && !restore && self.started.is_none(),
                    egui::Button::new("Подтверждаю возврат постоянных настроек"),
                )
                .clicked()
            {
                self.restore_result = Some(crate::windows_tuning::restore_saved());
                self.restore_open = false;
            }
            if ui.button("Отмена").clicked() {
                self.restore_open = false;
            }
        }
        if let Some(result) = &self.restore_result {
            ui.label(result);
        }
    }

    fn retry_recovery(&mut self) {
        let attempts = self
            .boost_status
            .as_ref()
            .map_or(0, |status| status.recovery_attempts);
        if self
            .booster
            .input
            .send(boost_session::Command::RetryRecovery)
            .is_ok()
        {
            self.recovery_requested = Some(attempts);
        } else {
            self.restore_result =
                Some("Служба бустера недоступна. Закройте FrameCore и запустите снова.".into());
        }
    }

    fn booster_options(
        &mut self,
        ui: &mut Ui,
        startup: Result<background::Startup, std::io::Error>,
    ) {
        use boost_session::Command;

        let startup_label = match &startup {
            Ok(background::Startup::Disabled) => "Выключен",
            Ok(background::Startup::ThisCopy) => "Включён",
            Ok(background::Startup::OtherCopy) => "Другая копия",
            Err(_) => "Недоступен",
        };
        design::row(ui, "Запуск с Windows", startup_label, false, |ui| {
            self.startup_settings(ui, startup)
        });
        design::row(
            ui,
            "Смена схемы питания",
            if self
                .boost_status
                .as_ref()
                .is_some_and(|status| status.power_active)
            {
                "Высокая производительность"
            } else {
                ""
            },
            false,
            |ui| {
                if let Some(status) = &self.boost_status {
                    let mut keep = status.keep_power_plan;
                    if ui
                        .add_enabled(
                            !status.running && self.started.is_none(),
                            egui::Checkbox::new(&mut keep, "Сохранять текущую схему питания"),
                        )
                        .changed()
                    {
                        let _ = self.booster.input.send(Command::KeepPowerPlan(keep));
                    }
                }
                ui.label("Схему можно сохранить и использовать только правила фонового приоритета. Если переключение разрешено, Booster может временно включить «Высокую производительность» и затем вернуть прежнюю схему. Активную Razer Cortex Power Plan FrameCore сохраняет.");
                ui.weak("Ручной режим можно выключить кнопкой. Он также завершится через час или после закрытия последней игры, если FrameCore видел запущенные игры при включении.");
            },
        );
        self.game_runtime_options(ui);
        self.background_apps(ui);
        design::row(
            ui,
            "Очистка RAM при нехватке памяти",
            "Только при нехватке RAM",
            false,
            |ui| {
                let Some(status) = &self.boost_status else {
                    return;
                };
                let mut enabled = status.auto_trim;
                if ui
                    .add_enabled(
                        self.started.is_none(),
                        egui::Checkbox::new(
                            &mut enabled,
                            "Очищать низкоприоритетный кэш при нехватке RAM",
                        ),
                    )
                    .changed()
                {
                    let _ = self.booster.input.send(Command::AutoTrim(enabled));
                }
                ui.weak("По сигналу Windows, пока игра на переднем плане. Не чаще одного раза за сеанс и только с правами администратора.");
                if !status.can_trim {
                    let mut request_at_startup = status.request_helper_at_startup;
                    if ui
                        .checkbox(
                            &mut request_at_startup,
                            "Запрашивать права для автоочистки при запуске FrameCore",
                        )
                        .changed()
                    {
                        let _ = self
                            .booster
                            .input
                            .send(Command::RequestHelperAtStartup(request_at_startup));
                    }
                    let connected = status.helper_ready || status.helper_pending;
                    if ui
                        .button(if connected {
                            "Отключить помощник RAM"
                        } else {
                            "Разрешить автоочистку в этом запуске FrameCore"
                        })
                        .clicked()
                    {
                        let _ = self.booster.input.send(Command::MemoryHelper(!connected));
                    }
                    if status.helper_ready {
                        ui.weak("Повышенный помощник подключён до выхода из FrameCore.");
                    } else if status.helper_pending {
                        ui.weak("Ожидаем ответ на запрос прав Windows.");
                    }
                    if let Some(notice) = &status.helper_notice {
                        ui.weak(notice);
                    }
                }
                match &status.memory_result {
                    Some(Ok(trim)) => show_standby_result(ui, trim),
                    Some(Err(error)) => {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                    None if enabled && (status.can_trim || status.helper_ready) => {
                        ui.weak("Очистка ещё не выполнялась в этом сеансе.");
                    }
                    None => {}
                }
            },
        );
    }

    fn game_runtime_options(&mut self, ui: &mut Ui) {
        use crate::game_runtime::{GameOverride, Policy, Priority};
        use crate::genres::{self, Genre};
        use crate::processor_sets::{self, Cores};
        let Some(status) = &self.boost_status else {
            return;
        };
        design::row(
            ui,
            "Настройки процесса игры",
            "",
            false,
            |ui| {
                let runtime = match &status.runtime {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        ui.colored_label(ui.visuals().warn_fg_color, error);
                        return;
                    }
                };
                ui.add_enabled_ui(self.started.is_none(), |ui| {
                let mut target = self.game_profile_target.clone();
                egui::ComboBox::from_id_salt("runtime-game-profile").selected_text(
                    target.as_ref().and_then(|path| self.games.iter().find(|game| game.confirmed_executable() == Some(path.as_path()))).map_or_else(|| target.as_ref().and_then(|path| path.file_stem()).and_then(|name| name.to_str()).unwrap_or("Все игры"), |game| &game.name),
                ).show_ui(ui, |ui| {
                    ui.selectable_value(&mut target, None, "Все игры");
                    for game in &self.games {
                        if let Some(path) = game.confirmed_executable()
                            && ui.selectable_label(target.as_deref() == Some(path), &game.name).clicked()
                        {
                            target = Some(path.canonicalize().unwrap_or_else(|_| path.to_path_buf()));
                        }
                    }
                });
                self.game_profile_target = target.clone();
                if let Some(path) = self.game_profile_target.as_ref() {
                    self.windows_tuning.show_game_gpu(ui, path, !status.running);
                }
                let mut game_rule = target.map(|path| {
                    runtime.overrides.iter().find(|rule| rule.executable == path).cloned().unwrap_or(GameOverride { executable: path, ..GameOverride::default() })
                });
                let saved_rule = game_rule.clone();
                if let Some(rule) = &mut game_rule {
                    let automatic = genres::detect(&rule.executable);
                    egui::ComboBox::from_id_salt("runtime-game-genre").selected_text(
                        rule.genre.map(Genre::label).unwrap_or(automatic.label())
                    ).show_ui(ui, |ui| {
                        ui.selectable_value(&mut rule.genre, None, format!("Авто: {}", automatic.label()));
                        for genre in Genre::ALL {
                            ui.selectable_value(&mut rule.genre, Some(genre), genre.label());
                        }
                    });
                }
                let initial_policy = game_rule.as_ref().and_then(|rule| rule.policy).unwrap_or(runtime.policy);
                let mut policy = initial_policy;
                ui.checkbox(&mut policy.keep_awake, "Не усыплять ПК и экран во время игры");
                ui.checkbox(&mut policy.unrestricted_speed, "Снимать ограничение скорости процесса игры");
                ui.add_enabled(
                    crate::power_options::laptop(),
                    egui::Checkbox::new(&mut policy.laptop_performance, "Максимальная производительность ноутбука от сети"),
                ).on_disabled_hover_text("Применяется на ноутбуках с батареей.");
                ui.label("Приоритет игрового процесса");
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut policy.priority, Priority::Unchanged, "Текущий");
                    ui.selectable_value(&mut policy.priority, Priority::AboveNormal, "Выше обычного");
                    ui.selectable_value(&mut policy.priority, Priority::High, "Высокий");
                });
                ui.weak("Применяется к распознанной игре на переднем плане. Высокий приоритет включается отдельно.");
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut policy.cores, Cores::All, "Ядра по выбору Windows");
                    for (cores, label) in [(Cores::VCache, "Ядра с 3D V-Cache"), (Cores::Performance, "Производительные ядра")] {
                        let supported = processor_sets::ids(cores).is_some();
                        if ui.add_enabled(supported, egui::Button::selectable(policy.cores == cores, label))
                            .on_disabled_hover_text("Оборудование не поддерживает эту настройку.")
                            .clicked()
                        {
                            policy.cores = cores;
                        }
                    }
                });
                ui.checkbox(&mut policy.competitive_priority, "Высокий приоритет для соревновательных жанров");
                ui.checkbox(&mut policy.shooter_pointer, "Отключать ускорение указателя для шутеров")
                    .on_hover_text("Игры с Raw Input могут игнорировать ускорение указателя Windows.");
                ui.checkbox(&mut policy.world_ram_only, "Автоочистка RAM только для открытого мира и RPG");
                ui.horizontal_wrapped(|ui| {
                    for (preset, name) in [(Policy::RECOMMENDED, "Рекомендуемый"), (Policy::COMPETITIVE, "Соревновательный"), (Policy::LAPTOP, "Ноутбук")] {
                        if ui.add_enabled(preset != Policy::LAPTOP || crate::power_options::laptop(), egui::Button::selectable(policy == preset, name)).clicked() {
                            policy = preset;
                        }
                    }
                    if ![Policy::RECOMMENDED, Policy::COMPETITIVE, Policy::LAPTOP].contains(&policy) {
                        ui.weak("Настроено вручную");
                    }
                });
                if let Some(rule) = game_rule.as_mut() {
                    if policy != initial_policy {
                        rule.policy = Some(policy);
                    }
                    if rule.policy.is_some() && ui.button("Вернуть общий профиль для этой игры").clicked() {
                        rule.policy = None;
                    }
                }
                if let Some(rule) = game_rule {
                    if Some(&rule) != saved_rule.as_ref() {
                        let _ = self.booster.input.send(boost_session::Command::SetGameOverride(rule));
                    }
                } else if policy != runtime.policy {
                    let _ = self.booster.input.send(boost_session::Command::SetGameRuntime(policy));
                }
            });
            },
        );
    }

    fn resource_actions(&mut self, ui: &mut Ui) {
        use boost_session::Command;
        design::row(
            ui,
            "Что закрывать на время игры",
            "",
            false,
            |ui| {
                let Some(status) = self.boost_status.clone() else {
                    return;
                };
                let editable = !status.running && self.started.is_none() && !self.inventory_pending;
                ui.label("Выбранные приложения Windows попробует открыть снова после игры.");
                ui.weak("Браузеры и игровые лаунчеры защищены. Перед добавлением других программ сохрани открытые документы.");
                match &status.closing {
                    Ok(apps) => {
                        ui.add_enabled_ui(editable, |ui| self.window_picker(ui, true));
                        ui.add_enabled(
                            editable,
                            TextEdit::singleline(&mut self.closing_exe)
                                .desired_width(f32::INFINITY)
                                .hint_text(r"C:\Apps\Tool.exe"),
                        );
                        if ui
                            .add_enabled(
                                editable && !self.closing_exe.trim().is_empty(),
                                egui::Button::new("Закрывать это приложение во время игры"),
                            )
                            .clicked()
                        {
                            let _ = self
                                .booster
                                .input
                                .send(Command::AddClosingApp(self.closing_exe.clone()));
                        }
                        for path in &apps.paths {
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .add_enabled(editable, egui::Button::new("Убрать"))
                                    .clicked()
                                {
                                    let _ = self
                                        .booster
                                        .input
                                        .send(Command::RemoveClosingApp(path.clone()));
                                }
                                ui.add(Label::new(path.display().to_string()).wrap());
                            });
                        }
                        for notice in &apps.notices {
                            ui.weak(notice);
                        }
                    }
                    Err(error) => {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                }
                ui.separator();
                match &status.search {
                    Ok(search) => {
                        let mut enabled = search.enabled;
                        if ui
                            .add_enabled(
                                editable,
                                egui::Checkbox::new(
                                    &mut enabled,
                                    "Приостанавливать индексацию Windows Search",
                                ),
                            )
                            .changed()
                        {
                            let _ = self
                                .booster
                                .input
                                .send(Command::PauseWindowsSearch(enabled));
                        }
                        ui.weak("Индекс временно перестанет обновляться. Если Windows откажет в доступе к службе, для этой функции понадобится запуск FrameCore от администратора.");
                        if let Some(notice) = &search.notice {
                            ui.weak(notice);
                        }
                    }
                    Err(error) => {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                }
            },
        );
    }

    fn background_apps(&mut self, ui: &mut Ui) {
        use crate::{
            boost_session::Command,
            priority_policy::{Browser, SyncApp},
        };
        let hint = self
            .boost_status
            .as_ref()
            .and_then(|status| status.background.as_ref().ok())
            .map_or_else(String::new, |status| {
                format!("Понижено: {}", status.lowered)
            });
        design::row(ui, "Фоновые задачи", &hint, false, |ui| {
            let Some(boost) = self.boost_status.as_ref() else {
                return;
            };
            let status = match &boost.background {
                Ok(status) => status,
                Err(error) => {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                    return;
                }
            };
            let mut sync_profile = status.sync_profile == Some(true);
            if ui
                .add_enabled(
                    !boost.running && self.started.is_none(),
                    egui::Checkbox::new(&mut sync_profile, "Готовый профиль фоновой синхронизации"),
                )
                .changed()
            {
                let _ = self
                    .booster
                    .input
                    .send(Command::SetSyncProfile(sync_profile));
            }
            ui.weak("OneDrive, Dropbox и Google Drive получат сниженный приоритет и режим эффективности в фоне игры. При переключении на них FrameCore вернёт настройки.");
            if status.sync_profile != Some(true) {
                ui.collapsing(
                    "Выбор отдельных программ синхронизации",
                    |ui| {
                        ui.horizontal_wrapped(|ui| {
                            for app in SyncApp::ALL {
                                let mut enabled = status.sync_apps.contains(&app);
                                if ui
                                    .add_enabled(
                                        self.started.is_none(),
                                        egui::Checkbox::new(&mut enabled, app.label()),
                                    )
                                    .changed()
                                {
                                    let _ =
                                        self.booster.input.send(Command::SetSyncApp(app, enabled));
                                }
                            }
                        });
                    },
                );
            }
            let mut efficiency = status.efficiency;
            if ui
                .add_enabled(
                    !boost.running && self.started.is_none(),
                    egui::Checkbox::new(
                        &mut efficiency,
                        "Режим эффективности для фоновых программ",
                    ),
                )
                .changed()
            {
                let _ = self.booster.input.send(Command::SetEfficiency(efficiency));
            }
            ui.weak("Помимо снижения приоритета Windows может выполнять разрешённые фоновые задачи экономнее. Браузеры используют только обычное снижение приоритета.");
            let mut memory_priority = status.memory_priority;
            if ui.add_enabled(
                !boost.running && self.started.is_none(),
                egui::Checkbox::new(&mut memory_priority, "Понижать приоритет памяти синхронизации"),
            ).on_hover_text("Снижает приоритет страниц только у разрешённых клиентов синхронизации. Рабочие наборы остаются на месте.").changed() {
                let _ = self.booster.input.send(Command::SetMemoryPriority(memory_priority));
            }
            ui.separator();
            let configured = !status.browsers.is_empty();
            let mut browsers = configured;
            if ui
                .add_enabled(
                    self.started.is_none(),
                    egui::Checkbox::new(&mut browsers, "Снижать приоритет браузеров в фоне"),
                )
                .changed()
            {
                let _ = self.booster.input.send(Command::SetBrowsers(browsers));
            }
            if configured && status.browsers.len() < Browser::ALL.len() {
                ui.weak("Сохранён прежний список браузеров. При повторном включении будут выбраны все поддерживаемые.");
            }
            ui.weak("Chrome, Яндекс Браузер, Edge, Firefox и Brave. При переключении в браузер приоритет восстанавливается.");
            ui.collapsing("Как уменьшить расход памяти браузером", |ui| {
                ui.label("Chrome и Brave: Настройки → Производительность → Экономия памяти. Edge: Настройки → Система и производительность → Спящие вкладки.");
                ui.label("Яндекс Браузер: в настройках найдите «спящие вкладки» или «энергосбережение». Firefox: в разделе «Основные → Производительность» находятся параметры ускорения. У Firefox управление выгрузкой вкладок зависит от версии.");
                ui.weak("Аппаратное ускорение переносит часть работы на GPU. Память экономит выгрузка неактивных вкладок. FrameCore оставляет настройки браузера под вашим управлением.");
            });
            if !status.lowered_paths.is_empty() {
                let active = self
                    .boost_status
                    .as_ref()
                    .is_some_and(|status| status.running);
                ui.label(if active {
                    "Сниженный приоритет"
                } else {
                    "Ожидают восстановления"
                });
                for path in &status.lowered_paths {
                    let name = path
                        .file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy();
                    ui.label(name).on_hover_text(path.display().to_string());
                }
            }
            ui.separator();
            ui.label("Добавить другую фоновую программу");
            ui.label("Путь к файлу фоновой программы (.exe)");
            ui.add_enabled(
                !self.inventory_pending && self.started.is_none(),
                TextEdit::singleline(&mut self.background_exe)
                    .desired_width(f32::INFINITY)
                    .hint_text(r"C:\Apps\Tool.exe"),
            );
            if ui
                .add_enabled(
                    !self.inventory_pending
                        && self.started.is_none()
                        && !self.background_exe.trim().is_empty(),
                    egui::Button::new("Разрешить снижение приоритета"),
                )
                .clicked()
            {
                let _ = self
                    .booster
                    .input
                    .send(Command::AddBackground(self.background_exe.clone()));
            }
            if status.paths.is_empty() {
                ui.weak("Свои программы пока не добавлены.");
            }
            for path in &status.paths {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(self.started.is_none(), egui::Button::new("Убрать правило"))
                        .clicked()
                    {
                        let _ = self
                            .booster
                            .input
                            .send(Command::RemoveBackground(path.clone()));
                    }
                    ui.add(Label::new(path.display().to_string()).wrap());
                });
            }
            if let Some(error) = &status.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
        });
    }

    fn discovery_settings(&mut self, ui: &mut Ui) {
        if ui
            .add_enabled(
                !self.inventory_pending && self.started.is_none(),
                egui::Button::new("Найти установленные игры"),
            )
            .clicked()
        {
            self.refresh_games(ui.ctx());
        }
        if self.inventory_pending {
            ui.weak("Ищем установленные игры…");
        } else if let Some(error) = &self.inventory_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        } else {
            ui.weak(format!("Игр в каталоге: {}", self.games.len()));
        }
        ui.collapsing("Папки для поиска игр", |ui| {
            ui.weak(r"Вставьте путь к общей папке, например D:\games, или к папке одной игры. FrameCore проверит её и до четырёх уровней вложенных папок.");
            ui.weak("Поиск по папкам распознаёт установки Battlestate и Unity по игровым файлам. Если игра не появилась в списке, добавьте её файл .exe вручную ниже.");
            ui.label("Папка для поиска");
            ui.add(TextEdit::singleline(&mut self.folder_path).desired_width(f32::INFINITY).hint_text(r"D:\Games"));
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        !self.inventory_pending && self.started.is_none(),
                        egui::Button::new("Добавить папку"),
                    )
                    .clicked()
                {
                    match catalog::add_folder(&self.folder_path) {
                        Ok(()) => {
                            self.folder_path.clear();
                            self.folder_error = None;
                            self.refresh_games(ui.ctx());
                        }
                        Err(err) => self.folder_error = Some(err.to_string()),
                    }
                }
            });
            let mut remove = None;
            for folder in &self.folders {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            !self.inventory_pending && self.started.is_none(),
                            egui::Button::new("Исключить папку"),
                        )
                        .on_hover_text("Убирает папку из поиска FrameCore. Файлы игр остаются на диске.")
                        .clicked()
                    {
                        remove = Some(folder.clone());
                    }
                    ui.add(Label::new(folder.display().to_string()).wrap());
                });
            }
            if let Some(folder) = remove {
                match catalog::remove_folder(&folder) {
                    Ok(()) => {
                        self.folder_error = None;
                        self.refresh_games(ui.ctx());
                    }
                    Err(err) => self.folder_error = Some(err.to_string()),
                }
            }
            if let Some(error) = &self.folder_error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
        });
        ui.collapsing(
            "Игры, добавленные вручную",
            |ui| {
                ui.weak("Добавьте файл .exe самой игры, чтобы FrameCore узнавал её при запуске. Чтобы найти файл, откройте «Подробности» в Диспетчере задач, нажмите правой кнопкой на процессе игры и выберите «Открыть расположение файла».");
                let can_edit = !self.inventory_pending && self.started.is_none();
                ui.add_enabled_ui(can_edit, |ui| {
                    self.window_picker(ui, false);
                    ui.label("Путь к файлу игры (.exe)");
                    ui.add(TextEdit::singleline(&mut self.manual_executable)
                        .desired_width(f32::INFINITY)
                        .hint_text(r"D:\Games\Game\Game.exe"));
                    ui.horizontal_wrapped(|ui| {
                        ui.add(TextEdit::singleline(&mut self.manual_name).hint_text("Название игры"));
                        if ui.button("Добавить игру").clicked() {
                            self.save_game(ui.ctx());
                        }
                    });
                });
                if self.manual_games.is_empty() && !self.inventory_pending {
                    ui.weak("Вручную пока не добавлено ни одной игры.");
                }
                let mut remove = None;
                for (index, game) in self.manual_games.iter().enumerate() {
                    ui.horizontal_wrapped(|ui| {
                        if ui.add_enabled(can_edit, egui::Button::new("Убрать запись")).clicked()
                        {
                            remove = Some(index);
                        }
                        ui.strong(&game.name);
                    });
                    if let Some(path) = &game.executable {
                        ui.add(Label::new(path.display().to_string()).wrap());
                    }
                }
                if let Some(index) = remove {
                    match catalog::remove_manual(&self.manual_games[index]) {
                        Ok(()) => {
                            self.manual_error = None;
                            self.refresh_games(ui.ctx());
                        }
                        Err(err) => self.manual_error = Some(format!("Не удалось убрать запись: {err}")),
                    }
                }
                if !self.manual_games.is_empty() {
                    ui.weak("Кнопка «Убрать запись» удаляет только настройку FrameCore. Если игру также нашёл лаунчер или поиск по папкам, она останется в общем списке.");
                }
                if let Some(error) = &self.manual_error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
            },
        );
    }

    fn window_settings(&mut self, ui: &mut Ui) {
        if let Err(error) = &self.tray {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Недоступен значок FrameCore рядом с часами: {error}"),
            );
            return;
        }
        let mut behavior = self.window_behavior;
        ui.checkbox(
            &mut behavior.minimize_to_tray,
            "Убирать окно в трей при сворачивании",
        );
        ui.checkbox(
            &mut behavior.close_to_tray,
            "Оставлять FrameCore в трее при закрытии окна",
        );
        if behavior != self.window_behavior {
            match behavior.save() {
                Ok(()) => {
                    self.window_behavior = behavior;
                    self.window_behavior_error = None;
                }
                Err(error) => self.window_behavior_error = Some(error.to_string()),
            }
        }
        if let Some(error) = &self.window_behavior_error {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Не удалось прочитать или сохранить настройки окна: {error}"),
            );
        }
        ui.weak("Без первой галочки свёрнутое окно остаётся на панели задач. Без второй галочки крестик завершает работу FrameCore.");
        ui.weak("Чтобы выйти из FrameCore, выберите «Выйти» в меню значка рядом с часами.");
    }

    fn startup_settings(
        &mut self,
        ui: &mut Ui,
        current: Result<background::Startup, std::io::Error>,
    ) {
        if self.tray.is_err() {
            ui.weak("Значок рядом с часами недоступен.");
        } else {
            match current {
                Ok(status) => {
                    let enabled = status == background::Startup::ThisCopy;
                    let mut requested = enabled;
                    if ui
                        .checkbox(
                            &mut requested,
                            "Запускать FrameCore в трее при входе в Windows",
                        )
                        .changed()
                    {
                        self.startup_error = background::change_startup(requested)
                            .err()
                            .map(|error| error.to_string());
                        ui.ctx().request_repaint();
                    }
                    if status == background::Startup::OtherCopy {
                        ui.weak("Автозапуск настроен на другую копию FrameCore.");
                        if ui.button("Отключить старую запись автозапуска").clicked()
                        {
                            self.startup_error = background::change_startup(false)
                                .err()
                                .map(|error| error.to_string());
                            ui.ctx().request_repaint();
                        }
                    }
                }
                Err(error) => {
                    ui.colored_label(ui.visuals().error_fg_color, error.to_string());
                }
            }
        }
        if let Some(error) = &self.startup_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }

    fn can_install_update(&self) -> bool {
        self.started.is_none()
            && !self.memory_pending
            && !self.exporting
            && self.armed.is_none()
            && !self.external_running
            && matches!(&self.sessions, Some((_, Ok(games))) if games.is_empty())
            && self.boost_status.as_ref().is_some_and(|status| {
                !status.running && status.mode != boost_session::Mode::RestoreRequired
            })
    }

    fn install_ready_update(&mut self, ctx: &Context) {
        let current = std::mem::replace(&mut self.update_status, update::Status::Checking);
        match current {
            update::Status::Ready(package) => match package.install() {
                Ok(()) => {
                    self.exit_requested = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
                Err(error) => self.update_status = update::Status::Error(error),
            },
            other => self.update_status = other,
        }
    }

    fn updates(&mut self, ui: &mut Ui) {
        let can_install = self.can_install_update();
        if let Some(error) = &self.previous_update_failure {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Предыдущая установка прервалась: {error}"),
            );
        }
        match &self.update_status {
            update::Status::Checking => {
                ui.weak("Проверяем обновления…");
            }
            update::Status::Current => {
                ui.weak("Установлена актуальная версия.");
            }
            update::Status::Available(release) => {
                ui.label(format!("Доступна версия {}", release.version));
                if ui
                    .add_enabled(can_install, design::primary("Обновить и перезапустить"))
                    .clicked()
                {
                    let release = release.clone();
                    let (sender, ctx) = (self.sender.clone(), ui.ctx().clone());
                    self.update_status = update::Status::Downloading;
                    thread::spawn(move || {
                        let status = match update::prepare(release) {
                            Ok(package) => update::Status::Ready(package),
                            Err(error) => update::Status::Error(error),
                        };
                        post(&sender, &ctx, Event::Update(status));
                    });
                }
            }
            update::Status::Downloading => {
                ui.weak("Загружаем и проверяем пакет обновления…");
            }
            update::Status::Ready(package) => {
                ui.label(format!("Версия {} готова к установке", package.version()));
                if ui
                    .add_enabled(can_install, design::primary("Установить и перезапустить"))
                    .clicked()
                {
                    self.install_ready_update(ui.ctx());
                }
            }
            update::Status::Error(error) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
        }
        if !can_install
            && matches!(
                self.update_status,
                update::Status::Available(_) | update::Status::Ready(_)
            )
        {
            ui.weak("Для установки завершите игровой сеанс, Booster и запись замера.");
        }
    }

    fn system(&mut self, ui: &mut Ui) {
        design::title(ui, "Система", false);
        if let Some(Ok(hw)) = &self.hardware {
            ui.label(RichText::new(&hw.os).weak());
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !self.sample_pending && self.started.is_none() && !self.memory_pending,
                    egui::Button::new("Снять показатели ПК"),
                )
                .clicked()
            {
                self.request_sample(ui.ctx());
            }
            if self.sample_pending {
                ui.spinner();
            }
            ui.weak("Разовый снимок. Для записи во время игры откройте «Тестирование».");
        });
        ui.add_space(16.0);
        if let (Some(Ok(hw)), Some(usage)) = (&self.hardware, &self.usage) {
            let used = usage.ram_total.saturating_sub(usage.ram_available);
            let gpu = usage.gpus.first();
            let gpu_load = gpu.and_then(|gpu| gpu.usage);
            let cpu = format!("{:.0}%", usage.cpu);
            let ram = if usage.ram_total > 0 {
                format!(
                    "{} / {} ГиБ",
                    hardware::gib(used),
                    hardware::gib(usage.ram_total)
                )
            } else {
                "Недоступно".into()
            };
            let gpu_percent =
                gpu_load.map_or_else(|| "Недоступно".into(), |load| format!("{load:.0}%"));
            let ram_fraction = (usage.ram_total > 0).then(|| used as f32 / usage.ram_total as f32);
            let metrics = [
                (
                    "Процессор",
                    cpu.as_str(),
                    hw.cpu.as_str(),
                    Some(usage.cpu / 100.0),
                ),
                ("Память", ram.as_str(), "В использовании", ram_fraction),
                (
                    "Видеокарта",
                    gpu_percent.as_str(),
                    gpu.map_or("Нет данных", |gpu| gpu.name.as_str()),
                    gpu_load.map(|load| load / 100.0),
                ),
            ];
            if ui.available_width() >= 700.0 {
                ui.columns(3, |columns| {
                    for (column, (label, value, detail, fraction)) in
                        columns.iter_mut().zip(metrics)
                    {
                        design::sheet(column, |ui| {
                            design::meter(ui, label, value, detail, fraction)
                        });
                    }
                });
            } else {
                for (label, value, detail, fraction) in metrics {
                    design::sheet(ui, |ui| design::meter(ui, label, value, detail, fraction));
                    ui.add_space(4.0);
                }
            }
            ui.add_space(10.0);
            design::row(
                ui,
                "Готовность к требовательным играм",
                "",
                false,
                |ui| {
                    ui.label(format!(
                        "Оперативная память · {} ГиБ",
                        hardware::gib(usage.ram_total)
                    ));
                    if let Some(gpu) = gpu {
                        let memory = gpu.vram_total.map_or_else(
                            || "нет данных".into(),
                            |value| format!("{} ГиБ", hardware::gib(value)),
                        );
                        ui.label(format!("Видеопамять · {} · {memory}", gpu.name));
                    }
                    for (mount, kind) in &hw.storage_types {
                        ui.label(format!(
                            "{} · {}",
                            mount.display(),
                            if matches!(kind, sysinfo::DiskKind::Unknown(_)) {
                                "тип не подтверждён".into()
                            } else {
                                kind.to_string()
                            }
                        ));
                    }
                    let setting = |value| match value {
                        Some(true) => "включено в настройках",
                        Some(false) => "отключено в настройках",
                        None => "состояние не подтверждено",
                    };
                    ui.label(format!(
                        "Аппаратное планирование GPU · {}",
                        setting(hw.hags_configured)
                    ));
                    ui.label(format!(
                        "Игровой режим Windows · {}",
                        setting(hw.windows_game_mode)
                    ));
                    ui.label(format!(
                        "Целостность памяти Windows · {}",
                        setting(hw.memory_integrity)
                    ));
                    ui.weak("Снимок отражает оборудование и сохранённые настройки Windows. Плавность в конкретной игре измеряется отдельно.");
                },
            );

            design::row(
                ui,
                "Оборудование",
                "CPU, RAM и GPU",
                false,
                |ui| {
                    let cores = hw
                        .physical_cores
                        .map_or_else(|| "—".into(), |n| n.to_string());
                    ui.label(format!(
                        "{} · {} ядер, {} потоков",
                        hw.cpu,
                        cores,
                        usage.threads.len()
                    ));
                    ui.collapsing(
                        "Загрузка и частота потоков процессора",
                        |ui| {
                            for (i, (load, mhz)) in usage.threads.iter().enumerate() {
                                let freq = if *mhz == 0 {
                                    "—".into()
                                } else {
                                    format!("{mhz} МГц")
                                };
                                ui.label(format!("CPU {}    {load:.0}%    {freq}", i + 1));
                            }
                        },
                    );
                    ui.strong("Модули памяти");
                    if hw.modules.is_empty() {
                        ui.weak("Данные о модулях памяти недоступны.");
                    }
                    for module in &hw.modules {
                        let manufacturer = module
                            .manufacturer
                            .as_deref()
                            .unwrap_or("Производитель неизвестен");
                        let size = module.capacity.map_or_else(|| "—".into(), hardware::gib);
                        let speed = module
                            .configured_clock_speed
                            .filter(|&n| n > 0)
                            .map_or_else(|| "частота неизвестна".into(), |n| format!("{n} МТ/с"));
                        ui.label(format!("{manufacturer} · {size} ГиБ · {speed}"));
                    }
                    ui.strong("Видеокарты");
                    if usage.gpus.is_empty() {
                        ui.weak("Показатели видеокарт недоступны.");
                    }
                    for gpu in &usage.gpus {
                        let load = gpu.usage.map_or_else(
                            || "загрузка недоступна".into(),
                            |n| format!("{n:.0}% суммарно по блокам видеокарты"),
                        );
                        let memory =
                            |bytes: Option<u64>| bytes.map_or_else(|| "—".into(), hardware::gib);
                        ui.label(format!("{} · {}", gpu.name, load));
                        ui.label(format!(
                            "Видеопамять FrameCore — {} ГиБ · ёмкость адаптера — {} ГиБ",
                            memory(gpu.framecore_vram_used),
                            memory(gpu.vram_total)
                        ));
                    }
                    for driver in &hw.drivers {
                        ui.weak(format!(
                            "{} · драйвер {}",
                            driver.name.as_deref().unwrap_or("GPU"),
                            driver.driver_version.as_deref().unwrap_or("—")
                        ));
                    }
                    if !hw.wmi_available {
                        ui.weak("Windows не предоставила часть сведений об оборудовании.");
                    }
                },
            );
            design::row(ui, "Дисплей и диски", "", false, |ui| {
                rows(ui, "Дисплеи", &hw.displays);
                rows(ui, "Диски", &hw.disks);
            });
        } else if let Some(Err(error)) = &self.hardware {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Данные Windows недоступны: {error}"),
            );
        }
        design::row(
            ui,
            "Сравнить доступную память",
            "Снимки до и после",
            false,
            |ui| self.memory_check(ui),
        );
        design::row(
            ui,
            "Настройки",
            "Тема и поведение окна",
            false,
            |ui| {
                ui.strong("Тема");
                let dark = ui.visuals().dark_mode;
                let mut selected_dark = dark;
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut selected_dark, true, "Тёмная");
                    ui.selectable_value(&mut selected_dark, false, "Светлая");
                });
                if selected_dark != dark {
                    ui.ctx().set_visuals(design::visuals(selected_dark));
                }
                ui.add_space(7.0);
                ui.strong("Поведение окна");
                self.window_settings(ui);
            },
        );
        design::row(
            ui,
            "Обновления",
            env!("CARGO_PKG_VERSION"),
            matches!(
                self.update_status,
                update::Status::Available(_) | update::Status::Ready(_)
            ),
            |ui| self.updates(ui),
        );
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        let mut opening = false;
        let mut update_prepared = false;
        while let Some(event) = self
            .startup_events
            .pop_front()
            .or_else(|| self.events.try_recv().ok())
        {
            match event {
                Event::Tray(action) => {
                    if matches!(action, tray::Action::Exit) && self.started.is_none() {
                        self.exit_requested = true;
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                    } else {
                        self.exit_message = matches!(action, tray::Action::Exit);
                        opening = true;
                        self.window_hidden = false;
                        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                        ctx.send_viewport_cmd(ViewportCommand::Focus);
                    }
                }
                Event::Inventory(catalog::Inventory {
                    games,
                    manual,
                    folders,
                    error,
                }) => {
                    let previous = self.selected.and_then(|i| self.games.get(i));
                    self.selected = previous
                        .and_then(|previous| games.iter().position(|game| game == previous));
                    if previous.is_some() && self.selected.is_none() {
                        self.executable.clear();
                    }
                    self.games = games;
                    self.manual_games = manual;
                    self.folders = folders;
                    self.inventory_pending = false;
                    self.inventory_error = error;
                }
                Event::Sessions(state) => self.sessions = Some(state),
                Event::BoostStatus(status) => {
                    let mode = RecordedBoost::from_status(Some(&status));
                    let power_changed = self
                        .boost_status
                        .as_ref()
                        .is_some_and(|previous| previous.power_active != status.power_active);
                    if self.started.is_some() && (self.recorded_boost != mode || power_changed) {
                        self.recorded_boost = RecordedBoost::Mixed;
                    }
                    let sample = action_sample(&status);
                    if let Some(run) = &mut self.series_run
                        && let Some(previous) = run.events.last()
                        && previous
                            != &(comparison::ActionSample {
                                qpc: previous.qpc,
                                ..sample.clone()
                            })
                    {
                        run.events.push(sample.clone());
                    }

                    self.boost_status = Some(*status);
                }
                Event::MemorySnapshot(before, result) => {
                    self.memory_pending = false;
                    match result {
                        Ok(snapshot) if before => {
                            self.memory_before = Some(snapshot);
                            self.memory_after = None;
                        }
                        Ok(snapshot) => self.memory_after = Some(snapshot),
                        Err(error) => self.memory_error = Some(error),
                    }
                }
                Event::OpenWindows(windows) => {
                    self.windows_pending = false;
                    self.open_windows = Some(windows);
                }
                Event::OwnMemoryTrim(result) => {
                    self.memory_pending = false;
                    match result {
                        Ok(trim) => self.own_trim = Some(trim),
                        Err(error) => {
                            self.memory_error = Some(format!(
                                "Не удалось сократить рабочий набор FrameCore: {error}"
                            ))
                        }
                    }
                }
                Event::SystemSnapshot(generation, snapshot) => {
                    if self.sample_pending && self.sampler_generation == generation {
                        self.sample_pending = false;
                        match snapshot {
                            Ok((hardware, usage)) => {
                                self.hardware = Some(Ok(hardware));
                                self.usage = Some(usage);
                            }
                            Err(error) => {
                                self.hardware = Some(Err(error));
                                self.usage = None;
                            }
                        }
                    }
                }
                Event::Update(status) => {
                    update_prepared = matches!(status, update::Status::Ready(_));
                    self.update_status = status;
                }
                Event::Export(result) => {
                    self.exporting = false;
                    self.comparison_status = Some(match result {
                        Ok(path) => (format!("Архив сохранён: {}", path.display()), false),
                        Err(e) => (e, true),
                    });
                }
                Event::Benchmark(result) => {
                    if self.series_run.is_some() {
                        self.cancel_preparation();
                    }

                    self.started = None;
                    let excluded = self
                        .series_run
                        .as_ref()
                        .map(|r| (r.name.clone(), r.profile, r.conditions.clone()));
                    let run = self.series_run.take();
                    match result {
                        Ok(result) => {
                            if let Some(run) = run {
                                self.comparison_status =
                                    Some(match self.finish_series(run, &result) {
                                        Ok(()) => ("Прогон добавлен в серию.".into(), false),
                                        Err(error) => (error, true),
                                    });
                            }
                            self.result = Some(result);
                        }
                        Err(error) => {
                            if run.is_some() {
                                self.comparison_status = Some((error.clone(), true));
                            }
                            self.error = Some(error);
                        }
                    }
                    if let Some((name, profile, conditions)) = excluded
                        && let Some((reason, true)) = &self.comparison_status
                    {
                        let category = if reason.contains("останов") {
                            "Прогон остановлен"
                        } else if reason.contains("цепоч") || reason.contains("меток") {
                            "Ошибка временных меток или цепочки кадров"
                        } else if reason.contains("Booster") {
                            "Изменилось состояние бустера"
                        } else if reason.contains("неполный") {
                            "Неполная длительность или отсутствует диагностика"
                        } else {
                            "Не удалось подтвердить захват или действие"
                        };
                        match catalog::data_dir().and_then(|d| {
                            comparison::Journal::exclude(&d, name, conditions, profile, category)
                        }) {
                            Ok(j) => self.comparison = j,
                            Err(e) => {
                                self.error = Some(format!("Не удалось сохранить исключение: {e}"))
                            }
                        }
                    }
                }
            }
        }
        if let Some((profile, since, target)) = self.armed.clone() {
            let foreground = crate::background_actions::foreground_pid();
            let ready = self.boost_status.as_ref().is_some_and(|s| {
                s.comparison_hold
                    && if profile.requires_framecore() {
                        s.mode.active()
                    } else {
                        !s.running
                            && matches!(
                                s.mode,
                                boost_session::Mode::Off | boost_session::Mode::Waiting
                            )
                    }
            });
            let in_game = matches!(&self.sessions,Some((_,Ok(games))) if games.iter().any(|g|g.executable==target && g.pid==foreground))
                || crate::watch::executable_matches(foreground, &target);
            if ready && in_game {
                self.armed = None;
                self.start(ctx, Some(profile), self.comparison_with_load);
                if self.started.is_none() {
                    self.cancel_preparation();
                }
            } else if since.elapsed() > Duration::from_secs(60) {
                self.cancel_preparation();
                self.comparison_status=Some(("За минуту не подтверждены игровое окно и запрошенный режим. Предыдущий режим восстановлен.".into(),true));
            } else {
                ctx.request_repaint_after(Duration::from_millis(300));
            }
        }
        if update_prepared && !self.exit_requested && self.can_install_update() {
            self.install_ready_update(ctx);
        }
        let (minimized, closing) = ctx.input(|i| {
            (
                i.viewport().minimized.unwrap_or(false),
                i.viewport().close_requested(),
            )
        });
        let send_to_tray = if closing {
            self.window_behavior.close_to_tray
        } else {
            minimized && self.window_behavior.minimize_to_tray
        };
        if self.tray.is_ok() && !self.exit_requested && send_to_tray {
            if closing {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            }
            if !opening && !self.window_hidden {
                self.window_hidden = true;
                ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            }
        } else if closing && self.started.is_some() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.exit_message = true;
        }
        if minimized || self.window_hidden || self.page != Page::System || self.started.is_some() {
            self.clear_snapshot();
        }
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.backdrop.paint(ui);
        design::navigation(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let tab_width = (ui.available_width() - 24.0) / 5.0;
            for (page, title) in [
                (Page::Booster, "Ускорение"),
                (Page::Games, "Игры"),
                (Page::Testing, "Тестирование"),
                (Page::System, "Система"),
                (Page::Maintenance, "Обслуживание"),
            ] {
                if design::tab(ui, title, page == self.page, tab_width).clicked() {
                    self.page = page;
                    if page != Page::System {
                        self.clear_snapshot();
                    }
                }
            }
        });

        ScrollArea::vertical()
            .id_salt(self.page)
            .auto_shrink([false, false])
            .content_margin(egui::Margin::symmetric(24, 25))
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width().min(940.0), 0.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(12.0, 8.0);
                            if let Err(error) = &self.tray {
                                ui.weak(format!(
                                    "Недоступен значок FrameCore рядом с часами: {error}"
                                ));
                            }
                            if self.exit_message && self.started.is_some() {
                                ui.label(
                                    "Чтобы выйти, остановите запись или дождитесь её завершения.",
                                );
                            }
                            if self.page != Page::System
                                && matches!(
                                    self.update_status,
                                    update::Status::Available(_) | update::Status::Ready(_)
                                )
                                && ui.link("Доступно обновление FrameCore").clicked()
                            {
                                self.page = Page::System;
                            }
                            match self.page {
                                Page::Testing=>self.testing(ui),
                                Page::Games => self.games(ui),
                                Page::Booster => self.booster(ui),
                                Page::System => self.system(ui),
                                Page::Maintenance => {
                                    let idle = self.started.is_none()
                                        && matches!(&self.sessions, Some((_, Ok(games))) if games.is_empty())
                                        && self.boost_status.as_ref().is_some_and(|status| !status.running);
                                    let can_trim = self.boost_status.as_ref().is_some_and(|status| status.can_trim);
                                    self.maintenance.show(ui, idle, can_trim);
                                    ui.collapsing("Сравнить доступную память", |ui| self.memory_check(ui));
                                    ui.collapsing("Игровые настройки Windows", |ui| self.windows_tuning.show(ui, idle));
                                }
                            }
                        },
                    );
                });
            });
    }
}

fn post(sender: &Sender<Event>, ctx: &Context, event: Event) {
    if sender.send(event).is_ok() {
        ctx.request_repaint();
    }
}

fn rows(ui: &mut Ui, title: &str, rows: &[String]) {
    ui.add_space(10.0);
    ui.label(RichText::new(title).strong());
    if rows.is_empty() {
        ui.weak("Нет данных.");
    }
    for row in rows {
        ui.label(row);
    }
}

fn show_comparison(
    ui: &mut Ui,
    before: &Baseline,
    result: &capture::Benchmark,
    mode: RecordedBoost,
) {
    ui.heading("Сравнение замеров");
    ui.label(format!(
        "Первый замер · {} · {}",
        before.name,
        before.mode.label()
    ));
    if before.csv == result.csv {
        ui.weak("Повторите замер в той же сцене с другим состоянием Booster. Выберите ту же длительность и такое же состояние галочки записи показателей ПК.");
        return;
    }
    if before.executable != result.executable {
        ui.weak("Для сравнения проведите второй замер в той же игре.");
        return;
    }
    let after = Baseline::from_result(result, mode);
    let value = |number: Option<f64>| number.map_or_else(|| "—".into(), |n| format!("{n:.1}"));
    egui::Grid::new("benchmark_comparison")
        .striped(true)
        .show(ui, |ui| {
            ui.label("Показатель");
            ui.label("Первый");
            ui.label("Новый");
            ui.label("Разница");
            ui.end_row();
            for (label, before, after) in [
                (
                    "Средний FPS",
                    Some(before.average_fps),
                    Some(after.average_fps),
                ),
                ("FPS в худшем 1% кадров", before.low_fps, after.low_fps),
                (
                    "Кадры ≥ 50 мс / мин",
                    Some(before.slow_per_minute),
                    Some(after.slow_per_minute),
                ),
            ] {
                ui.label(label);
                ui.label(value(before));
                ui.label(value(after));
                let difference = before
                    .zip(after)
                    .map_or_else(|| "—".into(), |(a, b)| format!("{:+.1}", b - a));
                ui.label(difference);
                ui.end_row();
            }
        });
    let changes_varied = before.diagnostics != after.diagnostics
        || result.cancelled
        || (before.seconds - after.seconds).abs() > 5.0;
    if changes_varied {
        ui.weak("Длительность или настройки записи показателей ПК отличаются. Повторите замеры в одинаковых условиях.");
    } else if !matches!(
        (before.mode, after.mode),
        (RecordedBoost::On, RecordedBoost::Off) | (RecordedBoost::Off, RecordedBoost::On)
    ) {
        ui.weak("Для проверки Booster нужен один замер с ним и один без него.");
    } else {
        ui.weak("Сравните несколько повторов в одной сцене с теми же настройками.");
    }
}

fn show_standby_result(ui: &mut Ui, trim: &memory_check::StandbyTrim) {
    ui.label("Резервный кэш RAM очищен.");
    if let (Some(before), Some(after)) = (trim.available_before_bytes, trim.available_after_bytes) {
        ui.weak(format!(
            "Доступно RAM до и после: {} → {} МиБ.",
            before / 1_048_576,
            after / 1_048_576
        ));
    }
}

fn show_result(ui: &mut Ui, result: &capture::Benchmark) {
    let data = &result.capture;
    match &result.standby_trim {
        Some(Ok(trim)) => show_standby_result(ui, trim),
        Some(Err(error)) => {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        None => {}
    }
    if result.cancelled {
        ui.weak("Замер остановлен досрочно. Результаты рассчитаны по записанному отрезку.");
    }
    if let Some(diagnostics) = &result.diagnostics {
        match diagnostics {
            Ok(path) => {
                ui.label("Файл с показателями ПК (JSON)");
                ui.add(
                    Label::new(path.display().to_string())
                        .wrap()
                        .selectable(true),
                );
            }
            Err(error) => {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("Не удалось записать показатели ПК: {error}"),
                );
            }
        }
    }
    let metric = |fps: Option<f64>| fps.map_or_else(|| "—".into(), |n| format!("{n:.1}"));
    ui.add_space(8.0);
    ui.label(RichText::new(&result.name).strong());
    let summary = [
        ("Средний FPS", format!("{:.1}", data.average_fps)),
        ("1% low", metric(data.low_1_fps)),
        ("Кадры от 50 мс", data.slow_frames.to_string()),
    ];
    if ui.available_width() >= 410.0 {
        ui.columns(3, |columns| {
            for (column, (label, value)) in columns.iter_mut().zip(&summary) {
                design::meter(column, label, value, "", None);
            }
        });
    } else {
        for (label, value) in &summary {
            ui.label(format!("{label} · {value}"));
        }
    }
    ui.label(format!(
        "p99 · {:.2} мс     Кадры ≥50 / ≥100 мс в минуту · {:.1} / {:.1}",
        data.p99_ms,
        data.slow_frames_per_minute(),
        data.severe_per_minute
    ));
    ui.weak("Интервалы между отправками кадра (Present). Время показа на мониторе может отличаться. Low = 1000 / среднее время худшего 1% или 0,1% кадров.");
    if let Some(reason) = &data.quality_warning {
        ui.colored_label(ui.visuals().warn_fg_color, reason);
    }
    design::frame_times(ui, &data.frames_ms);
    ui.collapsing("Расширенные метрики", |ui| {
        ui.label(format!(
            "FPS в худшем 0,1% кадров · {}",
            metric(data.low_01_fps)
        ));
        ui.label(format!(
            "Кадры от 50 мс · суммарно {:.0} мс",
            data.slow_frames_ms
        ));
        ui.label(format!(
            "ID процесса {} · {} интервалов между кадрами · {} цепочек вывода кадров",
            result.pid,
            data.frames_ms.len(),
            data.swap_chains
        ));
    });
    ui.label("Файл с результатами замера (CSV)");
    ui.add(
        Label::new(result.csv.display().to_string())
            .wrap()
            .selectable(true),
    );
}

fn action_sample(status: &boost_session::Status) -> comparison::ActionSample {
    let rt = status.runtime.as_ref().ok();
    comparison::ActionSample {
        qpc: crate::diagnostics::qpc().ok(),
        awake: rt.is_some_and(|r| r.awake),
        priority: rt.is_some_and(|r| r.priority_changed),
        unrestricted_speed: rt.is_some_and(|r| r.unrestricted_speed),
        cpu_sets: rt.is_some_and(|r| r.cpu_sets),
        pointer: rt.is_some_and(|r| r.shooter_pointer),
        laptop_performance: rt.is_some_and(|r| r.laptop_performance),
        power: status.power_active,
        lowered: status.background.as_ref().map_or(0, |b| b.lowered),
        closed: status.closing.as_ref().map_or(0, |a| a.closed.len()),
        search_paused: status.search.as_ref().is_ok_and(|s| s.stopped),
        trim_completed: matches!(status.memory_result, Some(Ok(_))),
    }
}
