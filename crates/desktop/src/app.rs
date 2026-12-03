use crate::{
    background, boost_session, booster, capture, catalog, hardware, memory_check, tray, watch,
};
use eframe::egui::{
    self, Color32, ComboBox, Context, Frame, Label, Pos2, RichText, ScrollArea, Sense, Shape,
    Stroke, TextEdit, Ui, Vec2, ViewportBuilder, ViewportCommand, Visuals,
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

const ACCENT: Color32 = Color32::from_rgb(96, 171, 243);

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
        notify(Event::BoostStatus(status));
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
    scan_inventory(watch_targets.clone(), move |event| {
        notify(event);
    });

    let mut latest_inventory = None;
    let mut latest_sessions = None;
    let mut latest_boost = None;
    if hidden_start && tray.is_ok() {
        // Keep only the newest state while no GUI exists. The watcher runs in this mode too.
        loop {
            match events.recv() {
                Ok(Event::Tray(tray::Action::Open)) => break,
                Ok(event @ Event::Inventory(..)) => latest_inventory = Some(event),
                Ok(event @ Event::Sessions(..)) => latest_sessions = Some(event),
                Ok(event @ Event::BoostStatus(..)) => latest_boost = Some(event),
                Ok(Event::Tray(tray::Action::Exit)) | Err(_) => return Ok(()),
                Ok(_) => {}
            }
        }
    }
    let startup_events = [latest_inventory, latest_sessions, latest_boost]
        .into_iter()
        .flatten()
        .collect();
    let background = Background {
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
                .with_inner_size([920.0, 680.0])
                .with_min_inner_size([600.0, 450.0]),
            ..Default::default()
        },
        Box::new(move |cc| {
            let _ = wake.set(cc.egui_ctx.clone());
            cc.egui_ctx.set_visuals(Visuals::dark());
            Ok(Box::new(App::new(&cc.egui_ctx, background)))
        }),
    )
}

fn scan_inventory(
    watch_targets: Sender<Vec<watch::Target>>,
    notify: impl FnOnce(Event) + Send + 'static,
) {
    thread::spawn(move || {
        let (games, folders, error) = catalog::discover();
        let targets = games
            .iter()
            .filter_map(|game| {
                watch::Target::new(game.name.clone(), game.confirmed_executable()?).ok()
            })
            .collect();
        let _ = watch_targets.send(targets);
        notify(Event::Inventory(games, folders, error));
    });
}

struct Background {
    startup_events: VecDeque<Event>,
    sender: Sender<Event>,
    events: Receiver<Event>,
    watch_targets: Sender<Vec<watch::Target>>,
    tray: Result<tray::Tray, String>,
    booster: boost_session::Service,
    startup_error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Games,
    Booster,
    System,
}

enum Event {
    Tray(tray::Action),
    Inventory(Vec<catalog::Game>, Vec<PathBuf>, Option<String>),
    Sessions(watch::State),
    BoostStatus(boost_session::Status),
    MemorySnapshot(bool, Result<memory_check::Snapshot, String>),
    Hardware(Result<hardware::Hardware, String>),
    Usage(hardware::Usage),
    Benchmark(Result<capture::Benchmark, String>),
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
            Self::Mixed => "Booster менялся во время записи",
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
    startup_events: VecDeque<Event>,
    events: Receiver<Event>,
    sender: Sender<Event>,
    sample: Sender<()>,
    sample_pending: bool,
    last_sample: Instant,
    inventory_pending: bool,
    inventory_error: Option<String>,
    folders: Vec<PathBuf>,
    folder_path: String,
    folder_error: Option<String>,
    watch_targets: Sender<Vec<watch::Target>>,
    tray: Result<tray::Tray, String>,
    window_hidden: bool,
    exit_requested: bool,
    startup_error: Option<String>,
    exit_message: bool,
    sessions: Option<watch::State>,
    booster: boost_session::Service,
    boost_status: Option<boost_session::Status>,
    memory_before: Option<memory_check::Snapshot>,
    memory_after: Option<memory_check::Snapshot>,
    memory_pending: bool,
    memory_error: Option<String>,
    baseline: Option<Baseline>,
    recorded_boost: RecordedBoost,
    games: Vec<catalog::Game>,
    selected: Option<usize>,
    executable: String,
    manual_name: String,
    presentmon: String,
    seconds: u64,
    collect_diagnostics: bool,
    started: Option<Instant>,
    cancel: Arc<AtomicBool>,
    result: Option<capture::Benchmark>,
    error: Option<String>,
    manual_error: Option<String>,
    hardware: Option<Result<hardware::Hardware, String>>,
    usage: Option<hardware::Usage>,
}

impl App {
    fn new(ctx: &Context, background: Background) -> Self {
        let Background {
            startup_events,
            sender,
            events,
            watch_targets,
            tray,
            booster,
            startup_error,
        } = background;
        let (sample, requests) = mpsc::channel::<()>();
        let (system_sender, system_ctx) = (sender.clone(), ctx.clone());
        thread::spawn(move || {
            let (mut scanner, hardware) = match hardware::Scanner::new() {
                Ok(pair) => pair,
                Err(error) => {
                    post(&system_sender, &system_ctx, Event::Hardware(Err(error)));
                    return;
                }
            };
            post(&system_sender, &system_ctx, Event::Hardware(Ok(hardware)));
            while requests.recv().is_ok() {
                post(&system_sender, &system_ctx, Event::Usage(scanner.sample()));
            }
        });
        let mut app = Self {
            page: Page::Games,
            startup_events,
            events,
            sender,
            sample,
            sample_pending: false,
            last_sample: Instant::now(),
            inventory_pending: true,
            inventory_error: None,
            folders: Vec::new(),
            folder_path: String::new(),
            folder_error: None,
            watch_targets,
            tray,
            window_hidden: false,
            exit_requested: false,
            startup_error,
            exit_message: false,
            sessions: None,
            booster,
            boost_status: None,
            memory_before: None,
            memory_after: None,
            memory_pending: false,
            memory_error: None,
            baseline: None,
            recorded_boost: RecordedBoost::Unknown,
            games: Vec::new(),
            selected: None,
            executable: String::new(),
            manual_name: String::new(),
            presentmon: capture::packaged_presentmon()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            seconds: 60,
            collect_diagnostics: false,
            started: None,
            cancel: Arc::new(AtomicBool::new(false)),
            result: None,
            error: None,
            manual_error: None,
            hardware: None,
            usage: None,
        };
        app.request_sample();
        app
    }

    fn refresh_games(&mut self, ctx: &Context) {
        self.inventory_pending = true;
        let (sender, ctx) = (self.sender.clone(), ctx.clone());
        scan_inventory(self.watch_targets.clone(), move |event| {
            post(&sender, &ctx, event)
        });
    }

    fn request_sample(&mut self) {
        if !self.sample_pending && self.sample.send(()).is_ok() {
            self.sample_pending = true;
        }
    }

    fn select(&mut self, index: usize) {
        self.selected = Some(index);
        self.executable = self.games[index]
            .executable
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        self.error = None;
    }

    fn automatic_recording_target(&self) -> Option<&watch::Session> {
        if self.selected.is_some() || !self.executable.trim().is_empty() {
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

    fn start(&mut self, ctx: &Context) {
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
            self.error = Some("Выберите игру с известным EXE или укажите путь к EXE вручную. Если обнаружена одна запущенная игра, доступен автовыбор.".into());
            return;
        };
        let Some(presentmon) = catalog::exe_path(&self.presentmon) else {
            self.error = Some("Укажите полный путь к PresentMon CLI 2.6.0.".into());
            return;
        };
        if executable == presentmon {
            self.error = Some("Для игры и PresentMon нужны разные файлы.".into());
            return;
        }
        let (sender, ctx, seconds) = (self.sender.clone(), ctx.clone(), self.seconds);
        let collect_diagnostics = self.collect_diagnostics;
        self.cancel.store(false, Ordering::Relaxed);
        let cancel = Arc::clone(&self.cancel);
        self.started = Some(Instant::now());
        self.error = None;
        self.result = None;
        self.recorded_boost = RecordedBoost::from_status(self.boost_status.as_ref());
        thread::spawn(move || {
            let result = capture::run(
                name,
                executable,
                presentmon,
                seconds,
                collect_diagnostics,
                &cancel,
            );
            post(&sender, &ctx, Event::Benchmark(result));
        });
    }

    fn save_game(&mut self, ctx: &Context) {
        let name = self.manual_name.trim();
        let Some(executable) = catalog::exe_path(&self.executable) else {
            self.manual_error = Some("Укажите путь к EXE игры выше.".into());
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
                self.refresh_games(ctx);
            }
            Err(err) => self.manual_error = Some(format!("Не удалось сохранить игру: {err}")),
        }
    }

    fn games(&mut self, ui: &mut Ui) {
        ui.heading("Игровой сеанс");
        match &self.sessions {
            None => {
                ui.weak("Подготавливаем обнаружение игр…");
            }
            Some((0, _)) => {
                ui.weak("Для обнаружения добавьте путь к игровому EXE.");
            }
            Some((_, Ok(sessions))) if sessions.is_empty() => {
                ui.weak("Нет активных игровых сеансов.");
            }
            Some((_, Ok(sessions))) => {
                for session in sessions {
                    ui.label(format!("Запущена: {}", session.name));
                }
            }
            Some((_, Err(error))) => {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("Обнаружение игр недоступно: {error}"),
                );
            }
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let current = self
                .selected
                .and_then(|i| self.games.get(i))
                .map(|g| g.name.as_str())
                .unwrap_or("Автовыбор игры");
            let mut selected = self.selected;
            ComboBox::from_id_salt("games")
                .width(300.0)
                .selected_text(current)
                .show_ui(ui, |ui| {
                    for (i, game) in self.games.iter().enumerate() {
                        ui.selectable_value(
                            &mut selected,
                            Some(i),
                            format!("{}  ·  {}", game.name, game.source),
                        );
                    }
                    ui.selectable_value(&mut selected, None, "Автовыбор игры");
                });
            if self.started.is_none() && self.selected != selected {
                if let Some(i) = selected {
                    self.select(i);
                } else {
                    self.selected = None;
                    self.executable.clear();
                }
            }
            if ui
                .add_enabled(
                    !self.inventory_pending,
                    egui::Button::new("Обновить список"),
                )
                .clicked()
            {
                self.refresh_games(ui.ctx());
            }
        });
        if let Some(error) = &self.inventory_error {
            ui.label(error);
        } else if self.inventory_pending {
            ui.weak("Ищем установленные игры…");
        } else if self.games.is_empty() {
            ui.weak("Игры не найдены. Добавьте папку с играми или укажите игровой EXE.");
        }
        if let Some(game) = self.selected.and_then(|i| self.games.get(i)) {
            ui.add(Label::new(game.directory.display().to_string()).wrap());
        }
        ui.collapsing("Папки с играми", |ui| {
            ui.weak("Выберите общую папку для установок вне лаунчеров или папку одной игры.");
            ui.horizontal(|ui| {
                ui.add(TextEdit::singleline(&mut self.folder_path).hint_text(r"D:\Games"));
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
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            !self.inventory_pending && self.started.is_none(),
                            egui::Button::new("Убрать"),
                        )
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
        ui.add_space(12.0);
        ui.label("Исполняемый файл игры");
        ui.add_enabled(
            self.started.is_none(),
            TextEdit::singleline(&mut self.executable)
                .desired_width(f32::INFINITY)
                .hint_text(r"D:\Games\Game\Game.exe"),
        );
        ui.weak("Если путь пуст или ведёт к лаунчеру, возьмите путь запущенной игры в Диспетчере задач → «Подробности».");
        ui.collapsing(
            "Запомнить игру для автообнаружения",
            |ui| {
                ui.horizontal(|ui| {
                    ui.add(TextEdit::singleline(&mut self.manual_name).hint_text("Название"));
                    if ui
                        .add_enabled(
                            !self.inventory_pending && self.started.is_none(),
                            egui::Button::new("Сохранить"),
                        )
                        .clicked()
                    {
                        self.save_game(ui.ctx());
                    }
                });
                if let Some(error) = &self.manual_error {
                    ui.label(error);
                }
            },
        );
        ui.add_space(14.0);
        ui.separator();
        ui.add_space(10.0);
        ui.heading("Запись времени кадра");
        if self.started.is_none()
            && let Some(session) = self.automatic_recording_target()
        {
            ui.label(format!("Будет записана: {}", session.name));
        }
        ui.weak(
            "Начните запись во время игры. При одной обнаруженной игре цель выбирается автоматически. Результат сохранится в CSV.",
        );
        ui.add_enabled_ui(self.started.is_none(), |ui| {
            ui.checkbox(
                &mut self.collect_diagnostics,
                "Снять нагрузку ПК вместе с FPS",
            );
            ui.horizontal(|ui| {
                ui.label("Длительность");
                ComboBox::from_id_salt("duration")
                    .selected_text(format!("{} с", self.seconds))
                    .show_ui(ui, |ui| {
                        for duration in [30, 60, 120] {
                            ui.selectable_value(
                                &mut self.seconds,
                                duration,
                                format!("{duration} с"),
                            );
                        }
                    });
                if ui.button("Начать запись").clicked() {
                    self.start(ui.ctx());
                }
            });
            ui.collapsing("Настройки PresentMon", |ui| {
                ui.label("Путь к PresentMon CLI 2.6.0");
                ui.add(TextEdit::singleline(&mut self.presentmon).desired_width(f32::INFINITY));
            });
        });
        if let Some(started) = self.started {
            let seconds = started.elapsed().as_secs_f32();
            let stopping = self.cancel.load(Ordering::Relaxed);
            if ui
                .add_enabled(!stopping, egui::Button::new("Остановить запись"))
                .clicked()
            {
                self.cancel.store(true, Ordering::Relaxed);
            }
            ui.add(
                egui::ProgressBar::new((seconds / self.seconds as f32).min(1.0)).text(
                    if stopping {
                        "Запись останавливается…"
                    } else if seconds < self.seconds as f32 {
                        "Идёт запись"
                    } else {
                        "Обработка CSV"
                    },
                ),
            );
            ui.ctx().request_repaint_after(Duration::from_millis(300));
        }
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        if let Some(result) = &self.result {
            show_result(ui, result);
            ui.label(self.recorded_boost.label());
            if let Some(baseline) = &self.baseline {
                show_comparison(ui, baseline, result, self.recorded_boost);
            }
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !result.cancelled,
                        egui::Button::new("Запомнить как исходный замер"),
                    )
                    .clicked()
                {
                    self.baseline = Some(Baseline::from_result(result, self.recorded_boost));
                }
                if self.baseline.is_some() && ui.button("Сбросить исходный замер").clicked()
                {
                    self.baseline = None;
                }
            });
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

    fn memory_check(&mut self, ui: &mut Ui) {
        ui.heading("Проверка оперативной памяти");
        ui.weak("Сделайте исходный снимок, закройте обычным способом ненужную программу и сделайте второй снимок.");
        ui.add_enabled_ui(!self.memory_pending && self.started.is_none(), |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Снять показания до").clicked() {
                    self.request_memory(ui.ctx(), true);
                }
                if ui
                    .add_enabled(
                        self.memory_before.is_some(),
                        egui::Button::new("Снять показания после"),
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
            ui.label(format!(
                "Доступно RAM до · {} ГиБ",
                hardware::gib(before.memory.available_bytes)
            ));
            if let Some(after) = &self.memory_after {
                let delta =
                    after.memory.available_bytes as i128 - before.memory.available_bytes as i128;
                let commit = after.memory.commit_bytes as i128 - before.memory.commit_bytes as i128;
                ui.label(format!(
                    "Доступно RAM после · {} ГиБ ({:+.0} МиБ)",
                    hardware::gib(after.memory.available_bytes),
                    delta as f64 / 1_048_576.0
                ));
                ui.weak(format!(
                    "Изменение выделенной виртуальной памяти (commit) · {:+.0} МиБ",
                    commit as f64 / 1_048_576.0
                ));
                ui.weak("Разница относится ко всему ПК. Windows и другие процессы могут менять расход памяти между снимками.");
            }
            ui.collapsing("Кто занимал RAM до изменения", |ui| {
                for process in &before.largest_processes {
                    ui.label(format!("{} · PID {} · {} МиБ", process.name, process.pid, process.bytes / 1_048_576));
                }
                ui.weak("В рабочие наборы может входить общая память. Они показывают, что стоит проверить.");
            });
        }
    }

    fn booster(&mut self, ui: &mut Ui) {
        use boost_session::{Command, Mode};

        ui.heading("Game Booster");
        ui.collapsing("Автозапуск и трей", |ui| {
            self.startup_settings(ui)
        });
        ui.add_space(8.0);
        ui.weak("Действие Booster — временно переключить схему Windows на «Высокая производительность». Эффект проверяется сравнением записей FPS. Доступную RAM можно сравнить снимками ниже.");
        if let Ok(name) = booster::current_plan_name() {
            ui.label(format!("Активная схема: {name}"));
        }
        let Some(status) = &self.boost_status else {
            ui.weak("Подготавливаем Booster…");
            return;
        };
        let text = match status.mode {
            Mode::Off => "Booster выключен",
            Mode::Waiting => "Booster ждёт запуска игры",
            Mode::ActiveAutomatic => "Booster активен · автоматически",
            Mode::ActiveManual => "Booster активен · вручную",
            Mode::RestoreRequired => "Требуется восстановление схемы",
            Mode::Unavailable => "Booster недоступен",
        };
        if status.mode.active() {
            ui.colored_label(Color32::from_rgb(46, 159, 92), RichText::new(text).strong());
        } else {
            ui.label(RichText::new(text).strong());
        }

        let mut automatic = status.automatic;
        if ui
            .add_enabled(
                status.mode != Mode::Unavailable && self.started.is_none(),
                egui::Checkbox::new(
                    &mut automatic,
                    "Включать Booster при запуске распознанной игры",
                ),
            )
            .changed()
        {
            let _ = self.booster.input.send(Command::SetAutomatic(automatic));
        }

        if status.mode.active() || status.mode == Mode::RestoreRequired {
            let label = if status.mode == Mode::RestoreRequired {
                "Повторить восстановление"
            } else {
                "Остановить Booster"
            };
            if ui.button(label).clicked() {
                let _ = self.booster.input.send(Command::Stop);
            }
        } else if ui
            .add_enabled(
                status.mode != Mode::Unavailable && self.started.is_none(),
                egui::Button::new("Запустить Booster вручную"),
            )
            .clicked()
        {
            let _ = self.booster.input.send(Command::StartManual);
        }

        ui.weak(
            "Ручной режим доступен без распознанной игры. Он выключается по кнопке или через час. Для распознанной игры Booster также остановится после выхода.",
        );
        if let Some((notice, failed)) = &status.notice {
            if *failed {
                ui.colored_label(ui.visuals().error_fg_color, notice);
            } else {
                ui.label(notice);
            }
        }
        ui.separator();
        self.memory_check(ui);
    }

    fn startup_settings(&mut self, ui: &mut Ui) {
        if let Err(error) = &self.tray {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Трей недоступен: {error}"),
            );
            return;
        }
        match background::startup() {
            Ok(status) => {
                let info = match status {
                    background::Startup::Disabled => "Автозапуск выключен.",
                    background::Startup::ThisCopy => {
                        "FrameCore запускается в трее при входе в Windows."
                    }
                    background::Startup::OtherCopy => {
                        "Автозапуск настроен на другую копию FrameCore."
                    }
                };
                ui.label(info);
                ui.horizontal(|ui| {
                    if status != background::Startup::ThisCopy
                        && ui.button("Включить автозапуск этой копии").clicked()
                    {
                        self.startup_error = background::change_startup(true)
                            .err()
                            .map(|err| err.to_string());
                        ui.ctx().request_repaint();
                    }
                    if status != background::Startup::Disabled
                        && ui.button("Выключить автозапуск").clicked()
                    {
                        self.startup_error = background::change_startup(false)
                            .err()
                            .map(|err| err.to_string());
                        ui.ctx().request_repaint();
                    }
                });
            }
            Err(err) => {
                ui.colored_label(ui.visuals().error_fg_color, err.to_string());
            }
        }
        ui.weak("Свернуть или закрыть окно — оставить FrameCore в трее. Для завершения выберите «Выйти» в меню значка.");
        if let Some(error) = &self.startup_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }

    fn system(&mut self, ui: &mut Ui) {
        ui.heading("Состояние системы");
        if let (Some(Ok(hw)), Some(usage)) = (&self.hardware, &self.usage) {
            ui.weak(&hw.os);
            ui.add_space(10.0);
            ui.label(RichText::new(&hw.cpu).strong());
            let cores = hw
                .physical_cores
                .map_or_else(|| "—".into(), |n| n.to_string());
            ui.label(format!("{} ядер · {} потоков", cores, usage.threads.len()));
            ui.add(
                egui::ProgressBar::new(usage.cpu / 100.0).text(format!("CPU {:.0}%", usage.cpu)),
            );
            ui.collapsing("Загрузка и частота потоков", |ui| {
                for (i, (load, mhz)) in usage.threads.iter().enumerate() {
                    let freq = if *mhz == 0 {
                        "—".into()
                    } else {
                        format!("{mhz} МГц")
                    };
                    ui.label(format!("CPU {}    {load:.0}%    {freq}", i + 1));
                }
            });
            ui.add_space(10.0);
            ui.label(RichText::new("Оперативная память").strong());
            let used = usage.ram_total.saturating_sub(usage.ram_available);
            if usage.ram_total > 0 {
                ui.add(
                    egui::ProgressBar::new(used as f32 / usage.ram_total as f32).text(format!(
                        "{} / {} ГиБ в использовании",
                        hardware::gib(used),
                        hardware::gib(usage.ram_total)
                    )),
                );
            }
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
                    .map_or_else(
                        || "частота неизвестна".into(),
                        |n| format!("{n} MT/s по SMBIOS"),
                    );
                ui.label(format!("{manufacturer} · {size} ГиБ · {speed}"));
            }
            ui.add_space(10.0);
            ui.label(RichText::new("Графические адаптеры").strong());
            if usage.gpus.is_empty() {
                ui.weak("Счётчики GPU недоступны.");
            }
            for gpu in &usage.gpus {
                let load = gpu.usage.map_or_else(
                    || "загрузка недоступна".into(),
                    |n| format!("{n:.0}% суммарно по движкам"),
                );
                let memory = |bytes: Option<u64>| bytes.map_or_else(|| "—".into(), hardware::gib);
                ui.label(format!(
                    "{} · {} · VRAM FrameCore {} ГиБ · VRAM адаптера {} ГиБ",
                    gpu.name,
                    load,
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
                ui.weak("Источник WMI недоступен.");
            }
            rows(ui, "Дисплеи", &hw.displays);
            rows(ui, "Тома", &hw.disks);
        } else if let Some(Err(error)) = &self.hardware {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Данные Windows недоступны: {error}"),
            );
            return;
        } else {
            ui.spinner();
            ui.label("Считываем данные Windows…");
        }
        ui.ctx().request_repaint_after(hardware::SAMPLE_INTERVAL);
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        let mut opening = false;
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
                Event::Inventory(games, folders, error) => {
                    let previous = self.selected.and_then(|i| self.games.get(i));
                    self.selected = previous.and_then(|previous| {
                        games.iter().position(|game| {
                            game.name == previous.name
                                && game.directory == previous.directory
                                && game.source == previous.source
                        })
                    });
                    self.games = games;
                    self.folders = folders;
                    self.inventory_pending = false;
                    self.inventory_error = error;
                }
                Event::Sessions(state) => self.sessions = Some(state),
                Event::BoostStatus(status) => {
                    let mode = RecordedBoost::from_status(Some(&status));
                    if self.started.is_some() && self.recorded_boost != mode {
                        self.recorded_boost = RecordedBoost::Mixed;
                    }
                    self.boost_status = Some(status);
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
                Event::Hardware(hardware) => self.hardware = Some(hardware),
                Event::Usage(usage) => {
                    self.sample_pending = false;
                    self.last_sample = Instant::now();
                    self.usage = Some(usage);
                }
                Event::Benchmark(result) => {
                    self.started = None;
                    self.collect_diagnostics = false;
                    match result {
                        Ok(result) => self.result = Some(result),
                        Err(error) => self.error = Some(error),
                    }
                }
            }
        }
        let (minimized, closing) = ctx.input(|i| {
            (
                i.viewport().minimized.unwrap_or(false),
                i.viewport().close_requested(),
            )
        });
        if self.tray.is_ok() && !self.exit_requested && (closing || minimized) {
            if closing {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            }
            if !opening && !self.window_hidden {
                self.window_hidden = true;
                ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            }
        } else if closing && self.started.is_some() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        }
        if !minimized
            && !self.window_hidden
            && self.page == Page::System
            && self.last_sample.elapsed() >= hardware::SAMPLE_INTERVAL
        {
            self.request_sample();
        }
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        Frame::new()
            .inner_margin(20)
            .fill(ui.visuals().panel_fill)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("FrameCore").size(24.0).strong());
                    ui.add_space(18.0);
                    ui.selectable_value(&mut self.page, Page::Games, "Игры и бенчмарки");
                    ui.selectable_value(&mut self.page, Page::Booster, "Booster");
                    ui.selectable_value(&mut self.page, Page::System, "Система");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button(if ui.visuals().dark_mode {
                                "Светлая тема"
                            } else {
                                "Тёмная тема"
                            })
                            .clicked()
                        {
                            let visuals = if ui.visuals().dark_mode {
                                Visuals::light()
                            } else {
                                Visuals::dark()
                            };
                            ui.ctx().set_visuals(visuals);
                        }
                    });
                });
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(12.0);
                if let Err(error) = &self.tray {
                    ui.weak(format!("Трей недоступен: {error}"));
                }
                if self.exit_message && self.started.is_some() {
                    ui.label("Чтобы выйти, остановите запись или дождитесь её завершения.");
                }
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.page {
                        Page::Games => self.games(ui),
                        Page::Booster => self.booster(ui),
                        Page::System => self.system(ui),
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
        "Исходный замер · {} · {}",
        before.name,
        before.mode.label()
    ));
    if before.csv == result.csv {
        ui.weak("Исходный замер сохранён. Запишите ту же игру во втором режиме.");
        return;
    }
    if before.executable != result.executable {
        ui.weak("Для сравнения запишите тот же игровой EXE.");
        return;
    }
    let after = Baseline::from_result(result, mode);
    let value = |number: Option<f64>| number.map_or_else(|| "—".into(), |n| format!("{n:.1}"));
    egui::Grid::new("benchmark_comparison")
        .striped(true)
        .show(ui, |ui| {
            ui.label("Показатель");
            ui.label("До");
            ui.label("После");
            ui.label("Разница");
            ui.end_row();
            for (label, before, after) in [
                (
                    "Средний FPS",
                    Some(before.average_fps),
                    Some(after.average_fps),
                ),
                ("1% Low", before.low_fps, after.low_fps),
                (
                    "Кадров от 50 мс в минуту",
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
        ui.weak("Режим диагностики или длительность отличаются. Для вывода повторите записи в одинаковых условиях.");
    } else if !matches!(
        (before.mode, after.mode),
        (RecordedBoost::On, RecordedBoost::Off) | (RecordedBoost::Off, RecordedBoost::On)
    ) {
        ui.weak("Для проверки Booster нужен один замер с ним и один без него.");
    } else {
        ui.weak("Сравните несколько повторов в одной сцене с теми же настройками.");
    }
}

fn show_result(ui: &mut Ui, result: &capture::Benchmark) {
    let data = &result.capture;
    if result.cancelled {
        ui.weak("Запись остановлена досрочно. Ниже показан собранный отрезок.");
    }
    if let Some(diagnostics) = &result.diagnostics {
        match diagnostics {
            Ok(path) => {
                ui.label("Снимки нагрузки ПК");
                ui.add(
                    Label::new(path.display().to_string())
                        .wrap()
                        .selectable(true),
                );
            }
            Err(error) => {
                ui.colored_label(ui.visuals().error_fg_color, format!("Нагрузка ПК: {error}"));
            }
        }
    }
    let metric = |fps: Option<f64>| fps.map_or_else(|| "—".into(), |n| format!("{n:.1}"));
    ui.add_space(12.0);
    ui.label(RichText::new(&result.name).strong());
    ui.label(format!(
        "Средний FPS {:.1}     1% Low {}     0,1% Low {}",
        data.average_fps,
        metric(data.low_1_fps),
        metric(data.low_01_fps)
    ));
    ui.weak(format!(
        "PID {} · {} интервалов Present · {} цепочек кадров",
        result.pid,
        data.frames_ms.len(),
        data.swap_chains
    ));
    ui.label(format!(
        "Кадры ≥ 50 мс: {} · суммарно {:.0} мс",
        data.slow_frames, data.slow_frames_ms
    ));
    let peak = data.frames_ms.iter().copied().fold(50.0f64, f64::max);
    ui.label(format!("Время кадра · 0–{peak:.1} мс"));
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width().max(1.0), 130.0),
        Sense::hover(),
    );
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 6, ui.visuals().faint_bg_color);
    let series = &data.frames_ms;
    let samples = series.len().div_ceil((rect.width() as usize).max(2));
    let bins = series.len().div_ceil(samples);
    let points = series
        .chunks(samples)
        .enumerate()
        .map(|(i, chunk)| {
            let local_peak = chunk.iter().copied().fold(0.0f64, f64::max);
            let x = i as f32 / bins.saturating_sub(1).max(1) as f32;
            let y = (local_peak / peak) as f32;
            Pos2::new(
                rect.left() + rect.width() * x,
                rect.bottom() - rect.height() * y,
            )
        })
        .collect::<Vec<_>>();
    painter.add(Shape::line(points, Stroke::new(1.4, ACCENT)));
    ui.add(
        Label::new(result.csv.display().to_string())
            .wrap()
            .selectable(true),
    );
}
