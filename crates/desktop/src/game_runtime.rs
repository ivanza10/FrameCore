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
    Foundation::{ERROR_INVALID_PARAMETER, HANDLE, WAIT_OBJECT_0},
    System::{
        Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState},
        Threading::{
            ABOVE_NORMAL_PRIORITY_CLASS, GetPriorityClass, GetProcessInformation,
            HIGH_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, OpenProcess,
            PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            PROCESS_POWER_THROTTLING_STATE, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SET_INFORMATION, PROCESS_SYNCHRONIZE, ProcessPowerThrottling, SetPriorityClass,
            SetProcessInformation, WaitForSingleObject,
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
    pub fn actions(&self) -> impl Iterator<Item = &'static str> {
        [
            (self.awake, "Сон ПК и отключение экрана приостановлены"),
            (self.priority_changed, "Приоритет игры повышен"),
            (
                self.unrestricted_speed,
                "Ограничение скорости процесса игры снято",
            ),
            (
                self.shooter_pointer,
                "Ускорение указателя Windows отключено для шутера",
            ),
            (self.cpu_sets, "Применён выбранный набор ядер CPU"),
            (
                self.laptop_performance,
                "Ноутбук: режим максимальной производительности",
            ),
        ]
        .into_iter()
        .filter_map(|(applied, title)| applied.then_some(title))
    }

    pub fn changed(&self) -> bool {
        self.actions().next().is_some()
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
            || self.pointer_original.is_some()
            || self.status.awake)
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
                let handle = open(game.pid, PROCESS_SET_INFORMATION)?;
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

fn open(pid: u32, access: u32) -> io::Result<OwnedHandle> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | access, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn restore(change: &mut Change) -> io::Result<()> {
    if change.priority.is_none() && change.speed.is_none() && change.cpu_sets.is_none() {
        return Ok(());
    }
    let handle = match open(change.pid, PROCESS_SYNCHRONIZE) {
        Ok(handle) => handle,
        Err(error) if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => {
            change.clear();
            return Ok(());
        }
        Err(error) => {
            // Access errors can occur while a protected game exits. A successful
            // snapshot may confirm the PID is gone, but a failed snapshot proves nothing.
            if watch::process_entries()
                .is_ok_and(|processes| !processes.iter().any(|entry| entry.pid == change.pid))
            {
                change.clear();
                return Ok(());
            }
            return Err(io::Error::other(format!(
                "Не удалось проверить сохранённый PID {}: {error}",
                change.pid
            )));
        }
    };
    let process = handle.as_raw_handle();
    let exited = || unsafe { WaitForSingleObject(process, 0) } == WAIT_OBJECT_0;
    if exited() {
        change.clear();
        return Ok(());
    }
    let result = restore_live(change, process);
    if exited() {
        // Win32 can return ERROR_GEN_FAILURE while the image disappears on exit.
        // Process settings vanish with that instance, so no restore is left to do.
        change.clear();
        return Ok(());
    }
    result
}

impl Change {
    fn clear(&mut self) {
        self.priority = None;
        self.speed = None;
        self.cpu_sets = None;
    }
}

fn restore_live(change: &mut Change, process: HANDLE) -> io::Result<()> {
    let (created, _) = watch::process_cpu_time(process)?;
    if created != change.started {
        change.clear();
        return Ok(());
    }
    let (image, _) = watch::identity_from_handle(process, &mut vec![0; 32_768])?;
    if image != change.image {
        change.clear();
        return Ok(());
    }
    let (pid, started) = (change.pid, change.started);
    let mut errors = crate::recovery::Errors::default();
    errors.attempt("Возврат приоритета", || {
        restore_setting(
            pid,
            started,
            process,
            &mut change.priority,
            get_priority,
            set_priority,
        )
    });
    errors.attempt(
        "Возврат ограничения скорости",
        || {
            restore_setting(
                pid,
                started,
                process,
                &mut change.speed,
                get_speed,
                set_speed,
            )
        },
    );
    errors.attempt("Возврат набора ядер", || {
        if let Some(ids) = &change.cpu_sets {
            let mut transition = Some((Vec::new(), ids.clone()));
            restore_setting(
                pid,
                started,
                process,
                &mut transition,
                processor_sets::get,
                |handle, ids| processor_sets::set(handle, &ids),
            )?;
            change.cpu_sets = None;
        }
        Ok(())
    });
    errors.finish()
}

fn restore_setting<T: PartialEq + Clone>(
    pid: u32,
    started: u64,
    readable: HANDLE,
    transition: &mut Option<(T, T)>,
    read: impl Fn(HANDLE) -> io::Result<T>,
    write: impl Fn(HANDLE, T) -> io::Result<()>,
) -> io::Result<()> {
    if let Some((original, applied)) = transition
        && read(readable)? == *applied
    {
        let handle = open(pid, PROCESS_SET_INFORMATION)?;
        let writable = handle.as_raw_handle();
        if watch::process_cpu_time(writable)?.0 == started && read(writable)? == *applied {
            write(writable, original.clone())?;
            verify(read(writable)? == *original)?;
        }
    }
    *transition = None;
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, os::windows::process::CommandExt, process::Command};

    #[test]
    fn exited_game_retires_legacy_recovery_record() -> io::Result<()> {
        let shell = PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32/cmd.exe");
        let mut child = Command::new(&shell)
            .args(["/d", "/c", "exit"])
            .creation_flags(0x0800_0000)
            .spawn()?;
        let pid = child.id();
        child.wait()?;
        let mut change: Change = serde_json::from_value(serde_json::json!({
            "pid": pid,
            "image": shell,
            "started": 1,
            "priority": [NORMAL_PRIORITY_CLASS, ABOVE_NORMAL_PRIORITY_CLASS],
            "speed": [{"control": 0, "state": 0}, {"control": SPEED, "state": 0}]
        }))?;
        restore(&mut change)?;
        assert!(change.priority.is_none() && change.speed.is_none());
        Ok(())
    }

    #[test]
    fn reused_pid_preserves_live_process_settings() -> io::Result<()> {
        let pid = std::process::id();
        let process = open(pid, PROCESS_SYNCHRONIZE)?;
        let before = get_priority(process.as_raw_handle())?;
        let (created, _) = watch::process_cpu_time(process.as_raw_handle())?;
        let mut change = Change {
            pid,
            started: created - 1,
            image: env::current_exe()?.canonicalize()?,
            priority: Some((ABOVE_NORMAL_PRIORITY_CLASS, before)),
            speed: None,
            cpu_sets: None,
        };
        restore(&mut change)?;
        assert!(change.priority.is_none());
        assert_eq!(get_priority(process.as_raw_handle())?, before);
        Ok(())
    }
}
