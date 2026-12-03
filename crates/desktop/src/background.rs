use std::{
    env,
    ffi::{OsStr, OsString},
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr, thread,
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError, SetLastError, WAIT_OBJECT_0},
        System::Threading::{CreateEventW, CreateMutexW, INFINITE, SetEvent, WaitForSingleObject},
    },
    w,
};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE},
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "FrameCore";
const SETTINGS_KEY: &str = r"Software\FrameCore";
const WINDOW_BEHAVIOR: &str = "WindowBehavior";
const MINIMIZE_TO_TRAY: u32 = 1;
const CLOSE_TO_TRAY: u32 = 2;
pub const START_IN_TRAY: &str = "--tray";

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WindowBehavior {
    pub minimize_to_tray: bool,
    pub close_to_tray: bool,
}

impl Default for WindowBehavior {
    fn default() -> Self {
        Self {
            minimize_to_tray: false,
            close_to_tray: true,
        }
    }
}

impl WindowBehavior {
    pub fn load() -> io::Result<Self> {
        let value = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(SETTINGS_KEY, KEY_READ)
            .and_then(|key| key.get_value::<u32, _>(WINDOW_BEHAVIOR));
        match value {
            Ok(value) => Ok(Self {
                minimize_to_tray: value & MINIMIZE_TO_TRAY != 0,
                close_to_tray: value & CLOSE_TO_TRAY != 0,
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    pub fn save(self) -> io::Result<()> {
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey_with_flags(SETTINGS_KEY, KEY_SET_VALUE)?;
        let value = u32::from(self.minimize_to_tray) * MINIMIZE_TO_TRAY
            + u32::from(self.close_to_tray) * CLOSE_TO_TRAY;
        key.set_value(WINDOW_BEHAVIOR, &value)
    }
}

pub struct Instance {
    _mutex: OwnedHandle,
    activation: OwnedHandle,
}

impl Instance {
    pub fn acquire(open_existing: bool) -> io::Result<Option<Self>> {
        // Use the current desktop session's namespace and the caller's default DACL.
        let activation = unsafe { CreateEventW(ptr::null(), 0, 0, w!(r"Local\FrameCore.Open.v1")) };
        if activation.is_null() {
            return Err(io::Error::last_os_error());
        }
        let activation = unsafe { OwnedHandle::from_raw_handle(activation) };
        let mutex = unsafe {
            SetLastError(0);
            CreateMutexW(ptr::null(), 0, w!(r"Local\FrameCore.Instance.v1"))
        };
        let status = unsafe { GetLastError() };
        if mutex.is_null() {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let mutex = unsafe { OwnedHandle::from_raw_handle(mutex) };
        if status == ERROR_ALREADY_EXISTS {
            if open_existing && unsafe { SetEvent(activation.as_raw_handle()) } == 0 {
                return Err(io::Error::last_os_error());
            }
            return Ok(None);
        }
        Ok(Some(Self {
            _mutex: mutex,
            activation,
        }))
    }

    pub fn listen(&self, mut open: impl FnMut() -> bool + Send + 'static) -> io::Result<()> {
        let handle = self.activation.try_clone()?;
        thread::Builder::new()
            .name("framecore-activation".into())
            .spawn(move || {
                // The owned auto-reset event blocks while no activation is pending.
                while unsafe { WaitForSingleObject(handle.as_raw_handle(), INFINITE) }
                    == WAIT_OBJECT_0
                {
                    if !open() {
                        break;
                    }
                }
            })?;
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Startup {
    Disabled,
    ThisCopy,
    OtherCopy,
}

pub fn startup() -> io::Result<Startup> {
    let root = RegKey::predef(HKEY_CURRENT_USER);
    let command = root
        .open_subkey_with_flags(RUN_KEY, KEY_READ)
        .and_then(|key| key.get_value::<OsString, _>(RUN_VALUE));
    match command {
        Ok(value) if value == startup_command()? => Ok(Startup::ThisCopy),
        Ok(_) => Ok(Startup::OtherCopy),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Startup::Disabled),
        Err(err) => Err(err),
    }
}

pub fn change_startup(enable: bool) -> io::Result<()> {
    let root = RegKey::predef(HKEY_CURRENT_USER);
    if enable {
        let (key, _) = root.create_subkey_with_flags(RUN_KEY, KEY_SET_VALUE)?;
        key.set_value(RUN_VALUE, &startup_command()?)
    } else {
        match root
            .open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE)
            .and_then(|key| key.delete_value(RUN_VALUE))
        {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }
}

fn startup_command() -> io::Result<OsString> {
    let exe = env::current_exe()?;
    let command = quoted_command(exe.as_os_str());
    if command.encode_wide().count() > 260 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Путь к FrameCore слишком длинный для автозапуска Windows.",
        ));
    }
    Ok(command)
}

fn quoted_command(exe: &OsStr) -> OsString {
    let mut command = OsString::from("\"");
    command.push(exe);
    command.push("\" ");
    command.push(START_IN_TRAY);
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_command_quotes_the_executable_path_and_requests_the_tray() {
        assert_eq!(
            quoted_command(OsStr::new(r"D:\Мои программы\FrameCore.exe")),
            OsString::from(r#""D:\Мои программы\FrameCore.exe" --tray"#),
        );
    }
}
