use crate::{
    catalog::data_dir,
    power_trial::{Recovery, is_razer_cortex_plan, recovery},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    ptr,
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, LocalFree},
        System::Power::{
            GetSystemPowerStatus, PowerGetActiveScheme, PowerReadFriendlyName,
            PowerSetActiveScheme, SYSTEM_POWER_STATUS,
        },
    },
    core::GUID,
};

pub(crate) const HIGH_PERFORMANCE: u128 = 0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c;
const STATE_VERSION: u8 = 1;

#[derive(Clone, Copy, Serialize, Deserialize)]
struct SavedPlan {
    version: u8,
    original: u128,
    applied: u128,
}

enum PlanChange {
    Applied { original_name: String },
    AlreadyActive,
    PreserveCortex,
}

pub struct Booster {
    _lock: File,
    dir: PathBuf,
    pending: Option<SavedPlan>,
    notice: Option<(String, bool)>,
}

impl Booster {
    pub fn open() -> io::Result<Self> {
        let dir = data_dir()?;
        fs::create_dir_all(&dir)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("booster.lock"))?;
        lock.try_lock().map_err(|err| {
            io::Error::other(format!(
                "Не удалось получить доступ к Booster. Проверьте другие окна FrameCore. {err}"
            ))
        })?;
        let pending: Option<SavedPlan> = match File::open(state_path(&dir)) {
            Ok(file) => Some(serde_json::from_reader(file)?),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(err),
        };
        if pending
            .is_some_and(|plan| plan.version != STATE_VERSION || plan.applied != HIGH_PERFORMANCE)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Обнаружена неподдерживаемая запись восстановления Booster.",
            ));
        }
        let mut booster = Self {
            _lock: lock,
            dir,
            pending,
            notice: None,
        };
        if booster.pending.is_some() {
            booster.restore();
        }
        Ok(booster)
    }

    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn applied_now(&self) -> bool {
        self.pending.is_some() && active_scheme().is_ok_and(|active| active == HIGH_PERFORMANCE)
    }

    pub fn notice(&self) -> Option<(&str, bool)> {
        self.notice
            .as_ref()
            .map(|(message, error)| (message.as_str(), *error))
    }

    pub fn start(&mut self, game: &str) -> bool {
        let (message, failed) = match self.apply() {
            Ok(PlanChange::Applied { original_name }) => (
                format!(
                    "Сеанс «{game}». Схема Windows изменена с «{original_name}» на «Высокая производительность»."
                ),
                false,
            ),
            Ok(PlanChange::AlreadyActive) => (
                "Схема высокой производительности уже активна. FrameCore ничего не менял.".into(),
                false,
            ),
            Ok(PlanChange::PreserveCortex) => (
                "Схема Razer Cortex Power Plan сохранена. FrameCore оставил её активной.".into(),
                false,
            ),
            Err(err) => (format!("Не удалось включить Booster: {err}"), true),
        };
        self.record(message, failed);
        !failed && self.pending.is_some()
    }

    pub fn restore(&mut self) {
        let Some(plan) = self.pending else { return };
        let result = (|| {
            let message = match recovery(active_scheme()?, plan.original, plan.applied) {
                Recovery::Restore => {
                    set_scheme(plan.original)?;
                    if active_scheme()? != plan.original {
                        return Err(io::Error::other("Windows не подтвердила возврат схемы."));
                    }
                    "Исходная схема питания восстановлена."
                }
                Recovery::AlreadyRestored => "Исходная схема питания уже активна.",
                Recovery::PreserveCurrent => "Выбранная вне FrameCore схема сохранена.",
            };
            self.clear_journal()?;
            Ok(message)
        })();
        match result {
            Ok(message) => self.record(message.into(), false),
            Err(err) => self.record(
                format!("Windows не подтвердила возврат прежней схемы питания. Можно повторить попытку. {err}"),
                true,
            ),
        }
    }

    fn apply(&mut self) -> io::Result<PlanChange> {
        if self.pending.is_some() {
            return Err(io::Error::other(
                "Сначала завершите восстановление предыдущей схемы.",
            ));
        }
        let original = active_scheme()?;
        let original_name = scheme_name(original).map_err(|error| {
            io::Error::other(format!(
                "Не удалось прочитать название активной схемы. {error}"
            ))
        })?;
        if is_razer_cortex_plan(&original_name) {
            return Ok(PlanChange::PreserveCortex);
        }
        if !ac_powered() {
            return Err(io::Error::other(
                "Подключите компьютер к сети, чтобы включить Booster.",
            ));
        }
        if original == HIGH_PERFORMANCE {
            return Ok(PlanChange::AlreadyActive);
        }
        scheme_name(HIGH_PERFORMANCE).map_err(|err| {
            io::Error::other(format!(
                "Схема «Высокая производительность» недоступна на этом ПК. {err}"
            ))
        })?;
        let plan = SavedPlan {
            version: STATE_VERSION,
            original,
            applied: HIGH_PERFORMANCE,
        };
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        serde_json::to_writer(file.as_file_mut(), &plan)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(state_path(&self.dir))?;
        self.pending = Some(plan);

        // A change elsewhere between preview and apply should take precedence.
        match active_scheme() {
            Ok(current) if current == original => {}
            other => {
                self.clear_journal()?;
                return Err(other.err().unwrap_or_else(|| {
                    io::Error::other("Схема питания изменилась во время подготовки.")
                }));
            }
        }
        let result = (|| {
            set_scheme(plan.applied)?;
            if active_scheme()? != plan.applied {
                return Err(io::Error::other("Windows не подтвердила смену схемы."));
            }
            Ok(PlanChange::Applied { original_name })
        })();
        if result.is_err() {
            self.restore();
        }
        result
    }

    fn clear_journal(&mut self) -> io::Result<()> {
        match fs::remove_file(state_path(&self.dir)) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        self.pending = None;
        Ok(())
    }

    fn record(&mut self, message: String, error: bool) {
        let erased_newlines = message.replace(['\n', '\r'], " ");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        let saved = OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.dir.join("booster.log"))
            .and_then(|mut file| writeln!(file, "{timestamp}\t{erased_newlines}"));
        let message = if saved.is_ok() {
            message
        } else {
            format!("{message} Не удалось дополнить журнал действий.")
        };
        self.notice = Some((message, error || saved.is_err()));
    }
}

impl Drop for Booster {
    fn drop(&mut self) {
        self.restore();
    }
}

fn state_path(dir: &Path) -> PathBuf {
    dir.join("power-session.json")
}

fn guid_to_u128(guid: GUID) -> u128 {
    (u128::from(guid.data1) << 96)
        | (u128::from(guid.data2) << 80)
        | (u128::from(guid.data3) << 64)
        | u128::from(u64::from_be_bytes(guid.data4))
}

pub(crate) fn active_scheme() -> io::Result<u128> {
    let mut scheme = ptr::null_mut();
    // PowerGetActiveScheme allocates the GUID using the local allocator.
    let status = unsafe { PowerGetActiveScheme(ptr::null_mut(), &mut scheme) };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    if scheme.is_null() {
        return Err(io::Error::other(
            "Windows вернула пустой идентификатор схемы.",
        ));
    }
    let guid = unsafe { *scheme };
    unsafe { LocalFree(scheme.cast()) };
    Ok(guid_to_u128(guid))
}

pub(crate) fn set_scheme(scheme: u128) -> io::Result<()> {
    // The GUID refers to an existing scheme. This call does not create or edit a scheme.
    let status = unsafe { PowerSetActiveScheme(ptr::null_mut(), &GUID::from_u128(scheme)) };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

fn scheme_name(id: u128) -> io::Result<String> {
    let guid = GUID::from_u128(id);
    let mut bytes = 0;
    // Query the size of the scheme name in bytes on the local system.
    let status = unsafe {
        PowerReadFriendlyName(
            ptr::null_mut(),
            &guid,
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
            &mut bytes,
        )
    };
    if status != 0 && status != ERROR_INSUFFICIENT_BUFFER {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let mut text = vec![0u16; (bytes as usize).div_ceil(2)];
    // The UTF-16 buffer is aligned and at least as large as the byte count requested above.
    let status = unsafe {
        PowerReadFriendlyName(
            ptr::null_mut(),
            &guid,
            ptr::null(),
            ptr::null(),
            text.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let end = text.iter().position(|&n| n == 0).unwrap_or(text.len());
    Ok(String::from_utf16_lossy(&text[..end]))
}

pub fn ac_powered() -> bool {
    let mut power = SYSTEM_POWER_STATUS::default();
    // Windows fills the power-status structure, including whether AC is connected.
    (unsafe { GetSystemPowerStatus(&mut power) } != 0) && power.ACLineStatus == 1
}

pub fn current_plan_name() -> io::Result<String> {
    scheme_name(active_scheme()?)
}
