use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io,
    mem::size_of,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{ERROR_NO_MORE_FILES, FILETIME, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    },
    UI::WindowsAndMessaging::{
        EnumWindows, GW_OWNER, GetWindow, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    },
};

const POLL_INTERVAL: Duration = Duration::from_secs(3);

#[derive(Clone)]
pub struct Target {
    name: String,
    executable: PathBuf,
}

impl Target {
    pub fn new(name: String, executable: &Path) -> io::Result<Self> {
        Ok(Self {
            name,
            executable: executable.canonicalize()?,
        })
    }

    pub fn executable(&self) -> &Path {
        &self.executable
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Session {
    pub name: String,
    pub pid: u32,
    pub executable: PathBuf,
    pub(crate) started: u64,
}

pub type State = (usize, Result<Vec<Session>, String>);

pub fn watch(targets: Receiver<Vec<Target>>, mut report: impl FnMut(State)) {
    let Ok(initial) = targets.recv() else {
        return;
    };
    let mut active = GameTargets::new(initial);
    let mut previous = None;
    loop {
        let state = (
            active.count,
            active.running().map_err(|err| err.to_string()),
        );
        if previous.as_ref() != Some(&state) {
            report(state.clone());
            previous = Some(state);
        }
        let updated = if active.by_name.is_empty() {
            targets.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            targets.recv_timeout(POLL_INTERVAL)
        };
        match updated {
            Ok(updated) => active.replace(updated),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

pub fn running(targets: &[Target]) -> io::Result<Vec<Session>> {
    GameTargets::new(targets.to_vec()).running()
}

struct GameTargets {
    count: usize,
    by_name: BTreeMap<OsString, Vec<Target>>,
    path_buffer: Vec<u16>,
}

impl GameTargets {
    fn new(targets: Vec<Target>) -> Self {
        let mut active = Self {
            count: 0,
            by_name: BTreeMap::new(),
            path_buffer: Vec::new(),
        };
        active.replace(targets);
        active
    }

    fn replace(&mut self, targets: Vec<Target>) {
        self.count = targets.len();
        self.by_name.clear();
        for target in targets {
            if let Some(name) = target.executable.file_name() {
                self.by_name
                    .entry(name.to_ascii_lowercase())
                    .or_default()
                    .push(target);
            }
        }
        if self.by_name.is_empty() {
            self.path_buffer = Vec::new();
        }
    }

    fn running(&mut self) -> io::Result<Vec<Session>> {
        let mut found = Vec::new();
        if self.by_name.is_empty() {
            return Ok(found);
        }
        for entry in process_entries()? {
            if let Some(candidates) = self.by_name.get(&entry.filename) {
                self.path_buffer.resize(32_768, 0);
                if let Some((actual, started)) = process_identity(entry.pid, &mut self.path_buffer)
                    && let Some(target) =
                        candidates.iter().find(|target| target.executable == actual)
                {
                    found.push(Session {
                        name: target.name.clone(),
                        pid: entry.pid,
                        executable: actual,
                        started,
                    });
                }
            }
        }
        found.sort_unstable();
        if found.is_empty() {
            self.path_buffer = Vec::new();
        }
        Ok(found)
    }
}

pub struct ProcessEntry {
    pub pid: u32,
    pub parent: u32,
    pub filename: OsString,
}

pub fn process_entries() -> io::Result<Vec<ProcessEntry>> {
    // Tool Help provides process identities for this snapshot, without performance counters.
    let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let snapshot = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut processes = Vec::new();
    let mut valid = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
    while valid != 0 {
        let end = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let filename = OsString::from_wide(&entry.szExeFile[..end]).to_ascii_lowercase();
        processes.push(ProcessEntry {
            pid: entry.th32ProcessID,
            parent: entry.th32ParentProcessID,
            filename,
        });
        valid = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
        return Err(error);
    }
    Ok(processes)
}

pub fn visible_window_processes() -> io::Result<BTreeSet<u32>> {
    unsafe extern "system" fn collect(window: HWND, data: LPARAM) -> i32 {
        if unsafe { IsWindowVisible(window) } != 0 {
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(window, &mut pid) };
            if pid != 0 {
                // EnumWindows invokes the callback synchronously.
                unsafe { &mut *(data as *mut BTreeSet<u32>) }.insert(pid);
            }
        }
        1
    }
    let mut processes = BTreeSet::new();
    if unsafe {
        EnumWindows(
            Some(collect),
            (&mut processes as *mut BTreeSet<u32>) as LPARAM,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(processes)
}

pub fn open_windows() -> io::Result<Vec<Session>> {
    unsafe extern "system" fn collect(window: HWND, data: LPARAM) -> i32 {
        // EnumWindows calls back synchronously on the calling thread.
        let titles = unsafe { &mut *(data as *mut BTreeMap<u32, String>) };
        if unsafe { IsWindowVisible(window) } == 0
            || !unsafe { GetWindow(window, GW_OWNER) }.is_null()
        {
            return 1;
        }
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(window, &mut pid) };
        if pid == 0 || pid == std::process::id() || titles.contains_key(&pid) {
            return 1;
        }
        let mut text = [0u16; 512];
        let length = unsafe { GetWindowTextW(window, text.as_mut_ptr(), text.len() as i32) };
        if length > 0 {
            let title = String::from_utf16_lossy(&text[..length as usize]);
            if !title.trim().is_empty() {
                titles.insert(pid, title);
            }
        }
        1
    }

    let mut titles = BTreeMap::new();
    if unsafe {
        EnumWindows(
            Some(collect),
            (&mut titles as *mut BTreeMap<u32, String>) as LPARAM,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut buffer = vec![0u16; 32_768];
    let mut windows = titles
        .into_iter()
        .filter_map(|(pid, name)| {
            let (executable, started) = process_identity(pid, &mut buffer)?;
            Some(Session {
                name,
                pid,
                executable,
                started,
            })
        })
        .collect::<Vec<_>>();
    windows.sort_unstable();
    Ok(windows)
}

fn process_identity(pid: u32, buffer: &mut [u16]) -> Option<(PathBuf, u64)> {
    // Open the candidate for basic process information only.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    // A successful OpenProcess returns a handle owned by the caller.
    let process = unsafe { OwnedHandle::from_raw_handle(handle) };
    identity_from_handle(process.as_raw_handle(), buffer).ok()
}

pub fn identity_from_handle(process: HANDLE, buffer: &mut [u16]) -> io::Result<(PathBuf, u64)> {
    let mut length = buffer.len() as u32;
    // QueryFullProcessImageNameW receives the actual buffer count in UTF-16 code units.
    if unsafe { QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut length) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let (started, _) = process_cpu_time(process)?;
    let path = PathBuf::from(OsString::from_wide(&buffer[..length as usize]));
    Ok((path.canonicalize()?, started))
}

pub fn process_cpu_time(process: HANDLE) -> io::Result<(u64, u64)> {
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // Read the creation timestamp to distinguish restarts and reused PIDs.
    if unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let ticks =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    Ok((ticks(created), ticks(kernel).saturating_add(ticks(user))))
}

pub fn executable_matches(pid: u32, path: &Path) -> bool {
    process_identity(pid, &mut vec![0; 32_768]).is_some_and(|(image, _)| image == path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        env,
        os::windows::process::CommandExt,
        process::{Command, Stdio},
    };

    #[test]
    fn detects_an_executable_from_start_to_exit() -> io::Result<()> {
        let shell = PathBuf::from(
            env::var_os("SystemRoot")
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "SystemRoot is not set"))?,
        )
        .join("System32/cmd.exe");
        let target = Target::new("Test process".into(), &shell)?;
        let mut child = Command::new(shell)
            .args(["/d", "/q"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()?;
        let pid = child.id();
        let during = running(std::slice::from_ref(&target));
        child.kill()?;
        child.wait()?;
        assert!(
            during?
                .iter()
                .any(|session| session.pid == pid && session.started > 0)
        );
        assert!(!running(&[target])?.iter().any(|session| session.pid == pid));
        Ok(())
    }
}
