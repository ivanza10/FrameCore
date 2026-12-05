use crate::{
    catalog,
    genres::{self, Genre},
    power_options, priority,
    processor_sets::{self, Cores},
    watch,
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::PathBuf,
};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_PARAMETER, HANDLE},
    System::{
        Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState},
        Threading::{
            ABOVE_NORMAL_PRIORITY_CLASS, GetPriorityClass, GetProcessInformation,
            HIGH_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, OpenProcess,
            PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            PROCESS_POWER_THROTTLING_STATE, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SET_INFORMATION, ProcessPowerThrottling, SetPriorityClass,
            SetProcessInformation,
        },
    },
    UI::WindowsAndMessaging::{SPI_GETMOUSE, SPI_SETMOUSE, SPIF_SENDCHANGE, SystemParametersInfoW},
};

const PREF: &str = "game-runtime.json";
const RECOVERY: &str = "game-runtime-recovery.json";
const OVERLAY_RECOVERY: &str = "game-overlay-recovery.json";
const MOUSE_RECOVERY: &str = "game-pointer-recovery.json";
const OVERRIDES: &str = "game-runtime-overrides.json";
const SPEED: u32 = PROCESS_POWER_THROTTLING_EXECUTION_SPEED;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum Priority {
    #[default]
    Unchanged,
    AboveNormal,
    High,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Policy {
    pub keep_awake: bool,
    pub priority: Priority,
    pub unrestricted_speed: bool,
    #[serde(default)]
    pub cores: Cores,
    #[serde(default)]
    pub laptop_performance: bool,
    #[serde(default)]
    pub shooter_pointer: bool,
    #[serde(default)]
    pub competitive_priority: bool,
    #[serde(default)]
    pub world_ram_only: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct GameOverride {
    pub executable: PathBuf,
    pub genre: Option<Genre>,
    pub policy: Option<Policy>,
}

impl Policy {
    pub const COMPETITIVE: Self = Self {
        competitive_priority: true,
        ..Self::RECOMMENDED
    };
    pub const LAPTOP: Self = Self {
        laptop_performance: true,
        ..Self::RECOMMENDED
    };
    pub const RECOMMENDED: Self = Self {
        keep_awake: true,
        priority: Priority::AboveNormal,
        unrestricted_speed: true,
        cores: Cores::All,
        laptop_performance: false,
        shooter_pointer: false,
        competitive_priority: false,
        world_ram_only: false,
    };
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub policy: Policy,
    pub awake: bool,
    pub priority_changed: bool,
    pub unrestricted_speed: bool,
    pub cpu_sets: bool,
    pub laptop_performance: bool,
    pub recovery_pending: bool,
    pub shooter_pointer: bool,
    pub overrides: Vec<GameOverride>,
    pub notice: Option<String>,
}

impl Status {
    pub fn changed(&self) -> bool {
        self.awake
            || self.priority_changed
            || self.unrestricted_speed
            || self.cpu_sets
            || self.laptop_performance
            || self.shooter_pointer
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
struct Speed {
    control: u32,
    state: u32,
}

#[derive(Clone, Deserialize, Serialize)]
struct Change {
    pid: u32,
    started: u64,
    image: PathBuf,
    priority: Option<(u32, u32)>,
    speed: Option<(Speed, Speed)>,
    #[serde(default)]
    cpu_sets: Option<Vec<u32>>,
}

pub struct Runtime {
    dir: PathBuf,
    change: Option<Change>,
    overlay_original: Option<u128>,
    pointer_original: Option<[i32; 3]>,
    game: Option<(u32, u64)>,
    status: Status,
}

impl Runtime {
    pub fn open() -> io::Result<Self> {
        let dir = catalog::data_dir()?;
        fs::create_dir_all(&dir)?;
        let policy = priority::load(&dir.join(PREF))?;
        let change = priority::load(&dir.join(RECOVERY))?;
        let overrides = priority::load(&dir.join(OVERRIDES))?;
        let mut runtime = Self {
            overlay_original: priority::load(&dir.join(OVERLAY_RECOVERY))?,
            pointer_original: priority::load(&dir.join(MOUSE_RECOVERY))?,
            dir,
            change,
            game: None,
            status: Status {
                policy,
                overrides,
                ..Status::default()
            },
        };
        runtime.sync(None);
        Ok(runtime)
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn set_policy(&mut self, policy: Policy) -> io::Result<()> {
        priority::store(&self.dir, PREF, &policy)?;
        self.sync(None);
        self.status.policy = policy;
        Ok(())
    }

    pub fn set_override(&mut self, mut rule: GameOverride) -> io::Result<()> {
        rule.executable = rule.executable.canonicalize()?;
        let mut rules = self.status.overrides.clone();
        rules.retain(|entry| entry.executable != rule.executable);
        if rule.genre.is_some() || rule.policy.is_some() {
            rules.push(rule);
        }
        priority::store(&self.dir, OVERRIDES, &rules)?;
        self.sync(None);
        self.status.overrides = rules;
        Ok(())
    }

    pub fn settings_for(&self, image: &std::path::Path) -> (Policy, Genre) {
        let rule = self
            .status
            .overrides
            .iter()
            .find(|rule| rule.executable == image);
        let policy = rule
            .and_then(|rule| rule.policy)
            .unwrap_or(self.status.policy);
        let genre = rule
            .and_then(|rule| rule.genre)
            .unwrap_or_else(|| genres::detect(image));
        (policy, genre)
    }

    pub fn sync(&mut self, game: Option<&watch::Session>) {
        let id = game.map(|game| (game.pid, game.started));
        if id == self.game
            && (self.game.is_some()
                || self.change.is_none()
                    && self.overlay_original.is_none()
                    && self.pointer_original.is_none()
                    && !self.status.awake)
        {
            return;
        }
        let result = self.switch(game);
        self.status.recovery_pending = (self.change.is_some()
            || self.overlay_original.is_some()
            || self.pointer_original.is_some())
            && self.game.is_none();
        if let Err(error) = result {
            self.status.notice = Some(error.to_string());
        }
    }

    fn switch(&mut self, game: Option<&watch::Session>) -> io::Result<()> {
        self.status.notice = None;
        self.game = None;
        self.status.priority_changed = false;
        self.status.unrestricted_speed = false;
        self.status.cpu_sets = false;
        self.status.laptop_performance = false;
        self.status.shooter_pointer = false;
        let mut errors = crate::recovery::Errors::default();
        errors.attempt("Сон и экран", || {
            if self.status.awake {
                keep_awake(false)?;
                self.status.awake = false;
            }
            Ok(())
        });
        errors.attempt("Процесс игры", || {
            if let Some(mut pending) = self.change.clone() {
                let result = restore(&mut pending);
                let remaining = (pending.priority.is_some()
                    || pending.speed.is_some()
                    || pending.cpu_sets.is_some())
                .then_some(pending);
                self.record(remaining)?;
                result?;
            }
            Ok(())
        });
        errors.attempt("Возврат питания", || {
            if let Some(original) = self.overlay_original {
                if power_options::overlay()? == power_options::BEST_PERFORMANCE {
                    power_options::set_overlay(original)?;
                    if power_options::overlay()? != original {
                        return Err(io::Error::other(
                            "Windows не подтвердила возврат режима питания.",
                        ));
                    }
                }
                priority::store(&self.dir, OVERLAY_RECOVERY, &None::<u128>)?;
                self.overlay_original = None;
            }
            Ok(())
        });
        errors.attempt("Возврат указателя", || {
            if let Some(original) = self.pointer_original {
                if pointer_settings()? == [0, 0, 0] {
                    set_pointer(original)?;
                    if pointer_settings()? != original {
                        return Err(io::Error::other(
                            "Windows не подтвердила возврат ускорения указателя.",
                        ));
                    }
                }
                priority::store(&self.dir, MOUSE_RECOVERY, &None::<[i32; 3]>)?;
                self.pointer_original = None;
            }
            Ok(())
        });
        let Some(game) = game else {
            return errors.finish();
        };
        self.game = Some((game.pid, game.started));
        let (mut policy, genre) = self.settings_for(&game.executable);
        if policy.competitive_priority && genre.competitive() {
            policy.priority = Priority::High;
        }
        errors.attempt("Указатель", || {
            if self.pointer_original.is_none() && policy.shooter_pointer && genre == Genre::Shooter
            {
                let original = pointer_settings()?;
                if original[2] != 0 {
                    priority::store(&self.dir, MOUSE_RECOVERY, &Some(original))?;
                    self.pointer_original = Some(original);
                    set_pointer([0, 0, 0])?;
                    self.status.shooter_pointer = pointer_settings()? == [0, 0, 0];
                }
            }
            Ok(())
        });
        errors.attempt("Сон и экран", || {
            if policy.keep_awake {
                keep_awake(true)?;
                self.status.awake = true;
            }
            Ok(())
        });
        errors.attempt("Питание ноутбука", || {
            if self.overlay_original.is_none()
                && policy.laptop_performance
                && power_options::laptop()
                && crate::booster::ac_powered()
            {
                let original = power_options::overlay()?;
                if original != power_options::BEST_PERFORMANCE {
                    priority::store(&self.dir, OVERLAY_RECOVERY, &Some(original))?;
                    self.overlay_original = Some(original);
                    power_options::set_overlay(power_options::BEST_PERFORMANCE)?;
                    self.status.laptop_performance =
                        power_options::overlay()? == power_options::BEST_PERFORMANCE;
                }
            }
            Ok(())
        });
        errors.attempt(
            "Настройки игрового процесса",
            || {
                if self.change.is_some() {
                    return Err(io::Error::other(
                        "Есть незавершённое восстановление процесса.",
                    ));
                }
                let selected_cores = processor_sets::ids(policy.cores);
                if policy.priority == Priority::Unchanged
                    && !policy.unrestricted_speed
                    && selected_cores.is_none()
                {
                    return Ok(());
                }
                let handle = open(game.pid)?;
                let process = handle.as_raw_handle();
                let (image, started) = watch::identity_from_handle(process, &mut vec![0; 32_768])?;
                if image != game.executable
                    || started != game.started
                    || crate::background_actions::foreground_pid() != game.pid
                {
                    return Ok(());
                }
                let target = match policy.priority {
                    Priority::Unchanged => None,
                    Priority::AboveNormal => Some(ABOVE_NORMAL_PRIORITY_CLASS),
                    Priority::High => Some(HIGH_PRIORITY_CLASS),
                };
                let mut change = Change {
                    pid: game.pid,
                    started,
                    image,
                    priority: None,
                    speed: None,
                    cpu_sets: None,
                };
                let mut process_errors = crate::recovery::Errors::default();
                if let Some(target) = target {
                    process_errors.attempt("Приоритет", || {
                        let current = get_priority(process)?;
                        if current == NORMAL_PRIORITY_CLASS && current != target {
                            change.priority = Some((current, target));
                            self.record(Some(change.clone()))?;
                            if get_priority(process)? == current {
                                set_priority(process, target)?;
                                verify(get_priority(process)? == target)?;
                                self.status.priority_changed = true;
                            }
                        }
                        Ok(())
                    });
                }
                if policy.unrestricted_speed {
                    process_errors.attempt("Ограничение скорости", || {
                        let current = get_speed(process)?;
                        let target = Speed {
                            control: current.control | SPEED,
                            state: current.state & !SPEED,
                        };
                        if current != target {
                            change.speed = Some((current, target));
                            self.record(Some(change.clone()))?;
                            if get_speed(process)? == current {
                                set_speed(process, target)?;
                                verify(get_speed(process)? == target)?;
                                self.status.unrestricted_speed = true;
                            }
                        }
                        Ok(())
                    });
                }
                if let Some(ids) = selected_cores {
                    process_errors.attempt("Выбор ядер", || {
                        if processor_sets::get(process)?.is_empty() {
                            change.cpu_sets = Some(ids.to_vec());
                            self.record(Some(change.clone()))?;
                            if processor_sets::get(process)?.is_empty() {
                                processor_sets::set(process, ids)?;
                                verify(processor_sets::get(process)? == ids)?;
                                self.status.cpu_sets = true;
                            }
                        }
                        Ok(())
                    });
                }
                process_errors.finish()
            },
        );
        errors.finish()
    }

    pub fn follows(&self, game: &watch::Session) -> bool {
        self.game == Some((game.pid, game.started))
    }

    fn record(&mut self, change: Option<Change>) -> io::Result<()> {
        priority::store(&self.dir, RECOVERY, &change)?;
        self.change = change;
        Ok(())
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.sync(None);
    }
}

fn open(pid: u32) -> io::Result<OwnedHandle> {
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION,
            0,
            pid,
        )
    };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn restore(change: &mut Change) -> io::Result<()> {
    let clear = |change: &mut Change| {
        change.priority = None;
        change.speed = None;
        change.cpu_sets = None;
        Ok(())
    };
    let handle = match open(change.pid) {
        Ok(handle) => handle,
        Err(error) if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => {
            return clear(change);
        }
        Err(error) => return Err(error),
    };
    let process = handle.as_raw_handle();
    let (image, started) = watch::identity_from_handle(process, &mut vec![0; 32_768])?;
    if started != change.started || image != change.image {
        return clear(change);
    }
    let mut errors = crate::recovery::Errors::default();
    errors.attempt("Возврат приоритета", || {
        if let Some((original, applied)) = change.priority
            && get_priority(process)? == applied
        {
            set_priority(process, original)?;
            verify(get_priority(process)? == original)?;
        }
        change.priority = None;
        Ok(())
    });
    errors.attempt(
        "Возврат ограничения скорости",
        || {
            if let Some((original, applied)) = change.speed
                && get_speed(process)? == applied
            {
                set_speed(process, original)?;
                verify(get_speed(process)? == original)?;
            }
            change.speed = None;
            Ok(())
        },
    );
    errors.attempt("Возврат набора ядер", || {
        if let Some(ids) = &change.cpu_sets
            && processor_sets::get(process)? == *ids
        {
            processor_sets::set(process, &[])?;
            verify(processor_sets::get(process)?.is_empty())?;
        }
        change.cpu_sets = None;
        Ok(())
    });
    errors.finish()
}

fn verify(confirmed: bool) -> io::Result<()> {
    if confirmed {
        Ok(())
    } else {
        Err(io::Error::other("Windows не подтвердила изменение."))
    }
}

fn get_priority(process: HANDLE) -> io::Result<u32> {
    let value = unsafe { GetPriorityClass(process) };
    if value == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(value)
    }
}

fn set_priority(process: HANDLE, value: u32) -> io::Result<()> {
    if unsafe { SetPriorityClass(process, value) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn get_speed(process: HANDLE) -> io::Result<Speed> {
    let mut value = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ..Default::default()
    };
    if unsafe {
        GetProcessInformation(
            process,
            ProcessPowerThrottling,
            (&mut value as *mut PROCESS_POWER_THROTTLING_STATE).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(Speed {
        control: value.ControlMask,
        state: value.StateMask,
    })
}

fn set_speed(process: HANDLE, speed: Speed) -> io::Result<()> {
    let value = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: speed.control,
        StateMask: speed.state,
    };
    if unsafe {
        SetProcessInformation(
            process,
            ProcessPowerThrottling,
            (&value as *const PROCESS_POWER_THROTTLING_STATE).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn keep_awake(on: bool) -> io::Result<()> {
    let flags = ES_CONTINUOUS
        | if on {
            ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
        } else {
            0
        };
    if unsafe { SetThreadExecutionState(flags) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn pointer_settings() -> io::Result<[i32; 3]> {
    let mut values = [0; 3];
    if unsafe { SystemParametersInfoW(SPI_GETMOUSE, 0, values.as_mut_ptr().cast(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(values)
}

fn set_pointer(mut values: [i32; 3]) -> io::Result<()> {
    if unsafe {
        SystemParametersInfoW(SPI_SETMOUSE, 0, values.as_mut_ptr().cast(), SPIF_SENDCHANGE)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
