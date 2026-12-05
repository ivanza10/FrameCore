use crate::{diagnostics, elevation, memory_check, watch};
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{ERROR_ALREADY_EXISTS, GetLastError, WAIT_OBJECT_0},
    Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
    System::Threading::{
        CreateEventW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, OpenProcess,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, SYNCHRONIZATION_SYNCHRONIZE,
        SetEvent, WaitForMultipleObjects, WaitForSingleObject,
    },
};

const ARGUMENT: &str = "--framecore-ram-helper";
pub const COOLDOWN: Duration = Duration::from_secs(300);

struct Events {
    request: OwnedHandle,
    ready: OwnedHandle,
    reply: OwnedHandle,
    success: OwnedHandle,
    denied: OwnedHandle,
    small: OwnedHandle,
    stop: OwnedHandle,
}

impl Events {
    fn open(prefix: &str, create: bool) -> io::Result<Self> {
        let handle = |suffix: &str, manual: bool| -> io::Result<OwnedHandle> {
            let name: Vec<_> = format!("{prefix}.{suffix}")
                .encode_utf16()
                .chain([0])
                .collect();
            let raw = if create {
                unsafe { CreateEventW(ptr::null(), i32::from(manual), 0, name.as_ptr()) }
            } else {
                unsafe {
                    OpenEventW(
                        EVENT_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE,
                        0,
                        name.as_ptr(),
                    )
                }
            };
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            let existing = create && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
            let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
            if existing {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "Событие помощника уже существует.",
                ));
            }
            Ok(handle)
        };
        Ok(Self {
            request: handle("request", false)?,
            ready: handle("ready", true)?,
            reply: handle("reply", false)?,
            success: handle("ok", false)?,
            denied: handle("denied", false)?,
            small: handle("small", false)?,
            stop: handle("stop", true)?,
        })
    }
}

fn signal(event: &OwnedHandle) -> io::Result<()> {
    if unsafe { SetEvent(event.as_raw_handle()) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn signaled(event: &OwnedHandle) -> bool {
    unsafe { WaitForSingleObject(event.as_raw_handle(), 0) == WAIT_OBJECT_0 }
}

pub struct Helper {
    events: Events,
    exit: Receiver<io::Result<()>>,
    previous: Option<(Instant, Option<u64>, Option<i64>)>,
}

impl Helper {
    pub fn start() -> io::Result<Self> {
        let pid = std::process::id();
        let mut bytes = [0; 16];
        if unsafe {
            BCryptGenRandom(
                ptr::null_mut(),
                bytes.as_mut_ptr(),
                bytes.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        } < 0
        {
            return Err(io::Error::other(
                "Не удалось создать канал для помощника RAM.",
            ));
        }
        let nonce = bytes
            .iter()
            .fold(String::with_capacity(32), |mut text, value| {
                use std::fmt::Write;
                let _ = write!(text, "{value:02x}");
                text
            });
        let events = Events::open(&prefix(pid, &nonce), true)?;
        let (sender, exit) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(elevation::request_fixed(&format!(
                "{ARGUMENT} {pid} {nonce}"
            )));
        });
        Ok(Self {
            events,
            exit,
            previous: None,
        })
    }

    pub fn ready(&self) -> bool {
        signaled(&self.events.ready)
    }

    pub fn stopped(&self) -> Option<io::Result<()>> {
        match self.exit.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Disconnected) => {
                Some(Err(io::Error::other("Помощник RAM завершился.")))
            }
            Err(TryRecvError::Empty) => None,
        }
    }

    pub fn request(&mut self) -> io::Result<()> {
        if self.previous.is_some() {
            return Err(io::Error::other("Предыдущая очистка ещё выполняется."));
        }
        let before = diagnostics::memory().map(|value| value.available_bytes);
        signal(&self.events.request)?;
        self.previous = Some((Instant::now(), before, diagnostics::qpc().ok()));
        Ok(())
    }

    pub fn result(&mut self) -> Option<Result<memory_check::StandbyTrim, String>> {
        let (started, before, qpc) = self.previous?;
        if signaled(&self.events.reply) {
            self.previous = None;
            if signaled(&self.events.denied) {
                return Some(Err("Windows отказала в очистке кэша.".into()));
            }
            if signaled(&self.events.small) {
                return Some(Err(
                    "Очистка пропущена: кэша мало либо его размер не подтверждён.".into(),
                ));
            }
            if !signaled(&self.events.success) {
                return Some(Err(
                    "Помощник пропустил очистку: давление памяти или объём кэша изменились.".into(),
                ));
            }
            return Some(Ok(memory_check::StandbyTrim {
                available_before_bytes: before,
                available_after_bytes: diagnostics::memory().map(|value| value.available_bytes),
                before_qpc: qpc,
                after_qpc: diagnostics::qpc().ok(),
            }));
        }
        if started.elapsed() > Duration::from_secs(15) {
            self.previous = None;
            return Some(Err("Помощник RAM не ответил вовремя.".into()));
        }
        None
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = signal(&self.events.stop);
    }
}

fn prefix(pid: u32, nonce: &str) -> String {
    format!(r"Local\FrameCore.Ram.{pid}.{nonce}")
}

pub fn try_run() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next()?.as_os_str() != ARGUMENT {
        return None;
    }
    let pid = args
        .next()
        .and_then(|value| value.to_str()?.parse::<u32>().ok());
    let nonce = args.next();
    if let (Some(pid), Some(nonce), None) = (
        pid,
        nonce.as_deref().and_then(|value| value.to_str()),
        args.next(),
    ) && nonce.len() == 32
        && nonce.bytes().all(|value| value.is_ascii_hexdigit())
    {
        return Some(i32::from(run(pid, nonce).is_err()));
    }
    Some(1)
}

fn run(pid: u32, nonce: &str) -> io::Result<()> {
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let parent = unsafe { OwnedHandle::from_raw_handle(raw) };
    let (parent_image, _) =
        watch::identity_from_handle(parent.as_raw_handle(), &mut vec![0; 32_768])?;
    if parent_image != std::env::current_exe()?.canonicalize()? || !memory_check::can_trim_standby()
    {
        return Err(io::Error::other(
            "Не удалось подтвердить родительский процесс или права.",
        ));
    }
    let channel = Events::open(&prefix(pid, nonce), false)?;
    signal(&channel.ready)?;
    let waits = [
        parent.as_raw_handle(),
        channel.stop.as_raw_handle(),
        channel.request.as_raw_handle(),
    ];
    let mut last_attempt: Option<Instant> = None;
    loop {
        if unsafe { WaitForMultipleObjects(waits.len() as u32, waits.as_ptr(), 0, INFINITE) }
            != WAIT_OBJECT_0 + 2
        {
            return Ok(());
        }
        let elapsed = last_attempt.is_none_or(|attempt| attempt.elapsed() >= COOLDOWN);
        if elapsed && memory_check::windows_low_memory() == Some(true) {
            if memory_check::standby_eligible() != Some(true) {
                signal(&channel.small)?;
            } else {
                last_attempt = Some(Instant::now());
                signal(if memory_check::trim_low_priority_standby().is_ok() {
                    &channel.success
                } else {
                    &channel.denied
                })?;
            }
        }
        signal(&channel.reply)?;
    }
}
