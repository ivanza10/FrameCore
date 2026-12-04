use crate::{catalog, priority};
use std::{
    fs::{self, File, OpenOptions},
    io,
    mem::size_of,
    path::PathBuf,
    ptr::{null, null_mut},
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{ERROR_SUCCESS, FILETIME, WAIT_OBJECT_0},
    System::{
        RestartManager::*,
        Services::*,
        Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    },
    UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
};

pub struct CloseTarget {
    pub pid: u32,
    pub created: u64,
    pub path: PathBuf,
    pub session: u32,
}

#[derive(Clone, Default, Eq, PartialEq)]
pub struct AppStatus {
    pub paths: Vec<PathBuf>,
    pub closed: Vec<String>,
    pub notices: Vec<String>,
    pub restoring: bool,
}

pub struct Apps {
    paths: Vec<PathBuf>,
    status: AppStatus,
    run: Option<AppRun>,
}

impl Apps {
    pub fn open() -> io::Result<Self> {
        let paths = priority::load(&catalog::data_dir()?.join("close-apps.json"))?;
        Ok(Self {
            paths,
            status: AppStatus::default(),
            run: None,
        })
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    pub fn status(&mut self) -> AppStatus {
        if let Some(run) = &self.run {
            loop {
                match run.events.try_recv() {
                    Ok(AppEvent::Closed(name)) => self.status.closed.push(name),
                    Ok(AppEvent::Notice(text)) => self.status.notices.push(text),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.run = None;
                        break;
                    }
                }
            }
        }
        self.status.paths.clone_from(&self.paths);
        self.status.restoring = self.run.as_ref().is_some_and(|run| run.stop.is_none());
        self.status.clone()
    }

    pub fn set_rule(&mut self, path: PathBuf, add: bool) {
        let mut paths = self.paths.clone();
        if add && !paths.contains(&path) {
            paths.push(path);
        } else if !add {
            paths.retain(|entry| entry != &path);
        }
        match catalog::data_dir().and_then(|dir| priority::store(&dir, "close-apps.json", &paths)) {
            Ok(()) => self.paths = paths,
            Err(err) => self.notice(format!("Не удалось сохранить правило закрытия: {err}")),
        }
    }

    pub fn notice(&mut self, text: String) {
        self.status.notices.push(text);
    }

    pub fn start(&mut self, targets: Vec<CloseTarget>, game_pid: u32) -> bool {
        if self.run.is_some() {
            self.notice("Предыдущий список приложений ещё восстанавливается.".into());
            return false;
        }
        self.status.closed.clear();
        self.status.notices.clear();
        if !targets.is_empty() {
            self.run = Some(AppRun::start(targets, game_pid));
        } else if !self.paths.is_empty() {
            self.notice("Подходящих открытых фоновых приложений нет.".into());
        }
        self.run.is_some()
    }

    pub fn stop(&mut self) {
        if let Some(run) = &mut self.run {
            run.stop.take();
        }
    }

    pub fn pending(&self) -> bool {
        self.run.is_some()
    }
}

enum AppEvent {
    Closed(String),
    Notice(String),
}

struct AppRun {
    stop: Option<Sender<()>>,
    events: Receiver<AppEvent>,
    worker: JoinHandle<()>,
}

impl AppRun {
    fn start(targets: Vec<CloseTarget>, game_pid: u32) -> Self {
        let (stop, stopped) = mpsc::channel::<()>();
        let (reports, events) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut sessions = Vec::new();
            for target in targets {
                if !matches!(stopped.try_recv(), Err(TryRecvError::Empty))
                    || foreground_pid() != game_pid
                {
                    break;
                }
                let name = target
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                match RestartSession::prepare(&target) {
                    Ok(session) => {
                        if !matches!(stopped.try_recv(), Err(TryRecvError::Empty))
                            || foreground_pid() != game_pid
                        {
                            break;
                        }
                        let result = session.close(target.pid);
                        // Restart Manager may have partially acted even when the shutdown reports an error.
                        sessions.push((name.clone(), session));
                        let event = match result {
                            Ok(()) => AppEvent::Closed(name),
                            Err(error) => AppEvent::Notice(format!("{name}: {error}")),
                        };
                        let _ = reports.send(event);
                    }
                    Err(error) => {
                        let _ = reports.send(AppEvent::Notice(format!("{name}: {error}")));
                    }
                }
            }
            let _ = stopped.recv();
            for (name, session) in sessions.into_iter().rev() {
                if let Err(error) = session.restart() {
                    let _ = reports.send(AppEvent::Notice(format!(
                        "{name}: Windows не подтвердила повторный запуск. {error}"
                    )));
                }
            }
        });
        Self {
            stop: Some(stop),
            events,
            worker,
        }
    }
}

impl Drop for Apps {
    fn drop(&mut self) {
        if let Some(mut run) = self.run.take() {
            run.stop.take();
            let _ = run.worker.join();
        }
    }
}

struct RestartSession(u32);

impl RestartSession {
    fn prepare(target: &CloseTarget) -> io::Result<Self> {
        let mut session = 0;
        let mut key = [0_u16; CCH_RM_SESSION_KEY as usize + 1];
        win32(unsafe { RmStartSession(&mut session, 0, key.as_mut_ptr()) })?;
        let session = Self(session);
        let process = RM_UNIQUE_PROCESS {
            dwProcessId: target.pid,
            ProcessStartTime: FILETIME {
                dwLowDateTime: target.created as u32,
                dwHighDateTime: (target.created >> 32) as u32,
            },
        };
        win32(unsafe { RmRegisterResources(session.0, 0, null(), 1, &process, 0, null()) })?;
        let mut app = RM_PROCESS_INFO::default();
        let mut needed = 0;
        let mut count = 1;
        let mut reboot = 0;
        let list_status =
            unsafe { RmGetList(session.0, &mut needed, &mut count, &mut app, &mut reboot) };
        if list_status != ERROR_SUCCESS
            || count != 1
            || reboot != 0
            || app.Process.dwProcessId != target.pid
            || app.Process.ProcessStartTime.dwLowDateTime != process.ProcessStartTime.dwLowDateTime
            || app.Process.ProcessStartTime.dwHighDateTime
                != process.ProcessStartTime.dwHighDateTime
            || app.TSSessionId != target.session
            || app.bRestartable == 0
            || (app.ApplicationType != RmMainWindow && app.ApplicationType != RmOtherWindow)
            || app.strServiceShortName[0] != 0
        {
            return Err(io::Error::other(
                "Пропущено: Windows не подтвердила штатное закрытие и повторный запуск выбранного приложения.",
            ));
        }
        let foreground_pid = foreground_pid();
        if foreground_pid == 0 || foreground_pid == target.pid {
            return Err(io::Error::other(
                "Пропущено: открыто активное окно или фокус неизвестен.",
            ));
        }
        Ok(session)
    }

    fn close(&self, pid: u32) -> io::Result<()> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        let process = unsafe { OwnedHandle::from_raw_handle(process) };
        win32(unsafe { RmShutdown(self.0, RmShutdownOnlyRegistered as u32, None) })?;
        if unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
            Ok(())
        } else {
            Err(io::Error::other(
                "Windows не подтвердила закрытие. Принудительное завершение не использовалось.",
            ))
        }
    }

    fn restart(&self) -> io::Result<()> {
        win32(unsafe { RmRestart(self.0, 0, None) })
    }
}

impl Drop for RestartSession {
    fn drop(&mut self) {
        unsafe { RmEndSession(self.0) };
    }
}

pub fn foreground_pid() -> u32 {
    let window = unsafe { GetForegroundWindow() };
    let mut pid = 0;
    if !window.is_null() {
        unsafe { GetWindowThreadProcessId(window, &mut pid) };
    }
    pid
}

fn win32(code: u32) -> io::Result<()> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

#[derive(Clone, Default, Eq, PartialEq)]
pub struct SearchStatus {
    pub enabled: bool,
    pub stopped: bool,
    pub pending: bool,
    pub notice: Option<String>,
}

pub struct SearchPause {
    _lock: File,
    dir: PathBuf,
    status: SearchStatus,
}

const RECOVERY: &str = "restore-windows-search.json";
const PREF: &str = "pause-windows-search.json";

impl SearchPause {
    pub fn open() -> io::Result<Self> {
        let dir = catalog::data_dir()?;
        fs::create_dir_all(&dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("windows-search.lock"))?;
        lock.try_lock()?;
        let mut action = Self {
            status: SearchStatus {
                enabled: false,
                stopped: false,
                pending: priority::load(&dir.join(RECOVERY))?,
                notice: None,
            },
            _lock: lock,
            dir,
        };
        action.restore();
        action.status.enabled = priority::load(&action.dir.join(PREF))?;
        Ok(action)
    }

    pub fn status(&self) -> SearchStatus {
        self.status.clone()
    }

    pub fn enabled(&self) -> bool {
        self.status.enabled
    }

    pub fn pending(&self) -> bool {
        self.status.pending
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        match priority::store(&self.dir, PREF, &enabled) {
            Ok(()) => self.status.enabled = enabled,
            Err(error) => {
                self.status.notice = Some(format!("Не удалось сохранить настройку службы: {error}"))
            }
        }
    }

    fn record(&mut self, pending: bool) -> io::Result<()> {
        priority::store(&self.dir, RECOVERY, &pending)?;
        self.status.pending = pending;
        Ok(())
    }

    pub fn pause(&mut self) {
        if !self.enabled() || self.pending() {
            return;
        }
        self.status.notice = None;
        let result = (|| {
            let service = ServiceHandle::search(
                SERVICE_QUERY_STATUS | SERVICE_ENUMERATE_DEPENDENTS | SERVICE_STOP | SERVICE_START,
            )?;
            let status = service.status()?;
            if status.dwCurrentState != SERVICE_RUNNING
                || status.dwControlsAccepted & SERVICE_ACCEPT_STOP == 0
            {
                self.status.notice = Some(
                    "Windows Search сейчас не запущена или не принимает команду остановки.".into(),
                );
                return Ok(());
            }
            let mut needed = 0;
            let mut dependents = 0;
            if unsafe {
                EnumDependentServicesW(
                    service.0,
                    SERVICE_ACTIVE,
                    null_mut(),
                    0,
                    &mut needed,
                    &mut dependents,
                )
            } == 0
                || dependents != 0
            {
                self.status.notice = Some("Windows Search пропущена: есть активные зависимости или Windows не смогла их проверить.".into());
                return Ok(());
            }
            self.record(true)?;
            let mut state = SERVICE_STATUS::default();
            if unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut state) } == 0 {
                let error = io::Error::last_os_error();
                if service
                    .status()
                    .is_ok_and(|status| status.dwCurrentState == SERVICE_RUNNING)
                {
                    self.record(false)?;
                }
                return Err(error);
            }
            self.status.stopped = state.dwCurrentState == SERVICE_STOPPED;
            Ok(())
        })();
        if let Err(error) = result {
            self.status.notice = Some(format!("Windows Search: остановка не выполнена. {error}"));
        }
    }

    pub fn observe(&mut self) {
        if self.pending() {
            match ServiceHandle::search(SERVICE_QUERY_STATUS).and_then(|service| service.status()) {
                Ok(status) => self.status.stopped = status.dwCurrentState == SERVICE_STOPPED,
                Err(error) => {
                    self.status.notice =
                        Some(format!("Не удалось проверить Windows Search: {error}"))
                }
            }
        }
    }

    pub fn restore(&mut self) {
        if !self.pending() {
            return;
        }
        let result = (|| {
            let service = ServiceHandle::search(SERVICE_QUERY_STATUS | SERVICE_START)?;
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                match service.status()?.dwCurrentState {
                    SERVICE_RUNNING => {
                        self.status.stopped = false;
                        self.record(false)?;
                        self.status.notice = Some("Служба Windows Search снова работает.".into());
                        return Ok(());
                    }
                    SERVICE_STOPPED => {
                        if unsafe { StartServiceW(service.0, 0, null()) } == 0 {
                            let error = io::Error::last_os_error();
                            if !matches!(
                                service.status()?.dwCurrentState,
                                SERVICE_RUNNING | SERVICE_START_PENDING
                            ) {
                                return Err(error);
                            }
                        }
                    }
                    SERVICE_STOP_PENDING | SERVICE_START_PENDING => {}
                    _ => return Err(io::Error::other("Служба находится в другом состоянии.")),
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::other(
                        "Windows ещё не подтвердила запуск службы.",
                    ));
                }
                thread::sleep(Duration::from_millis(150));
            }
        })();
        if let Err(error) = result {
            self.status.notice = Some(format!("Нужно вернуть Windows Search. {error}"));
        }
    }
}

impl Drop for SearchPause {
    fn drop(&mut self) {
        self.restore();
    }
}

struct ServiceHandle(SC_HANDLE);

impl ServiceHandle {
    fn search(access: u32) -> io::Result<Self> {
        let manager = unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) };
        if manager.is_null() {
            return Err(io::Error::last_os_error());
        }
        let manager = Self(manager);
        let service = unsafe { OpenServiceW(manager.0, windows_sys::core::w!("WSearch"), access) };
        if service.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(service))
        }
    }

    fn status(&self) -> io::Result<SERVICE_STATUS_PROCESS> {
        let mut status = SERVICE_STATUS_PROCESS::default();
        let mut needed = 0;
        if unsafe {
            QueryServiceStatusEx(
                self.0,
                SC_STATUS_PROCESS_INFO,
                (&mut status as *mut SERVICE_STATUS_PROCESS).cast(),
                size_of::<SERVICE_STATUS_PROCESS>() as u32,
                &mut needed,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(status)
    }
}

impl Drop for ServiceHandle {
    fn drop(&mut self) {
        unsafe { CloseServiceHandle(self.0) };
    }
}
