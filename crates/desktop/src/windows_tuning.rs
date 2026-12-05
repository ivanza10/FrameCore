use crate::{catalog, priority};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::{fs, io};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_DWORD, REG_SZ},
};

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
enum Setting {
    GameMode,
    GameModeAllowed,
    GameDvr,
    AppCapture,
    Windowed,
    Hags,
    Mpo,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
enum Value {
    Dword(u32),
    Field(Option<String>),
}

#[derive(Deserialize, Serialize)]
struct Original {
    setting: Setting,
    value: Option<Value>,
}

const JOURNAL: &str = "windows-tuning-original.json";
const FLIP_FIELD: &str = "SwapEffectUpgradeEnable";

impl Setting {
    fn location(self) -> (&'static str, &'static str) {
        match self {
            Self::GameMode => (r"Software\Microsoft\GameBar", "AutoGameModeEnabled"),
            Self::GameModeAllowed => (r"Software\Microsoft\GameBar", "AllowAutoGameMode"),
            Self::GameDvr => (r"System\GameConfigStore", "GameDVR_Enabled"),
            Self::AppCapture => (
                r"Software\Microsoft\Windows\CurrentVersion\GameDVR",
                "AppCaptureEnabled",
            ),
            Self::Windowed => (
                r"Software\Microsoft\DirectX\UserGpuPreferences",
                "DirectXUserGlobalSettings",
            ),
            Self::Hags => (
                r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers",
                "HwSchMode",
            ),
            Self::Mpo => (r"SOFTWARE\Microsoft\Windows\Dwm", "OverlayTestMode"),
        }
    }

    fn key(self) -> RegKey {
        RegKey::predef(if matches!(self, Self::Hags | Self::Mpo) {
            HKEY_LOCAL_MACHINE
        } else {
            HKEY_CURRENT_USER
        })
    }

    fn target(self) -> Value {
        match self {
            Self::GameMode | Self::GameModeAllowed => Value::Dword(1),
            Self::GameDvr | Self::AppCapture => Value::Dword(0),
            Self::Windowed => Value::Field(Some("1".into())),
            Self::Hags => Value::Dword(2),
            Self::Mpo => Value::Dword(5),
        }
    }

    fn read(self) -> io::Result<Option<Value>> {
        let (path, name) = self.location();
        let data = self
            .key()
            .open_subkey_with_flags(path, KEY_READ)
            .and_then(|key| key.get_raw_value(name));
        let raw = match data {
            Ok(raw) => raw,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        use winreg::types::FromRegValue;
        let value = match (self, &raw.vtype) {
            (Self::Windowed, &REG_SZ) => {
                Value::Field(named_field(&String::from_reg_value(&raw)?, FLIP_FIELD)?)
            }
            (Self::Windowed, _) => {
                return Err(io::Error::other("Неизвестный формат настроек DirectX."));
            }
            (_, &REG_DWORD) => Value::Dword(u32::from_reg_value(&raw)?),
            _ => return Err(io::Error::other("Неожиданный тип значения реестра.")),
        };
        Ok(Some(value))
    }

    fn write(self, desired: Option<&Value>) -> io::Result<()> {
        let (path, name) = self.location();
        let (key, _) = self
            .key()
            .create_subkey_with_flags(path, KEY_READ | KEY_SET_VALUE)?;
        if self == Self::Windowed {
            let string = match key.get_raw_value(name) {
                Ok(raw) if raw.vtype == REG_SZ => key.get_value::<String, _>(name)?,
                Ok(_) => return Err(io::Error::other("Неизвестный формат настроек DirectX.")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
                Err(error) => return Err(error),
            };
            let field = match desired {
                Some(Value::Field(value)) => value.as_deref(),
                None => None,
                Some(Value::Dword(_)) => {
                    return Err(io::Error::other("Неверный формат резервной копии."));
                }
            };
            let merged = replace_field(&string, FLIP_FIELD, field)?;
            if desired.is_none() && merged.is_empty() {
                return delete(&key, name);
            }
            return key.set_value(name, &merged);
        }
        match desired {
            Some(Value::Dword(value)) => key.set_value(name, value),
            None => delete(&key, name),
            Some(Value::Field(_)) => Err(io::Error::other("Неверный формат резервной копии.")),
        }
    }
}

fn delete(key: &RegKey, name: &str) -> io::Result<()> {
    match key.delete_value(name) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn named_field(text: &str, field_name: &str) -> io::Result<Option<String>> {
    let mut fields = text.split(';').filter_map(|field| {
        let (name, value) = field.split_once('=')?;
        name.eq_ignore_ascii_case(field_name).then_some(value)
    });
    let field = fields.next();
    if fields.next().is_some() {
        return Err(io::Error::other(
            "В настройках DirectX значение повторяется.",
        ));
    }
    Ok(field.map(str::to_owned))
}

fn replace_field(text: &str, field_name: &str, value: Option<&str>) -> io::Result<String> {
    named_field(text, field_name)?;
    let mut fields: Vec<_> = text
        .split(';')
        .filter(|field| {
            !field.is_empty()
                && field
                    .split_once('=')
                    .is_none_or(|(name, _)| !name.eq_ignore_ascii_case(field_name))
        })
        .map(str::to_owned)
        .collect();
    if let Some(value) = value {
        fields.push(format!("{field_name}={value}"));
    }
    Ok(fields
        .into_iter()
        .map(|field| format!("{field};"))
        .collect())
}

fn change(settings: &[Setting], enable: bool) -> io::Result<()> {
    let dir = catalog::data_dir()?;
    fs::create_dir_all(&dir)?;
    let mut entries: Vec<Original> = priority::load(&dir.join(JOURNAL))?;
    if enable {
        // Read every original value before writing the first setting.
        for &setting in settings {
            let current = setting.read()?;
            if current.as_ref() != Some(&setting.target())
                && !entries.iter().any(|entry| entry.setting == setting)
            {
                entries.push(Original {
                    setting,
                    value: current,
                });
            }
        }
        priority::store(&dir, JOURNAL, &entries)?;
        for &setting in settings {
            let target = setting.target();
            let current = setting.read()?;
            if current.as_ref() == Some(&target) {
                continue;
            }
            if !entries
                .iter()
                .any(|entry| entry.setting == setting && entry.value == current)
            {
                return Err(io::Error::other("Настройку изменило другое приложение."));
            }
            setting.write(Some(&target))?;
            if setting.read()?.as_ref() != Some(&target) {
                return Err(io::Error::other("Windows не подтвердила запись настройки."));
            }
        }
    } else {
        for &setting in settings {
            let Some(index) = entries.iter().position(|entry| entry.setting == setting) else {
                continue;
            };
            if setting.read()?.as_ref() == Some(&setting.target()) {
                setting.write(entries[index].value.as_ref())?;
                let expected = entries[index].value.as_ref();
                let actual = setting.read()?;
                if actual.as_ref() != expected
                    && !(setting == Setting::Windowed
                        && expected.is_none()
                        && actual == Some(Value::Field(None)))
                {
                    return Err(io::Error::other(
                        "Windows не подтвердила восстановление настройки.",
                    ));
                }
            }
            entries.remove(index);
            priority::store(&dir, JOURNAL, &entries)?;
        }
    }
    Ok(())
}

#[derive(Default)]
pub struct Panel {
    admin_task: Option<std::sync::mpsc::Receiver<io::Result<()>>>,
    notice: Option<(String, bool)>,
}

impl Panel {
    pub fn show_game_gpu(&mut self, ui: &mut egui::Ui, executable: &std::path::Path, idle: bool) {
        let supported = fast_gpu_supported();
        if !supported {
            ui.weak("Выбор производительной видеокарты доступен на ноутбуках с несколькими GPU.");
            return;
        }
        match fast_gpu_state(executable) {
            Ok((enabled, known)) => {
                ui.horizontal_wrapped(|ui| {
                    if enabled {
                        ui.label("Предпочтение производительной видеокарты сохранено");
                    }
                    let enable = ui.add_enabled(idle && !enabled, egui::Button::new("Использовать производительную видеокарту")).clicked();
                    let undo = ui.add_enabled(idle && known, egui::Button::new("Вернуть выбор Windows")).clicked();
                    if enable || undo {
                        self.notice = Some(match change_fast_gpu(executable, enable) {
                            Ok(()) => ("Перезапустите игру, чтобы Windows прочитала новое предпочтение GPU.".into(), false),
                            Err(error) => (error.to_string(), true),
                        });
                    }
                });
            }
            Err(error) => {
                ui.weak(format!("Предпочтение GPU недоступно: {error}"));
            }
        }
        if let Some((notice, error)) = &self.notice {
            if *error {
                ui.colored_label(ui.visuals().warn_fg_color, notice);
            } else {
                ui.label(notice);
            }
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, idle: bool) {
        ui.label("Постоянная схема питания «Высокая производительность»");
        ui.weak("Схема сохраняется до ручного восстановления. В игровом режиме настройка на время сеанса доступна отдельно.");
        match crate::power_options::scheme_status() {
            Ok((active, saved)) => {
                ui.horizontal_wrapped(|ui| {
                    if active {
                        ui.label("Схема активна");
                    }
                    let enable = ui
                        .add_enabled(
                            idle && !active && !crate::power_options::laptop(),
                            egui::Button::new("Выбрать схему"),
                        )
                        .clicked();
                    let undo = ui
                        .add_enabled(
                            idle && saved,
                            egui::Button::new("Восстановить прежнюю схему"),
                        )
                        .clicked();
                    if enable || undo {
                        self.notice = Some(match crate::power_options::change_scheme(enable) {
                            Ok(()) => ("Настройка схемы обновлена.".into(), false),
                            Err(error) => (error.to_string(), true),
                        });
                    }
                });
            }
            Err(error) => {
                ui.weak(format!("Схема питания недоступна: {error}"));
            }
        }
        ui.separator();
        ui.label("Парковка ядер CPU");
        ui.weak("В активном плане питания меняется только минимальное число активных ядер при питании от сети.");
        match crate::power_options::parking_status() {
            Ok((value, saved)) => {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("Минимум для текущего плана: {value}%"));
                    let enable = ui
                        .add_enabled(
                            idle && value != 100 && !crate::power_options::laptop(),
                            egui::Button::new("Отключить парковку"),
                        )
                        .clicked();
                    let undo = ui
                        .add_enabled(idle && saved, egui::Button::new("Восстановить парковку"))
                        .clicked();
                    if enable || undo {
                        self.notice = Some(match crate::power_options::change_parking(enable) {
                            Ok(()) => ("Настройка парковки обновлена.".into(), false),
                            Err(error) => (error.to_string(), true),
                        });
                    }
                });
            }
            Err(error) => {
                ui.weak(format!("Настройка парковки недоступна: {error}"));
            }
        }
        ui.separator();
        let originals =
            catalog::data_dir().and_then(|dir| priority::load::<Vec<Original>>(&dir.join(JOURNAL)));
        let applied = originals.as_ref().map(Vec::as_slice).unwrap_or_default();
        let groups: &[(&str, &[Setting], &str)] = &[
            (
                "Игровой режим Windows",
                &[Setting::GameMode, Setting::GameModeAllowed],
                "Параметр игрового режима для текущего пользователя.",
            ),
            (
                "Отключить фоновую запись Game Bar",
                &[Setting::GameDvr, Setting::AppCapture],
                "Изменяет параметры записи Windows.",
            ),
            (
                "Оптимизации оконных игр",
                &[Setting::Windowed],
                "Для совместимых оконных игр. Перезапустите игру.",
            ),
        ];
        for &(name, settings, description) in groups {
            let state = settings.iter().try_fold(true, |all, setting| {
                setting
                    .read()
                    .map(|value| all && value == Some(setting.target()))
            });
            let have_backup = applied
                .iter()
                .any(|entry| settings.contains(&entry.setting));
            ui.label(name);
            ui.weak(description);
            ui.horizontal_wrapped(|ui| {
                ui.label(match &state {
                    Ok(true) if have_backup => "Значение подтверждено",
                    Ok(true) => "Уже настроено",
                    Ok(false) => "Требуемое значение не задано",
                    Err(_) => "Не удалось прочитать",
                });
                let enable = ui
                    .add_enabled(
                        idle && matches!(state, Ok(false)) && originals.is_ok(),
                        egui::Button::new("Применить"),
                    )
                    .clicked();
                let undo = ui
                    .add_enabled(idle && have_backup, egui::Button::new("Восстановить"))
                    .clicked();
                if enable || undo {
                    self.notice = Some(match change(settings, enable) {
                        Ok(()) => ("Настройка обновлена.".into(), false),
                        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => (
                            "Windows требует запуск с правами администратора для этой настройки."
                                .into(),
                            true,
                        ),
                        Err(error) => (error.to_string(), true),
                    });
                }
            });
            ui.separator();
        }
        self.show_machine(ui, idle);
        if let Some((notice, error)) = &self.notice {
            if *error {
                ui.colored_label(ui.visuals().warn_fg_color, notice);
            } else {
                ui.label(notice);
            }
        }
    }
}

const GPU_KEY: &str = r"Software\Microsoft\DirectX\UserGpuPreferences";
const GPU_FIELD: &str = "GpuPreference";
const GPU_JOURNAL: &str = "gpu-preference-original.json";

#[derive(Deserialize, Serialize)]
struct GpuOriginal {
    executable: String,
    value: Option<String>,
    key_existed: bool,
}

pub fn fast_gpu_supported() -> bool {
    static SUPPORT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::power_options::laptop()
        && *SUPPORT.get_or_init(|| {
            sysinfo::Gpus::new_with_refreshed_list().is_ok_and(|gpus| {
                gpus.iter()
                    .filter(|gpu| {
                        gpu.model()
                            .is_some_and(|model| !model.contains("Basic Render"))
                    })
                    .count()
                    >= 2
            })
        })
}

fn gpu_executable(path: &std::path::Path) -> io::Result<String> {
    let path = path.canonicalize()?;
    let text = path
        .to_str()
        .ok_or_else(|| io::Error::other("Windows не вернула текстовый путь игры."))?;
    let normalized = text.strip_prefix(r"\\?\").unwrap_or(text);
    let bytes = normalized.as_bytes();
    if bytes.get(1) != Some(&b':')
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(io::Error::other("Выберите локальный EXE игры."));
    }
    Ok(normalized.to_owned())
}

fn gpu_value(key: &RegKey, executable: &str) -> io::Result<Option<String>> {
    match key.get_raw_value(executable) {
        Ok(raw) if raw.vtype == REG_SZ => key.get_value(executable).map(Some),
        Ok(_) => Err(io::Error::other(
            "Неизвестный формат предпочтения видеокарты.",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn fast_gpu_state(path: &std::path::Path) -> io::Result<(bool, bool)> {
    let name = gpu_executable(path)?;
    let entries: Vec<GpuOriginal> = priority::load(&catalog::data_dir()?.join(GPU_JOURNAL))?;
    let root = RegKey::predef(HKEY_CURRENT_USER);
    let value = match root.open_subkey_with_flags(GPU_KEY, KEY_READ) {
        Ok(key) => gpu_value(&key, &name)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    Ok((
        named_field(value.as_deref().unwrap_or_default(), GPU_FIELD)?.as_deref() == Some("2"),
        entries
            .iter()
            .any(|entry| entry.executable.eq_ignore_ascii_case(&name)),
    ))
}

pub fn change_fast_gpu(path: &std::path::Path, enable: bool) -> io::Result<()> {
    if enable && !fast_gpu_supported() {
        return Err(io::Error::other("Требуется ноутбук с несколькими GPU."));
    }
    let executable = gpu_executable(path)?;
    let dir = catalog::data_dir()?;
    fs::create_dir_all(&dir)?;
    let mut entries: Vec<GpuOriginal> = priority::load(&dir.join(GPU_JOURNAL))?;
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey_with_flags(GPU_KEY, KEY_READ | KEY_SET_VALUE)?;
    let current = gpu_value(&key, &executable)?;
    let current_text = current.as_deref().unwrap_or_default();
    let value = named_field(current_text, GPU_FIELD)?;
    let saved = entries
        .iter()
        .position(|entry| entry.executable.eq_ignore_ascii_case(&executable));
    if enable && value.as_deref() != Some("2") {
        if saved.is_none() {
            entries.push(GpuOriginal {
                executable: executable.clone(),
                value,
                key_existed: current.is_some(),
            });
            priority::store(&dir, GPU_JOURNAL, &entries)?;
        }
        let desired = replace_field(current_text, GPU_FIELD, Some("2"))?;
        key.set_value(&executable, &desired)?;
        if gpu_value(&key, &executable)?.as_ref() != Some(&desired) {
            return Err(io::Error::other(
                "Windows не подтвердила настройку видеокарты.",
            ));
        }
    } else if !enable && let Some(index) = saved {
        if value.as_deref() == Some("2") {
            let saved = &entries[index];
            let desired = replace_field(current_text, GPU_FIELD, saved.value.as_deref())?;
            if !saved.key_existed && desired.is_empty() {
                delete(&key, &executable)?;
            } else {
                key.set_value(&executable, &desired)?;
            }
        }
        entries.remove(index);
        priority::store(&dir, GPU_JOURNAL, &entries)?;
    }
    Ok(())
}

const MACHINE_JOURNAL: &str = r"SOFTWARE\FrameCore\MachineTuning";
const MISSING_DWORD: u64 = u32::MAX as u64 + 1;

fn machine_backup_key() -> RegKey {
    RegKey::predef(HKEY_LOCAL_MACHINE)
}

fn machine_backup(setting: Setting) -> io::Result<Option<u64>> {
    let (_, name) = setting.location();
    match machine_backup_key()
        .open_subkey_with_flags(MACHINE_JOURNAL, KEY_READ)
        .and_then(|key| key.get_value(name))
    {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn execute_machine(action: crate::elevation::Action) -> io::Result<()> {
    use crate::elevation::Action;
    let (setting, enable) = match action {
        Action::HagsOn => (Setting::Hags, true),
        Action::HagsRestore => (Setting::Hags, false),
        Action::MpoOff => (Setting::Mpo, true),
        Action::MpoRestore => (Setting::Mpo, false),
        Action::Trim => return Err(io::Error::other("Неверная системная операция.")),
    };
    let current = setting.read()?;
    let applied = setting.target();
    let saved = machine_backup(setting)?;
    let (_, name) = setting.location();
    if enable {
        if current == Some(applied.clone()) {
            return Ok(());
        }
        let original = match current {
            Some(Value::Dword(value)) => u64::from(value),
            Some(Value::Field(_)) => return Err(io::Error::other("Ошибочный тип настройки.")),
            None => MISSING_DWORD,
        };
        let (key, _) = machine_backup_key()
            .create_subkey_with_flags(MACHINE_JOURNAL, KEY_READ | KEY_SET_VALUE)?;
        if let Some(previous) = saved {
            if previous != original {
                return Err(io::Error::other("Настройка изменилась вне приложения."));
            }
        } else {
            key.set_value(name, &original)?;
        }
        setting.write(Some(&applied))?;
        if setting.read()?.as_ref() != Some(&applied) {
            return Err(io::Error::other("Windows не подтвердила настройку."));
        }
    } else if let Some(saved) = saved {
        let key = machine_backup_key()
            .open_subkey_with_flags(MACHINE_JOURNAL, KEY_READ | KEY_SET_VALUE)?;
        if current == Some(applied) {
            let original = if saved == MISSING_DWORD {
                None
            } else {
                Some(Value::Dword(
                    u32::try_from(saved).map_err(io::Error::other)?,
                ))
            };
            setting.write(original.as_ref())?;
            if setting.read()? != original {
                return Err(io::Error::other(
                    "Windows не подтвердила восстановление настройки.",
                ));
            }
        }
        delete(&key, name)?;
    }
    Ok(())
}

impl Panel {
    fn show_machine(&mut self, ui: &mut egui::Ui, idle: bool) {
        use crate::elevation::Action;
        if let Some(task) = &self.admin_task {
            match task.try_recv() {
                Ok(result) => {
                    self.admin_task = None;
                    self.notice = Some(match result {
                        Ok(()) => (
                            "Значение подтверждено. Для системного эффекта перезагрузите Windows."
                                .into(),
                            false,
                        ),
                        Err(error)
                            if error.raw_os_error()
                                == Some(windows_sys::Win32::Foundation::ERROR_CANCELLED as i32) =>
                        {
                            (
                                "Запрос прав отменён. Остальные функции доступны.".into(),
                                false,
                            )
                        }
                        Err(error) => (error.to_string(), true),
                    });
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.admin_task = None;
                    self.notice = Some(("Не удалось получить ответ от помощника.".into(), true));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => (),
            }
        }
        for (setting, title, apply, restore) in [
            (
                Setting::Hags,
                "Аппаратное планирование GPU (HAGS)",
                Action::HagsOn,
                Action::HagsRestore,
            ),
            (
                Setting::Mpo,
                "Отключить MPO",
                Action::MpoOff,
                Action::MpoRestore,
            ),
        ] {
            ui.label(title);
            ui.weak("Требуются права администратора и перезагрузка Windows. Эффект зависит от поддержки драйвером.");
            let state = setting.read();
            let backup = machine_backup(setting);
            let configured = state
                .as_ref()
                .is_ok_and(|value| value.as_ref() == Some(&setting.target()));
            if configured {
                ui.label("Требуемое значение задано в Windows");
            }
            ui.horizontal_wrapped(|ui| {
                let ready = idle && self.admin_task.is_none() && state.is_ok() && backup.is_ok();
                let enable = ui
                    .add_enabled(
                        ready && !configured,
                        egui::Button::new("Запросить права и применить"),
                    )
                    .clicked();
                let undo = ui
                    .add_enabled(
                        ready && backup.is_ok_and(|value| value.is_some()),
                        egui::Button::new("Восстановить"),
                    )
                    .clicked();
                if enable || undo {
                    let ctx = ui.ctx().clone();
                    let (send, receive) = std::sync::mpsc::channel();
                    self.admin_task = Some(receive);
                    std::thread::spawn(move || {
                        let _ = send.send(crate::elevation::request(if enable {
                            apply
                        } else {
                            restore
                        }));
                        ctx.request_repaint();
                    });
                }
            });
        }
    }
}

pub fn hags_configured() -> Option<bool> {
    Setting::Hags
        .read()
        .ok()
        .flatten()
        .map(|value| value == Setting::Hags.target())
}

pub fn game_mode_configured() -> Option<bool> {
    Setting::GameMode
        .read()
        .ok()
        .flatten()
        .map(|value| value == Setting::GameMode.target())
}

pub fn restore_saved() -> String {
    use crate::{
        elevation::{self, Action},
        power_options,
    };
    let mut lines = Vec::new();
    let mut check = |title: &str, result: io::Result<bool>| match result {
        Ok(true) => lines.push(format!("{title} · запись восстановления закрыта")),
        Ok(false) => (),
        Err(e) => lines.push(format!("{title} · не удалось вернуть: {e}")),
    };
    check("Парковка ядер", power_options::restore_parking());
    check(
        "Схема питания",
        power_options::scheme_status().and_then(|(_, saved)| {
            if saved {
                power_options::change_scheme(false)?;
            }
            Ok(saved)
        }),
    );
    for (setting, title) in [
        (Setting::GameMode, "Игровой режим"),
        (Setting::GameModeAllowed, "Разрешение Game Mode"),
        (Setting::GameDvr, "Game DVR"),
        (Setting::AppCapture, "Фоновая запись"),
        (Setting::Windowed, "Оконные игры"),
    ] {
        check(
            title,
            (|| {
                let entries: Vec<Original> = priority::load(&catalog::data_dir()?.join(JOURNAL))?;
                if !entries.iter().any(|e| e.setting == setting) {
                    return Ok(false);
                }
                change(&[setting], false)?;
                Ok(true)
            })(),
        );
    }
    match catalog::data_dir().and_then(|d| priority::load::<Vec<GpuOriginal>>(&d.join(GPU_JOURNAL)))
    {
        Ok(entries) => {
            for entry in entries {
                check(
                    "Выбор GPU игры",
                    change_fast_gpu(std::path::Path::new(&entry.executable), false).map(|_| true),
                );
            }
        }
        Err(e) => check("Выбор GPU", Err(e)),
    }
    for (setting, action, title) in [
        (Setting::Hags, Action::HagsRestore, "HAGS"),
        (Setting::Mpo, Action::MpoRestore, "MPO"),
    ] {
        match machine_backup(setting).and_then(|saved| {
            if saved.is_none() {
                return Ok(false);
            }
            elevation::request(action)?;
            Ok(true)
        }) {
            Ok(true) => lines.push(format!(
                "{title} · возвращено, требуется перезагрузка Windows"
            )),
            Ok(false) => (),
            Err(e) => lines.push(format!("{title} · не удалось вернуть: {e}")),
        }
    }
    if lines.is_empty() {
        "Сохранённых изменений Windows нет.".into()
    } else {
        lines.join("\n")
    }
}
