use crate::{
    catalog,
    priority_policy::{
        Browser, CpuSample, EfficiencyTransition, SyncApp, efficiency_transition, protected_name,
        reaches_shell, restore_priority,
    },
    watch,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fs::{self, File, OpenOptions},
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_PARAMETER, HANDLE, WAIT_OBJECT_0},
    System::{
        RemoteDesktop::ProcessIdToSessionId,
        Threading::{
            BELOW_NORMAL_PRIORITY_CLASS, GetPriorityClass, GetProcessInformation,
            IsProcessCritical, MEMORY_PRIORITY_BELOW_NORMAL, MEMORY_PRIORITY_INFORMATION,
            MEMORY_PRIORITY_NORMAL, NORMAL_PRIORITY_CLASS, OpenProcess,
            PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            PROCESS_POWER_THROTTLING_STATE, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SET_INFORMATION, PROCESS_SYNCHRONIZE, ProcessMemoryPriority,
            ProcessPowerThrottling, SetPriorityClass, SetProcessInformation, WaitForSingleObject,
        },
    },
    UI::WindowsAndMessaging::{GetForegroundWindow, GetShellWindow, GetWindowThreadProcessId},
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Change {
    pid: u32,
    created: u64,
    path: PathBuf,
    #[serde(default)]
    restore_efficiency: bool,
    #[serde(default)]
    restore_memory_priority: bool,
    #[serde(default)]
    adaptive: bool,
}

#[derive(Clone, Eq, PartialEq)]
pub struct Status {
    pub paths: Vec<PathBuf>,
    pub sync_apps: BTreeSet<SyncApp>,
    pub sync_profile: Option<bool>,
    pub browsers: BTreeSet<Browser>,
    pub lowered: usize,
    pub lowered_paths: BTreeSet<PathBuf>,
    pub efficiency: bool,
    pub efficient_processes: usize,
    pub memory_priority: bool,
    pub low_memory_processes: usize,
    pub adaptive_enabled: bool,
    pub adaptive_paths: BTreeSet<PathBuf>,
    pub error: Option<String>,
}

pub struct BackgroundPriority {
    _lock: File,
    dir: PathBuf,
    paths: Vec<PathBuf>,
    sync_apps: BTreeSet<SyncApp>,
    sync_profile: Option<bool>,
    browsers: BTreeSet<Browser>,
    install_roots: Vec<PathBuf>,
    changes: Vec<Change>,
    efficiency: bool,
    efficient: BTreeSet<u32>,
    memory_priority: bool,
    lower_memory: BTreeSet<u32>,
    error: Option<String>,
    windows_dir: PathBuf,
    desktop_session: u32,
    adaptive_enabled: bool,
    adaptive_tick: Option<(Instant, u32)>,
    cpu_samples: BTreeMap<u32, CpuSample>,
}

const ADAPTIVE_INTERVAL: Duration = Duration::from_secs(6);
const ADAPTIVE_LIMIT: usize = 4;

impl BackgroundPriority {
    pub fn validate_close_path(&self, text: &str, games: &[PathBuf]) -> io::Result<PathBuf> {
        let path = catalog::exe_path(text)
            .ok_or_else(|| io::Error::other("Укажите существующий файл .exe приложения."))?
            .canonicalize()?;
        if self.protected(&path, games) || path.file_name().is_none_or(protected_close_name) {
            return Err(io::Error::other("Этот процесс защищён от закрытия."));
        }
        Ok(path)
    }

    pub fn close_targets(
        &self,
        paths: &[PathBuf],
        games: &[PathBuf],
    ) -> io::Result<Vec<crate::background_actions::CloseTarget>> {
        let foreground = window_pid(unsafe { GetForegroundWindow() });
        let shell = window_pid(unsafe { GetShellWindow() });
        if foreground == 0 || shell == 0 {
            return Ok(Vec::new());
        }
        let mut buffer = vec![0_u16; 32_768];
        let (shell_path, _) = identity(shell, &mut buffer)?;
        if !shell_path.starts_with(&self.windows_dir)
            || !shell_path
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("explorer.exe"))
        {
            return Ok(Vec::new());
        }
        let processes: BTreeMap<_, _> = watch::process_entries()?
            .into_iter()
            .map(|entry| (entry.pid, entry))
            .collect();
        let mut focused = BTreeSet::new();
        let mut pid = foreground;
        while pid != 0 && pid != shell && focused.insert(pid) {
            pid = processes.get(&pid).map_or(0, |entry| entry.parent);
        }
        Ok(processes
            .values()
            .filter_map(|entry| {
                if focused.contains(&entry.pid)
                    || protected_close_name(&entry.filename)
                    || !paths.iter().any(|path| {
                        path.file_name()
                            .is_some_and(|name| name.eq_ignore_ascii_case(&entry.filename))
                    })
                {
                    return None;
                }
                let mut session = 0;
                if unsafe { ProcessIdToSessionId(entry.pid, &mut session) } == 0
                    || session != self.desktop_session
                {
                    return None;
                }
                let process = open(entry.pid, 0).ok()?;
                let handle = process.as_raw_handle();
                let mut critical = 0;
                if unsafe { IsProcessCritical(handle, &mut critical) } == 0 || critical != 0 {
                    return None;
                }
                let (path, created) = watch::identity_from_handle(handle, &mut buffer).ok()?;
                if !paths.contains(&path)
                    || self.protected(&path, games)
                    || path.file_name().is_none_or(protected_close_name)
                    || !trusted_ancestry(
                        entry.parent,
                        created,
                        shell,
                        &processes,
                        None,
                        None,
                        &mut buffer,
                    )
                {
                    return None;
                }
                Some(crate::background_actions::CloseTarget {
                    pid: entry.pid,
                    created,
                    path,
                    session,
                })
            })
            .take(12)
            .collect())
    }

    pub fn open() -> io::Result<Self> {
        let dir = catalog::data_dir()?;
        fs::create_dir_all(&dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(dir.join("background-priority.lock"))?;
        lock.try_lock()?;
        let mut desktop_session = 0;
        if unsafe { ProcessIdToSessionId(std::process::id(), &mut desktop_session) } == 0
            || desktop_session == 0
        {
            return Err(io::Error::other(
                "Не удалось определить сеанс рабочего стола.",
            ));
        }
        let windows_dir = PathBuf::from(
            env::var_os("SystemRoot")
                .ok_or_else(|| io::Error::other("Не удалось определить папку Windows."))?,
        )
        .canonicalize()?;
        let mut priority = Self {
            paths: Vec::new(),
            sync_apps: BTreeSet::new(),
            sync_profile: None,
            browsers: BTreeSet::new(),
            efficiency: false,
            efficient: BTreeSet::new(),
            memory_priority: false,
            lower_memory: BTreeSet::new(),
            changes: load(&dir.join("background-priority-session.json"))?,
            install_roots: [
                "LOCALAPPDATA",
                "ProgramW6432",
                "ProgramFiles",
                "ProgramFiles(x86)",
            ]
            .into_iter()
            .filter_map(env::var_os)
            .filter_map(|root| PathBuf::from(root).canonicalize().ok())
            .collect(),
            _lock: lock,
            dir,
            error: None,
            windows_dir,
            desktop_session,
            adaptive_enabled: false,
            adaptive_tick: None,
            cpu_samples: BTreeMap::new(),
        };
        priority.restore_all();
        priority.paths = load(&priority.dir.join("background-apps.json"))?;
        priority.sync_apps = load(&priority.dir.join("background-sync-apps.json"))?;
        priority.sync_profile = load(&priority.dir.join("background-sync-profile.json"))?;
        priority.browsers = load(&priority.dir.join("background-browsers.json"))?;
        priority.efficiency = load(&priority.dir.join("background-efficiency.json"))?;
        priority.memory_priority = load(&priority.dir.join("background-memory-priority.json"))?;
        priority.adaptive_enabled = load(&priority.dir.join("background-adaptive.json"))?;
        Ok(priority)
    }

    pub fn has_rules(&self) -> bool {
        self.sync_profile == Some(true)
            || self.adaptive_enabled
            || !self.paths.is_empty()
            || !self.sync_apps.is_empty()
            || !self.browsers.is_empty()
    }

    pub fn has_changes(&self) -> bool {
        !self.changes.is_empty()
    }

    pub fn status(&self) -> Status {
        Status {
            paths: self.paths.clone(),
            sync_apps: self.sync_apps.clone(),
            sync_profile: self.sync_profile,
            browsers: self.browsers.clone(),
            lowered: self.changes.len(),
            efficiency: self.efficiency,
            efficient_processes: self.efficient.len(),
            memory_priority: self.memory_priority,
            low_memory_processes: self.lower_memory.len(),
            adaptive_enabled: self.adaptive_enabled,
            adaptive_paths: self
                .changes
                .iter()
                .filter(|change| change.adaptive)
                .map(|change| change.path.clone())
                .collect(),
            lowered_paths: self
                .changes
                .iter()
                .map(|change| change.path.clone())
                .collect(),
            error: self.error.clone(),
        }
    }

    pub fn set_memory_priority(&mut self, enabled: bool) {
        match store(&self.dir, "background-memory-priority.json", &enabled) {
            Ok(()) => {
                self.memory_priority = enabled;
                self.error = None;
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    pub fn set_adaptive(&mut self, enabled: bool) {
        match store(&self.dir, "background-adaptive.json", &enabled) {
            Ok(()) => {
                self.adaptive_enabled = enabled;
                self.error = None;
                if !enabled {
                    self.reset_adaptive();
                }
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    fn reset_adaptive(&mut self) {
        self.adaptive_tick = None;
        self.cpu_samples.clear();
        self.restore_where(|change| change.adaptive);
    }

    pub fn set_sync_profile(&mut self, enabled: bool) {
        match store(&self.dir, "background-sync-profile.json", &enabled) {
            Ok(()) => {
                self.sync_profile = Some(enabled);
                self.error = None;
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    pub fn initialize_sync_profile(&mut self) {
        if self.sync_profile.is_none() && self.sync_apps.is_empty() {
            self.set_sync_profile(true);
        }
    }

    pub fn set_efficiency(&mut self, enabled: bool) {
        match store(&self.dir, "background-efficiency.json", &enabled) {
            Ok(()) => {
                self.efficiency = enabled;
                self.error = None;
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    pub fn add(&mut self, text: &str, games: &[PathBuf]) {
        let result = (|| {
            let path = catalog::exe_path(text)
                .ok_or_else(|| {
                    io::Error::other("Укажите существующий файл .exe фонового приложения.")
                })?
                .canonicalize()?;
            if self.protected(&path, games) {
                return Err(io::Error::other("Игра, Windows или защищённое приложение."));
            }
            let mut paths = self.paths.clone();
            if !paths.contains(&path) {
                paths.push(path);
                paths.sort();
                store(&self.dir, "background-apps.json", &paths)?;
                self.paths = paths;
            }
            Ok(())
        })();
        self.error = result.err().map(|error: io::Error| error.to_string());
    }

    pub fn remove(&mut self, path: &Path) {
        let mut paths = self.paths.clone();
        paths.retain(|entry| entry != path);
        match store(&self.dir, "background-apps.json", &paths) {
            Ok(()) => {
                self.paths = paths;
                self.restore_revoked();
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    pub fn set_sync_app(&mut self, app: SyncApp, enabled: bool) {
        let mut apps = self.sync_apps.clone();
        if enabled {
            apps.insert(app);
        } else {
            apps.remove(&app);
        }
        match store(&self.dir, "background-sync-apps.json", &apps) {
            Ok(()) => {
                self.sync_apps = apps;
                self.error = None;
                self.restore_revoked();
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    pub fn set_browsers(&mut self, enabled: bool) {
        let browsers = if enabled {
            Browser::ALL.into_iter().collect()
        } else {
            BTreeSet::new()
        };
        match store(&self.dir, "background-browsers.json", &browsers) {
            Ok(()) => {
                self.browsers = browsers;
                self.error = None;
                self.restore_revoked();
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    fn restore_revoked(&mut self) {
        let revoked: BTreeSet<_> = self
            .changes
            .iter()
            .filter(|change| !change.adaptive && !self.allowed(&change.path))
            .map(|change| change.pid)
            .collect();
        self.restore_where(|change| revoked.contains(&change.pid));
    }

    fn allowed(&self, path: &Path) -> bool {
        self.paths.iter().any(|entry| entry == path)
            || self.browser_allowed(path)
            || SyncApp::ALL.into_iter().any(|app| {
                (self.sync_profile == Some(true) || self.sync_apps.contains(&app))
                    && self.sync_installation(path, app)
            })
    }

    fn sync_installation(&self, path: &Path, app: SyncApp) -> bool {
        self.install_roots.iter().any(|root| {
            path.strip_prefix(root)
                .is_ok_and(|relative| app.matches_installation(relative))
        })
    }

    fn browser_allowed(&self, path: &Path) -> bool {
        self.install_roots.iter().any(|root| {
            path.strip_prefix(root).ok().is_some_and(|relative| {
                self.browsers
                    .iter()
                    .any(|browser| browser.matches_installation(relative))
            })
        })
    }

    fn protected(&self, path: &Path, games: &[PathBuf]) -> bool {
        protected_location(path, &self.windows_dir, games)
            || path.file_name().is_none_or(protected_name)
    }

    pub fn refresh(&mut self, games: &[PathBuf], game_in_front: Option<u32>) {
        self.restore_revoked();
        if !self.has_rules() {
            return;
        }
        if let Err(error) = self.refresh_inner(games, game_in_front) {
            self.error = Some(format!("Фоновый приоритет: {error}"));
            self.restore_all();
        }
    }

    fn refresh_inner(&mut self, games: &[PathBuf], game_in_front: Option<u32>) -> io::Result<()> {
        let foreground = window_pid(unsafe { GetForegroundWindow() });
        let shell = window_pid(unsafe { GetShellWindow() });
        let processes: BTreeMap<_, _> = watch::process_entries()?
            .into_iter()
            .map(|entry| (entry.pid, entry))
            .collect();
        let mut focused = BTreeSet::new();
        let mut pid = foreground;
        while pid != 0 && pid != shell && focused.insert(pid) {
            pid = processes.get(&pid).map_or(0, |entry| entry.parent);
        }
        let browser_focused = focused.iter().any(|pid| {
            processes
                .get(pid)
                .is_some_and(|entry| browser_name(&entry.filename))
        });
        self.restore_where(|change| {
            focused.contains(&change.pid)
                || (browser_focused && change.path.file_name().is_some_and(browser_name))
                || games.iter().any(|game| change.path.starts_with(game))
                || !processes.contains_key(&change.pid)
        });
        if foreground == 0 || shell == 0 {
            self.restore_all();
            return Ok(());
        }
        let mut buffer = vec![0_u16; 32_768];
        let (shell_path, _) = identity(shell, &mut buffer)?;
        if !shell_path.starts_with(&self.windows_dir)
            || !shell_path
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("explorer.exe"))
        {
            self.restore_all();
            return Ok(());
        }
        for entry in processes.values() {
            let selected_browser = !browser_focused
                && self
                    .browsers
                    .iter()
                    .any(|app| entry.filename.eq_ignore_ascii_case(app.filename()));
            if (protected_name(&entry.filename) && !selected_browser)
                || focused.contains(&entry.pid)
                || self
                    .changes
                    .iter()
                    .any(|change| change.pid == entry.pid && !change.adaptive)
                || !(selected_browser
                    || SyncApp::ALL.into_iter().any(|app| {
                        (self.sync_profile == Some(true) || self.sync_apps.contains(&app))
                            && entry.filename.eq_ignore_ascii_case(app.filename())
                    })
                    || self.paths.iter().any(|path| {
                        path.file_name()
                            .is_some_and(|name| name.eq_ignore_ascii_case(&entry.filename))
                    }))
            {
                continue;
            }
            if let Err(error) = self.lower(entry, &processes, shell, games, &mut buffer, None) {
                self.error = Some(format!("{}: {error}", entry.filename.to_string_lossy()));
            }
        }
        if self.adaptive_enabled && game_in_front == Some(foreground) {
            if let Err(error) =
                self.refresh_adaptive(&processes, shell, games, &mut buffer, foreground, &focused)
            {
                self.reset_adaptive();
                self.error = Some(format!("Автоматический контроль фона: {error}"));
            }
        } else if self.adaptive_tick.is_some() || self.changes.iter().any(|change| change.adaptive)
        {
            self.reset_adaptive();
        }
        Ok(())
    }

    fn refresh_adaptive(
        &mut self,
        processes: &BTreeMap<u32, watch::ProcessEntry>,
        shell: u32,
        games: &[PathBuf],
        buffer: &mut [u16],
        game: u32,
        focused: &BTreeSet<u32>,
    ) -> io::Result<()> {
        let now = Instant::now();
        let elapsed = match self.adaptive_tick {
            Some((last, previous_game)) if previous_game == game => now.duration_since(last),
            _ => {
                self.reset_adaptive();
                Duration::ZERO
            }
        };
        if !elapsed.is_zero() && elapsed < ADAPTIVE_INTERVAL {
            return Ok(());
        }
        self.adaptive_tick = Some((now, game));
        let windows = watch::visible_window_processes()?;
        self.restore_where(|change| {
            change.adaptive && (windows.contains(&change.pid) || focused.contains(&change.pid))
        });
        let previous = std::mem::take(&mut self.cpu_samples);
        let mut quiet = Vec::new();
        let mut candidates = Vec::new();
        for entry in processes.values() {
            if entry.pid == game
                || entry.pid == shell
                || focused.contains(&entry.pid)
                || protected_close_name(&entry.filename)
                || windows.contains(&entry.pid)
                || self
                    .changes
                    .iter()
                    .any(|change| change.pid == entry.pid && !change.adaptive)
            {
                continue;
            }
            let mut session = 0;
            if unsafe { ProcessIdToSessionId(entry.pid, &mut session) } == 0
                || session != self.desktop_session
            {
                continue;
            }
            let Ok(handle) = open(entry.pid, 0) else {
                continue;
            };
            let Ok((created, cpu_ticks)) = watch::process_cpu_time(handle.as_raw_handle()) else {
                continue;
            };
            let (sample, delta) = CpuSample::update(
                previous.get(&entry.pid).copied(),
                created,
                cpu_ticks,
                elapsed.as_nanos() / 100,
            );
            self.cpu_samples.insert(entry.pid, sample);
            if self.changes.iter().any(|change| change.pid == entry.pid) {
                if sample.quiet_intervals >= 3 {
                    quiet.push(entry.pid);
                }
            } else if sample.busy_intervals >= 2 {
                candidates.push((delta, entry.pid, created));
            }
        }
        self.restore_where(|change| change.adaptive && quiet.contains(&change.pid));
        candidates.sort_unstable_by(|a, b| b.cmp(a));
        for (_, pid, created) in candidates {
            if self.changes.iter().filter(|change| change.adaptive).count() >= ADAPTIVE_LIMIT {
                break;
            }
            // An individual process can exit or decline access between sample and action.
            if let Some(entry) = processes.get(&pid)
                && let Err(error) = self.lower(
                    entry,
                    processes,
                    shell,
                    games,
                    buffer,
                    Some((game, created)),
                )
            {
                self.error = Some(format!("{}: {error}", entry.filename.to_string_lossy()));
            }
        }
        Ok(())
    }

    fn lower(
        &mut self,
        entry: &watch::ProcessEntry,
        processes: &BTreeMap<u32, watch::ProcessEntry>,
        shell: u32,
        games: &[PathBuf],
        buffer: &mut [u16],
        adaptive: Option<(u32, u64)>,
    ) -> io::Result<()> {
        let pid = entry.pid;
        let mut session = 0;
        if unsafe { ProcessIdToSessionId(pid, &mut session) } == 0
            || session != self.desktop_session
        {
            return Ok(());
        }
        let process = match open(pid, PROCESS_SET_INFORMATION) {
            Ok(process) => process,
            Err(_) if adaptive.is_some() => return Ok(()),
            Err(error) => return Err(error),
        };
        let handle = process.as_raw_handle();
        let (path, created) = match watch::identity_from_handle(handle, buffer) {
            Ok(identity) => identity,
            Err(_) if adaptive.is_some() => return Ok(()),
            Err(error) => return Err(error),
        };
        let browser = self.browser_allowed(&path);
        let allowed = if let Some((_, sampled_created)) = adaptive {
            sampled_created == created
                && !browser
                && path
                    .file_name()
                    .is_some_and(|name| !protected_close_name(name))
                && self.install_roots.iter().any(|root| path.starts_with(root))
        } else {
            self.allowed(&path)
        };
        if !allowed
            || protected_location(&path, &self.windows_dir, games)
            || (!browser && path.file_name().is_none_or(protected_name))
            || !trusted_ancestry(
                entry.parent,
                created,
                shell,
                processes,
                browser.then_some(path.as_path()),
                adaptive
                    .is_some()
                    .then_some((self.windows_dir.as_path(), games)),
                buffer,
            )
        {
            return Ok(());
        }
        let mut critical = 0;
        if unsafe { IsProcessCritical(handle, &mut critical) } == 0
            || critical != 0
            || priority(handle)? != NORMAL_PRIORITY_CLASS
            || window_pid(unsafe { GetForegroundWindow() }) == pid
        {
            return Ok(());
        }
        let known_sync = SyncApp::ALL
            .into_iter()
            .any(|app| self.sync_installation(&path, app));
        let use_efficiency = adaptive.is_none()
            && (self.efficiency || self.sync_profile == Some(true) && known_sync);
        let restore_efficiency = use_efficiency
            && !browser
            && power_transition(handle).is_ok_and(|mode| mode == Some(EfficiencyTransition::Apply));
        let restore_memory_priority = adaptive.is_none()
            && self.memory_priority
            && known_sync
            && !browser
            && process_memory_priority(handle)
                .is_ok_and(|priority| priority == MEMORY_PRIORITY_NORMAL);
        let mut entries = self.changes.clone();
        entries.push(Change {
            pid,
            created,
            path,
            restore_efficiency,
            restore_memory_priority,
            adaptive: adaptive.is_some(),
        });
        self.commit_changes(entries)?;
        let result = (|| {
            let foreground = window_pid(unsafe { GetForegroundWindow() });
            if priority(handle)? != NORMAL_PRIORITY_CLASS
                || foreground == 0
                || foreground == pid
                || adaptive.is_some_and(|(game, _)| foreground != game)
                || (browser
                    && processes
                        .get(&foreground)
                        .is_none_or(|entry| browser_name(&entry.filename)))
            {
                return Ok(false);
            }
            if unsafe { SetPriorityClass(handle, BELOW_NORMAL_PRIORITY_CLASS) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(true)
        })();
        if !matches!(result, Ok(true)) {
            let entries = self
                .changes
                .iter()
                .filter(|change| change.pid != pid)
                .cloned()
                .collect();
            self.commit_changes(entries)?;
        }
        if !result? {
            return Ok(());
        }
        let mut base = Ok(());
        if restore_efficiency && window_pid(unsafe { GetForegroundWindow() }) != pid {
            base = (|| {
                if power_transition(handle)? == Some(EfficiencyTransition::Apply) {
                    set_efficiency(handle, PROCESS_POWER_THROTTLING_EXECUTION_SPEED)?;
                    if power_transition(handle)? == Some(EfficiencyTransition::Restore) {
                        self.efficient.insert(pid);
                    }
                }
                Ok(())
            })();
        }
        let memory = (|| {
            if restore_memory_priority
                && window_pid(unsafe { GetForegroundWindow() }) != pid
                && process_memory_priority(handle)? == MEMORY_PRIORITY_NORMAL
            {
                set_memory_priority(handle, MEMORY_PRIORITY_BELOW_NORMAL)?;
                if process_memory_priority(handle)? == MEMORY_PRIORITY_BELOW_NORMAL {
                    self.lower_memory.insert(pid);
                }
            }
            Ok(())
        })();
        base.and(memory)
    }

    pub fn restore_all(&mut self) {
        self.adaptive_tick = None;
        self.cpu_samples.clear();
        self.restore_where(|_| true);
    }

    fn restore_where(&mut self, should_restore: impl Fn(&Change) -> bool) {
        if !self.changes.iter().any(&should_restore) {
            return;
        }
        let mut buffer = vec![0_u16; 32_768];
        let mut remaining = Vec::new();
        for change in &self.changes {
            if !should_restore(change) {
                remaining.push(change.clone());
            } else if let Err(error) = restore(change, &mut buffer) {
                self.error = Some(format!(
                    "Не восстановлен фоновый режим {}: {error}",
                    change.path.display()
                ));
                remaining.push(change.clone());
            }
        }
        if remaining != self.changes
            && let Err(error) = self.commit_changes(remaining)
        {
            self.error = Some(error.to_string());
        }
    }

    fn commit_changes(&mut self, changes: Vec<Change>) -> io::Result<()> {
        store(&self.dir, "background-priority-session.json", &changes)?;
        self.efficient
            .retain(|pid| changes.iter().any(|change| change.pid == *pid));
        self.lower_memory
            .retain(|pid| changes.iter().any(|change| change.pid == *pid));
        self.changes = changes;
        Ok(())
    }
}

impl Drop for BackgroundPriority {
    fn drop(&mut self) {
        self.restore_all();
    }
}

fn trusted_ancestry(
    parent: u32,
    child_time: u64,
    shell: u32,
    processes: &BTreeMap<u32, watch::ProcessEntry>,
    permitted_browser: Option<&Path>,
    adaptive_roots: Option<(&Path, &[PathBuf])>,
    buffer: &mut [u16],
) -> bool {
    reaches_shell(parent, child_time, shell, |pid| {
        let entry = processes.get(&pid)?;
        let (path, created) = identity(pid, buffer).ok()?;
        let protected = permitted_browser != Some(path.as_path())
            && (protected_name(&entry.filename) || path.file_name().is_none_or(protected_name));
        let protected = protected
            || adaptive_roots.is_some_and(|(windows, games)| {
                protected_close_name(&entry.filename) || protected_location(&path, windows, games)
            });
        Some((entry.parent, created, protected))
    })
}

fn browser_name(name: &std::ffi::OsStr) -> bool {
    Browser::ALL
        .iter()
        .any(|browser| name.eq_ignore_ascii_case(browser.filename()))
}

fn protected_close_name(name: &std::ffi::OsStr) -> bool {
    protected_name(name)
        || [
            "upc.exe",
            "ubisoftconnect.exe",
            "uplay.exe",
            "eadesktop.exe",
            "eabackgroundservice.exe",
            "galaxyclient.exe",
            "rockstarlauncher.exe",
            "socialclubhelper.exe",
            "playgtav.exe",
            "gamingservices.exe",
            "xboxpcapp.exe",
            "teams.exe",
            "ms-teams.exe",
            "mumble.exe",
            "obs32.exe",
        ]
        .iter()
        .any(|blocked| name.eq_ignore_ascii_case(blocked))
}

fn protected_location(path: &Path, windows_dir: &Path, games: &[PathBuf]) -> bool {
    path.starts_with(windows_dir) || games.iter().any(|game| path.starts_with(game))
}

fn restore(change: &Change, buffer: &mut [u16]) -> io::Result<()> {
    let process = match open(change.pid, 0) {
        Ok(process) => process,
        Err(error) if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => return Ok(()),
        Err(error) => return Err(error),
    };
    let handle = process.as_raw_handle();
    if unsafe { WaitForSingleObject(handle, 0) } == WAIT_OBJECT_0 {
        return Ok(());
    }
    let (path, created) = watch::identity_from_handle(handle, buffer)?;
    if path != change.path || created != change.created {
        return Ok(());
    }
    let eco = || -> io::Result<bool> {
        Ok(change.restore_efficiency
            && power_transition(handle)? == Some(EfficiencyTransition::Restore))
    };
    let memory = || -> io::Result<bool> {
        Ok(change.restore_memory_priority
            && process_memory_priority(handle)? == MEMORY_PRIORITY_BELOW_NORMAL)
    };
    let eco = eco();
    let memory = memory();
    if !eco.as_ref().is_ok_and(|&enabled| enabled)
        && !memory.as_ref().is_ok_and(|&enabled| enabled)
        && priority(handle)? != BELOW_NORMAL_PRIORITY_CLASS
    {
        return eco.and(memory).map(|_| ());
    }
    let writable = open(change.pid, PROCESS_SET_INFORMATION)?;
    let handle = writable.as_raw_handle();
    if watch::identity_from_handle(handle, buffer)? != (path, created) {
        return Ok(());
    }
    let restore_cpu = || {
        if let Some(original) = restore_priority(
            priority(handle)?,
            BELOW_NORMAL_PRIORITY_CLASS,
            NORMAL_PRIORITY_CLASS,
        ) && unsafe { SetPriorityClass(handle, original) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    let cpu = restore_cpu();
    let eco = (|| {
        if change.restore_efficiency
            && power_transition(handle)? == Some(EfficiencyTransition::Restore)
        {
            set_efficiency(handle, 0)?;
        }
        Ok(())
    })();
    let memory = (|| {
        if change.restore_memory_priority
            && process_memory_priority(handle)? == MEMORY_PRIORITY_BELOW_NORMAL
        {
            set_memory_priority(handle, MEMORY_PRIORITY_NORMAL)?;
        }
        Ok(())
    })();
    cpu.and(eco).and(memory)
}

fn process_memory_priority(handle: HANDLE) -> io::Result<u32> {
    let mut info = MEMORY_PRIORITY_INFORMATION::default();
    if unsafe {
        GetProcessInformation(
            handle,
            ProcessMemoryPriority,
            (&mut info as *mut MEMORY_PRIORITY_INFORMATION).cast(),
            size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(info.MemoryPriority)
}

fn set_memory_priority(handle: HANDLE, priority: u32) -> io::Result<()> {
    let info = MEMORY_PRIORITY_INFORMATION {
        MemoryPriority: priority,
    };
    if unsafe {
        SetProcessInformation(
            handle,
            ProcessMemoryPriority,
            (&info as *const MEMORY_PRIORITY_INFORMATION).cast(),
            size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn power_transition(
    handle: windows_sys::Win32::Foundation::HANDLE,
) -> io::Result<Option<EfficiencyTransition>> {
    let mut mode = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ..Default::default()
    };
    if unsafe {
        GetProcessInformation(
            handle,
            ProcessPowerThrottling,
            (&mut mode as *mut PROCESS_POWER_THROTTLING_STATE).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(efficiency_transition(
        mode.ControlMask,
        mode.StateMask,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    ))
}

fn set_efficiency(handle: windows_sys::Win32::Foundation::HANDLE, mask: u32) -> io::Result<()> {
    let mode = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: mask,
        StateMask: mask,
    };
    if unsafe {
        SetProcessInformation(
            handle,
            ProcessPowerThrottling,
            (&mode as *const PROCESS_POWER_THROTTLING_STATE).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn identity(pid: u32, buffer: &mut [u16]) -> io::Result<(PathBuf, u64)> {
    let process = open(pid, 0)?;
    watch::identity_from_handle(process.as_raw_handle(), buffer)
}

fn window_pid(window: windows_sys::Win32::Foundation::HWND) -> u32 {
    let mut pid = 0;
    if !window.is_null() {
        unsafe { GetWindowThreadProcessId(window, &mut pid) };
    }
    pid
}

fn open(pid: u32, rights: u32) -> io::Result<OwnedHandle> {
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | rights,
            0,
            pid,
        )
    };
    if handle.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
}

fn priority(handle: windows_sys::Win32::Foundation::HANDLE) -> io::Result<u32> {
    let value = unsafe { GetPriorityClass(handle) };
    if value == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(value)
    }
}

pub(crate) fn load<T: Default + DeserializeOwned>(path: &Path) -> io::Result<T> {
    match File::open(path) {
        Ok(file) => Ok(serde_json::from_reader(file)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error),
    }
}

pub(crate) fn store<T: Serialize>(dir: &Path, name: &str, contents: &T) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(file.as_file_mut(), contents)?;
    file.as_file().sync_all()?;
    file.persist(dir.join(name))?;
    Ok(())
}
