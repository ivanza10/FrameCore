use crate::{
    catalog,
    priority_policy::{protected_name, reaches_shell, restore_priority},
    watch,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fs::{self, File, OpenOptions},
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_PARAMETER, WAIT_OBJECT_0},
    System::{
        RemoteDesktop::ProcessIdToSessionId,
        Threading::{
            BELOW_NORMAL_PRIORITY_CLASS, GetPriorityClass, IsProcessCritical,
            NORMAL_PRIORITY_CLASS, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SET_INFORMATION, PROCESS_SYNCHRONIZE, SetPriorityClass, WaitForSingleObject,
        },
    },
    UI::WindowsAndMessaging::{GetForegroundWindow, GetShellWindow, GetWindowThreadProcessId},
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Change {
    pid: u32,
    created: u64,
    path: PathBuf,
}

#[derive(Clone, Eq, PartialEq)]
pub struct Status {
    pub paths: Vec<PathBuf>,
    pub lowered: usize,
    pub error: Option<String>,
}

pub struct BackgroundPriority {
    _lock: File,
    dir: PathBuf,
    paths: Vec<PathBuf>,
    changes: Vec<Change>,
    error: Option<String>,
    windows_dir: PathBuf,
    desktop_session: u32,
}

impl BackgroundPriority {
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
            paths: load(&dir.join("background-apps.json"))?,
            changes: load(&dir.join("background-priority-session.json"))?,
            _lock: lock,
            dir,
            error: None,
            windows_dir,
            desktop_session,
        };
        priority.restore_all();
        Ok(priority)
    }

    pub fn has_rules(&self) -> bool {
        !self.paths.is_empty()
    }

    pub fn has_changes(&self) -> bool {
        !self.changes.is_empty()
    }

    pub fn status(&self) -> Status {
        Status {
            paths: self.paths.clone(),
            lowered: self.changes.len(),
            error: self.error.clone(),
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
                self.restore_where(|change| change.path == path);
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    fn protected(&self, path: &Path, games: &[PathBuf]) -> bool {
        path.starts_with(&self.windows_dir)
            || games.iter().any(|game| path.starts_with(game))
            || path.file_name().is_none_or(protected_name)
    }

    pub fn refresh(&mut self, games: &[PathBuf]) {
        if self.paths.is_empty() {
            return;
        }
        if let Err(error) = self.refresh_inner(games) {
            self.error = Some(format!("Фоновый приоритет: {error}"));
        }
    }

    fn refresh_inner(&mut self, games: &[PathBuf]) -> io::Result<()> {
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
        self.restore_where(|change| {
            focused.contains(&change.pid)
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
            return Ok(());
        }
        for entry in processes.values() {
            if protected_name(&entry.filename)
                || focused.contains(&entry.pid)
                || self.changes.iter().any(|change| change.pid == entry.pid)
                || !self.paths.iter().any(|path| {
                    path.file_name()
                        .is_some_and(|name| name.eq_ignore_ascii_case(&entry.filename))
                })
            {
                continue;
            }
            if let Err(error) = self.lower(entry, &processes, shell, games, &mut buffer) {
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
    ) -> io::Result<()> {
        let pid = entry.pid;
        let mut session = 0;
        if unsafe { ProcessIdToSessionId(pid, &mut session) } == 0
            || session != self.desktop_session
        {
            return Ok(());
        }
        let process = open(pid, PROCESS_SET_INFORMATION)?;
        let handle = process.as_raw_handle();
        let (path, created) = watch::identity_from_handle(handle, buffer)?;
        if !self.paths.contains(&path)
            || self.protected(&path, games)
            || !trusted_ancestry(entry.parent, created, shell, processes, buffer)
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
        let mut entries = self.changes.clone();
        entries.push(Change { pid, created, path });
        self.commit_changes(entries)?;
        let result = (|| {
            if priority(handle)? != NORMAL_PRIORITY_CLASS
                || window_pid(unsafe { GetForegroundWindow() }) == pid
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
        result.map(|_| ())
    }

    pub fn restore_all(&mut self) {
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
                    "Не восстановлен приоритет {}: {error}",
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
    buffer: &mut [u16],
) -> bool {
    reaches_shell(parent, child_time, shell, |pid| {
        let entry = processes.get(&pid)?;
        let (path, created) = identity(pid, buffer).ok()?;
        let protected =
            protected_name(&entry.filename) || path.file_name().is_none_or(protected_name);
        Some((entry.parent, created, protected))
    })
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
    if path != change.path
        || created != change.created
        || priority(handle)? != BELOW_NORMAL_PRIORITY_CLASS
    {
        return Ok(());
    }
    let writable = open(change.pid, PROCESS_SET_INFORMATION)?;
    let handle = writable.as_raw_handle();
    if watch::identity_from_handle(handle, buffer)? != (path, created) {
        return Ok(());
    }
    if let Some(original) = restore_priority(
        priority(handle)?,
        BELOW_NORMAL_PRIORITY_CLASS,
        NORMAL_PRIORITY_CLASS,
    ) && unsafe { SetPriorityClass(handle, original) } == 0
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

fn load<T: Default + DeserializeOwned>(path: &Path) -> io::Result<T> {
    match File::open(path) {
        Ok(file) => Ok(serde_json::from_reader(file)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error),
    }
}

fn store<T: Serialize>(dir: &Path, name: &str, contents: &T) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(file.as_file_mut(), contents)?;
    file.as_file().sync_all()?;
    file.persist(dir.join(name))?;
    Ok(())
}
