use std::{
    io,
    mem::size_of,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
};
use windows_sys::{
    Win32::{
        Foundation::WAIT_OBJECT_0,
        System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject},
        UI::{
            Shell::{
                SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
            },
            WindowsAndMessaging::SW_HIDE,
        },
    },
    w,
};

#[derive(Clone, Copy)]
pub enum Action {
    Trim,
    HagsOn,
    HagsRestore,
    MpoOff,
    MpoRestore,
}

impl Action {
    const ALL: [Self; 5] = [
        Self::Trim,
        Self::HagsOn,
        Self::HagsRestore,
        Self::MpoOff,
        Self::MpoRestore,
    ];

    pub fn from_arguments() -> Option<Self> {
        let mut args = std::env::args_os().skip(1);
        let argument = args.next()?;
        if args.next().is_some() {
            return None;
        }
        Self::ALL
            .into_iter()
            .find(|action| argument == action.argument())
    }

    fn argument(self) -> &'static str {
        match self {
            Self::Trim => "--framecore-standby-once",
            Self::HagsOn => "--framecore-hags-on",
            Self::HagsRestore => "--framecore-hags-restore",
            Self::MpoOff => "--framecore-mpo-off",
            Self::MpoRestore => "--framecore-mpo-restore",
        }
    }

    pub fn execute(self) -> u32 {
        if matches!(self, Self::Trim) {
            return u32::from(crate::memory_check::trim_low_priority_standby().is_err());
        }
        let result = crate::windows_tuning::execute_machine(self);
        result.map_or_else(|error| error.raw_os_error().unwrap_or(1) as u32, |()| 0)
    }
}

pub fn request(action: Action) -> io::Result<()> {
    request_fixed(action.argument())
}

pub(crate) fn request_fixed(parameters: &str) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let exe: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let argument: Vec<u16> = parameters.encode_utf16().chain([0]).collect();
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: exe.as_ptr(),
        lpParameters: argument.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    if unsafe { ShellExecuteExW(&mut launch) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if launch.hProcess.is_null() {
        return Err(io::Error::other("Windows не вернула процесс помощника."));
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(launch.hProcess) };
    if unsafe { WaitForSingleObject(handle.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
        return Err(io::Error::last_os_error());
    }
    let mut code = 1;
    if unsafe { GetExitCodeProcess(handle.as_raw_handle(), &mut code) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}
