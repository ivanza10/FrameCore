use crate::{
    booster::{Booster, ac_powered},
    catalog::data_dir,
    power_trial::{AutomaticAction, automatic_action},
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
    pub mode: Mode,
    pub notice: Option<(String, bool)>,
}

pub enum Command {
    Sessions(watch::State),
    SetAutomatic(bool),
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
    automatic: bool,
    suppressed: bool,
    games: Vec<watch::Session>,
    detection_lost_at: Option<Instant>,
    preference: io::Result<PathBuf>,
    setting_error: Option<String>,
}

fn supervise(commands: Receiver<Command>, mut report: impl FnMut(Status)) {
    let preference = data_dir().map(|dir| dir.join("booster-auto.json"));
    let setting = match &preference {
        Ok(path) => read_preference(path),
        Err(err) => Err(io::Error::other(err.to_string())),
    };
    let mut session = Session {
        device: Booster::open().map_err(|err| err.to_string()),
        active: None,
        automatic: setting.as_ref().copied().unwrap_or(false),
        suppressed: false,
        games: Vec::new(),
        detection_lost_at: None,
        preference,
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
            Ok(Command::SetAutomatic(enabled)) => session.set_automatic(enabled),
            Ok(Command::StartManual) => session.start_manual(),
            Ok(Command::Stop) => session.stop(),
            Err(RecvTimeoutError::Timeout) => session.check_active(),
        }
    }
}

impl Session {
    fn status(&self) -> Status {
        let (mode, notice) = match &self.device {
            Err(error) => (Mode::Unavailable, Some((error.clone(), true))),
            Ok(device) => {
                let mode = match &self.active {
                    Some(Run::Automatic) => Mode::ActiveAutomatic,
                    Some(Run::Manual { .. }) => Mode::ActiveManual,
                    None if device.pending() => Mode::RestoreRequired,
                    None if self.automatic && !self.suppressed => Mode::Waiting,
                    None => Mode::Off,
                };
                (
                    mode,
                    device
                        .notice()
                        .map(|(text, error)| (text.to_owned(), error)),
                )
            }
        };
        Status {
            automatic: self.automatic,
            mode,
            notice: self
                .setting_error
                .as_ref()
                .map(|error| {
                    (
                        format!("Не удалось сохранить или прочитать настройку Booster: {error}"),
                        true,
                    )
                })
                .or(notice),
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
                self.check_active();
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
                self.check_active();
            }
        }
    }

    fn reconcile(&mut self) {
        if matches!(self.active, Some(Run::Manual { .. })) {
            return;
        }
        let Ok(device) = &mut self.device else { return };
        match automatic_action(
            self.automatic,
            self.active.is_some(),
            !self.games.is_empty() && (self.detection_lost_at.is_none() || self.active.is_some()),
            self.suppressed,
        ) {
            AutomaticAction::Start if !device.pending() => {
                if device.start(&self.games[0].name) {
                    self.active = Some(Run::Automatic);
                } else {
                    self.suppressed = true;
                }
            }
            AutomaticAction::Stop => {
                self.active = None;
                device.restore();
            }
            _ => {}
        }
    }

    fn start_manual(&mut self) {
        if self.active.is_some() {
            return;
        }
        if let Ok(device) = &mut self.device
            && device.start("ручной сеанс")
        {
            self.active = Some(Run::Manual {
                until: Instant::now() + MANUAL_LIMIT,
                following_games: self.detection_lost_at.is_none() && !self.games.is_empty(),
            });
        }
    }

    fn stop(&mut self) {
        self.active = None;
        self.suppressed = !self.games.is_empty();
        if let Ok(device) = &mut self.device {
            device.restore();
        }
    }

    fn check_active(&mut self) {
        if let Some(active) = &self.active {
            let expired = matches!(active, Run::Manual { until, .. } if Instant::now() >= *until);
            let applied = self
                .device
                .as_ref()
                .is_ok_and(|device| device.applied_now());
            let detection_timeout = matches!(active, Run::Automatic)
                && self
                    .detection_lost_at
                    .is_some_and(|lost| lost.elapsed() >= DETECTION_GRACE);
            if expired || !applied || detection_timeout || !ac_powered() {
                self.stop();
            }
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
