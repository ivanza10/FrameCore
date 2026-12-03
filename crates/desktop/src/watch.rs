use std::{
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
    Foundation::{ERROR_NO_MORE_FILES, FILETIME, INVALID_HANDLE_VALUE},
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
};

const POLL_INTERVAL: Duration = Duration::from_secs(3);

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
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Session {
    pub name: String,
    pub pid: u32,
    pub executable: PathBuf,
    started: u64,
}

impl Session {
    pub fn same_instance(&self, other: &Self) -> bool {
        self.pid == other.pid && self.started == other.started
    }
}

pub type State = (usize, Result<Vec<Session>, String>);

pub fn watch(targets: Receiver<Vec<Target>>, mut report: impl FnMut(State)) {
    let Ok(mut active) = targets.recv() else {
        return;
    };
    let mut previous = None;
    loop {
        let result = if active.is_empty() {
            Ok(Vec::new())
        } else {
            running(&active).map_err(|err| err.to_string())
        };
        let state = (active.len(), result);
        if previous.as_ref() != Some(&state) {
            report(state.clone());
            previous = Some(state);
        }
        if active.is_empty() {
            let Ok(updated) = targets.recv() else {
                break;
            };
            active = updated;
            continue;
        }
        match targets.recv_timeout(POLL_INTERVAL) {
            Ok(updated) => active = updated,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

pub fn running(targets: &[Target]) -> io::Result<Vec<Session>> {
    // This snapshot contains process identities only, without CPU, memory or I/O counters.
    let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // The successful call transferred ownership of the snapshot handle.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = Vec::new();
    let mut path_buffer = vec![0u16; 32_768];
    // Tool Help requires the initialized dwSize and a writable entry for each call.
    let mut valid = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
    while valid != 0 {
        let end = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let filename = OsString::from_wide(&entry.szExeFile[..end]);
        let candidates = targets.iter().filter(|target| {
            target
                .executable
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(&filename))
        });
        let mut candidates = candidates.peekable();
        if candidates.peek().is_some()
            && let Some((actual, started)) = process_identity(entry.th32ProcessID, &mut path_buffer)
            && let Some(target) = candidates.find(|target| target.executable == actual)
        {
            found.push(Session {
                name: target.name.clone(),
                pid: entry.th32ProcessID,
                executable: actual,
                started,
            });
        }
        valid = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
    }
    let last_error = io::Error::last_os_error();
    if last_error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
        return Err(last_error);
    }
    found.sort_unstable();
    Ok(found)
}

fn process_identity(pid: u32, buffer: &mut [u16]) -> Option<(PathBuf, u64)> {
    // Open the candidate for basic process information only.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    // A successful OpenProcess returns a handle owned by the caller.
    let process = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut length = buffer.len() as u32;
    // QueryFullProcessImageNameW receives the actual buffer count in UTF-16 code units.
    if unsafe {
        QueryFullProcessImageNameW(process.as_raw_handle(), 0, buffer.as_mut_ptr(), &mut length)
    } == 0
    {
        return None;
    }
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // Read the creation timestamp to distinguish restarts and reused PIDs.
    if unsafe {
        GetProcessTimes(
            process.as_raw_handle(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return None;
    }
    let path = PathBuf::from(OsString::from_wide(&buffer[..length as usize]));
    let started = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    Some((path.canonicalize().ok()?, started))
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
