use crate::{catalog, priority};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::{
    env,
    ffi::OsString,
    fs, io,
    mem::size_of,
    os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FileDispositionInfo,
    GetFileInformationByHandle, GetFinalPathNameByHandleW, SetFileInformationByHandle,
};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ},
};

const MIN_AGE: Duration = Duration::from_secs(60 * 60 * 24 * 7);
const MAX_FILES: usize = 2_000;
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const BACKUP: &str = "maintenance-run-backup.json";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Temp,
    CrashDumps,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Self::Temp => "Временные файлы текущего пользователя",
            Self::CrashDumps => "Старые отчёты о сбоях приложений",
        }
    }

    fn folder(self) -> &'static str {
        match self {
            Self::Temp => "Temp",
            Self::CrashDumps => "CrashDumps",
        }
    }
}

pub struct Candidate {
    pub category: Category,
    pub path: PathBuf,
    pub bytes: u64,
    modified: SystemTime,
}

#[derive(Default)]
pub struct CleanupResult {
    pub removed: usize,
    pub bytes: u64,
    pub skipped: usize,
}

fn root(category: Category) -> io::Result<PathBuf> {
    let local = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("Папка локальных данных недоступна."))?
        .canonicalize()?;
    let path = local.join(category.folder());
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.is_dir() || reparse(&metadata) || path.canonicalize()? != path {
        return Err(io::Error::other(
            "Папка очистки перенаправлена. Она пропущена.",
        ));
    }
    Ok(path)
}

fn reparse(metadata: &fs::Metadata) -> bool {
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

pub fn preview() -> io::Result<Vec<Candidate>> {
    let mut files = Vec::new();
    for category in [Category::Temp, Category::CrashDumps] {
        let directory = match root(category) {
            Ok(directory) => directory,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let mut pending = vec![(directory.clone(), 0)];
        let mut inspected = 0;
        while let Some((folder, depth)) = pending.pop() {
            if folder.canonicalize().ok().as_deref() != Some(folder.as_path()) {
                continue;
            }
            for entry in fs::read_dir(folder)?.flatten() {
                inspected += 1;
                if inspected > MAX_FILES {
                    break;
                }
                let path = entry.path();
                let Ok(metadata) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if reparse(&metadata) {
                    continue;
                }
                if metadata.is_dir() && depth < 3 && category == Category::Temp {
                    pending.push((path, depth + 1));
                } else if metadata.is_file()
                    && (category != Category::CrashDumps
                        || path
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("dmp")))
                    && let Ok(modified) = metadata.modified()
                    && modified.elapsed().is_ok_and(|age| age >= MIN_AGE)
                {
                    files.push(Candidate {
                        category,
                        path,
                        bytes: metadata.len(),
                        modified,
                    });
                }
            }
            if inspected > MAX_FILES {
                break;
            }
        }
    }
    files.sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes).then(a.path.cmp(&b.path)));
    Ok(files)
}

pub fn clean(files: Vec<Candidate>, temp: bool, dumps: bool) -> CleanupResult {
    let mut result = CleanupResult::default();
    for file in files.into_iter().filter(|file| match file.category {
        Category::Temp => temp,
        Category::CrashDumps => dumps,
    }) {
        if remove_confirmed(&file).is_ok() {
            result.removed += 1;
            result.bytes = result.bytes.saturating_add(file.bytes);
        } else {
            result.skipped += 1;
        }
    }
    result
}

fn remove_confirmed(candidate: &Candidate) -> io::Result<()> {
    let directory = root(candidate.category)?;
    let handle = fs::OpenOptions::new()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&candidate.path)?;
    let info = handle.metadata()?;
    let mut buffer = vec![0_u16; 32_768];
    let raw = handle.as_raw_handle();
    let length =
        unsafe { GetFinalPathNameByHandleW(raw, buffer.as_mut_ptr(), buffer.len() as u32, 0) }
            as usize;
    let mut identity = BY_HANDLE_FILE_INFORMATION::default();
    if !candidate.path.starts_with(directory)
        || length == 0
        || length >= buffer.len()
        || Path::new(&OsString::from_wide(&buffer[..length])) != candidate.path
        || unsafe { GetFileInformationByHandle(raw, &mut identity) } == 0
        || identity.nNumberOfLinks != 1
        || !info.is_file()
        || reparse(&info)
        || info.modified()? != candidate.modified
        || info.len() != candidate.bytes
    {
        return Err(io::Error::other("Файл изменился после предпросмотра."));
    }
    let delete = FILE_DISPOSITION_INFO { DeleteFile: true };
    if unsafe {
        SetFileInformationByHandle(
            handle.as_raw_handle(),
            FileDispositionInfo,
            (&delete as *const FILE_DISPOSITION_INFO).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct RunEntry {
    pub name: String,
    pub command: String,
}

fn run_key(access: u32) -> io::Result<RegKey> {
    RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(RUN_KEY, access)
}

fn stale_executable(command: &str) -> Option<&Path> {
    let value = command.trim();
    let value = value
        .strip_prefix('"')
        .and_then(|path| path.strip_suffix('"'))
        .unwrap_or(value);
    if value.contains('"') || value.contains('%') {
        return None;
    }
    let path = Path::new(value);
    if !path.is_absolute()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        || !path
            .parent()
            .and_then(|parent| parent.canonicalize().ok())
            .is_some_and(|parent| {
                ["ProgramFiles", "ProgramFiles(x86)"]
                    .into_iter()
                    .filter_map(env::var_os)
                    .filter_map(|root| PathBuf::from(root).canonicalize().ok())
                    .any(|root| parent.starts_with(root))
            })
        || !fs::metadata(path).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
    {
        return None;
    }
    Some(path)
}

pub fn registry_preview() -> io::Result<(Vec<RunEntry>, Vec<RunEntry>)> {
    let backup = priority::load(&catalog::data_dir()?.join(BACKUP))?;
    let key = match run_key(KEY_READ) {
        Ok(key) => key,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), backup)),
        Err(error) => return Err(error),
    };
    let entries = key
        .enum_values()
        .flatten()
        .filter_map(|(name, raw)| {
            if raw.vtype != REG_SZ || name.eq_ignore_ascii_case("FrameCore") || name.is_empty() {
                return None;
            }
            let command = key.get_value::<String, _>(&name).ok()?;
            stale_executable(&command)?;
            Some(RunEntry { name, command })
        })
        .collect();
    Ok((entries, backup))
}

pub fn remove_run(entry: &RunEntry) -> io::Result<()> {
    let key = run_key(KEY_READ | KEY_SET_VALUE)?;
    if key.get_raw_value(&entry.name)?.vtype != REG_SZ
        || key.get_value::<String, _>(&entry.name)? != entry.command
        || stale_executable(&entry.command).is_none()
    {
        return Err(io::Error::other("Запись изменилась после предпросмотра."));
    }
    let directory = catalog::data_dir()?;
    fs::create_dir_all(&directory)?;
    let mut backup: Vec<RunEntry> = priority::load(&directory.join(BACKUP))?;
    if !backup.contains(entry) {
        backup.push(entry.clone());
        priority::store(&directory, BACKUP, &backup)?;
    }
    key.delete_value(&entry.name)
}

pub fn restore_run(entry: &RunEntry) -> io::Result<()> {
    let directory = catalog::data_dir()?;
    let mut backup: Vec<RunEntry> = priority::load(&directory.join(BACKUP))?;
    if !backup.contains(entry) {
        return Err(io::Error::other("Запись отсутствует в резервной копии."));
    }
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_KEY)?;
    match key.get_raw_value(&entry.name) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            key.set_value(&entry.name, &entry.command)?
        }
        Ok(_) => {
            return Err(io::Error::other(
                "В автозагрузке уже есть запись с таким именем.",
            ));
        }
        Err(error) => return Err(error),
    }
    backup.retain(|saved| saved != entry);
    priority::store(&directory, BACKUP, &backup)
}

enum Outcome {
    Preview(io::Result<Vec<Candidate>>),
    Clean(CleanupResult),
    Registry(io::Result<(Vec<RunEntry>, Vec<RunEntry>)>),
    RegistryChanged(io::Result<()>),
    Memory(Result<crate::memory_check::StandbyTrim, String>),
}

#[derive(Default)]
pub struct Panel {
    task: Option<std::sync::mpsc::Receiver<Outcome>>,
    preview: Option<Vec<Candidate>>,
    registry: Option<(Vec<RunEntry>, Vec<RunEntry>)>,
    temp: bool,
    dumps: bool,
    confirm: bool,
    message: Option<(String, bool)>,
}

impl Panel {
    fn run(&mut self, ui: &egui::Ui, work: impl FnOnce() -> Outcome + Send + 'static) {
        let (sender, receiver) = std::sync::mpsc::channel();
        let ctx = ui.ctx().clone();
        self.task = Some(receiver);
        self.message = None;
        std::thread::spawn(move || {
            let _ = sender.send(work());
            ctx.request_repaint();
        });
    }

    fn poll(&mut self) {
        let Some(task) = &self.task else { return };
        let outcome = match task.try_recv() {
            Ok(outcome) => outcome,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.task = None;
                self.message = Some(("Рабочий поток обслуживания завершился.".into(), true));
                return;
            }
        };
        self.task = None;
        self.message = match outcome {
            Outcome::Preview(Ok(files)) => {
                self.preview = Some(files);
                self.temp = true;
                self.dumps = false;
                self.confirm = false;
                None
            }
            Outcome::Clean(result) => Some((
                format!(
                    "Удалено файлов: {}. Объём: {:.1} МиБ. Пропущено: {}.",
                    result.removed,
                    result.bytes as f64 / 1_048_576.0,
                    result.skipped
                ),
                false,
            )),
            Outcome::Registry(Ok(entries)) => {
                self.registry = Some(entries);
                None
            }
            Outcome::RegistryChanged(Ok(())) => {
                self.registry = None;
                Some((
                    "Готово. Чтобы обновить список, запустите проверку реестра.".into(),
                    false,
                ))
            }
            Outcome::Memory(Ok(trim)) => Some((
                match (trim.available_before_bytes, trim.available_after_bytes) {
                    (Some(before), Some(after)) => format!(
                        "Кэш RAM очищен. Доступно до и после: {} → {} МиБ.",
                        before / 1_048_576,
                        after / 1_048_576
                    ),
                    _ => "Кэш RAM очищен. Снимок доступной памяти получить не удалось.".into(),
                },
                false,
            )),
            Outcome::Memory(Err(error)) => Some((error, true)),
            Outcome::Preview(Err(error))
            | Outcome::Registry(Err(error))
            | Outcome::RegistryChanged(Err(error)) => Some((error.to_string(), true)),
        };
    }

    pub fn show(&mut self, ui: &mut egui::Ui, idle: bool, can_trim: bool) {
        self.poll();
        crate::design::title(ui, "Обслуживание", true);
        if !idle {
            ui.weak("Очистка диска и реестра доступна после игры и окончания записи.");
        }
        let editable = idle && self.task.is_none();
        crate::design::row(ui, "Очистка ПК", "", true, |ui| {
            ui.weak("В предпросмотр попадают временные файлы текущего пользователя и дампы старше семи дней.");
            if ui
                .add_enabled(editable, egui::Button::new("Найти временные файлы"))
                .clicked()
            {
                self.run(ui, || Outcome::Preview(preview()));
            }
            if let Some(files) = &self.preview {
                for (category, selected) in [
                    (Category::Temp, &mut self.temp),
                    (Category::CrashDumps, &mut self.dumps),
                ] {
                    let entries = files.iter().filter(|file| file.category == category);
                    let count = entries.clone().count();
                    let bytes = entries.map(|file| file.bytes).sum::<u64>();
                    if ui
                        .checkbox(
                            selected,
                            format!(
                                "{} · {} файлов · {:.1} МиБ",
                                category.label(),
                                count,
                                bytes as f64 / 1_048_576.0
                            ),
                        )
                        .changed()
                    {
                        self.confirm = false;
                    }
                }
                ui.collapsing("Список файлов", |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("cleanup-preview")
                        .max_height(240.0)
                        .show(ui, |ui| {
                            for file in files.iter().filter(|file| match file.category {
                                Category::Temp => self.temp,
                                Category::CrashDumps => self.dumps,
                            }) {
                                ui.label(file.path.display().to_string());
                            }
                        });
                });
                let selected = files.iter().any(|file| match file.category {
                    Category::Temp => self.temp,
                    Category::CrashDumps => self.dumps,
                });
                ui.add_enabled(
                    selected,
                    egui::Checkbox::new(&mut self.confirm, "Подтверждаю удаление выбранных файлов"),
                );
                if ui
                    .add_enabled(
                        editable && selected && self.confirm,
                        egui::Button::new("Удалить выбранное"),
                    )
                    .clicked()
                    && let Some(files) = self.preview.take()
                {
                    let (temp, dumps) = (self.temp, self.dumps);
                    self.run(ui, move || Outcome::Clean(clean(files, temp, dumps)));
                }
            }
        });
        crate::design::row(
            ui,
            "Реестр: автозагрузка пользователя",
            "",
            false,
            |ui| {
                ui.weak("Проверяются записи, которые указывают напрямую на отсутствующий EXE в папках установленных программ. Перед удалением каждой записи сохраняется резервная копия.");
                if ui
                    .add_enabled(editable, egui::Button::new("Проверить записи"))
                    .clicked()
                {
                    self.run(ui, || Outcome::Registry(registry_preview()));
                }
                let mut action = None;
                if let Some((entries, backup)) = &self.registry {
                    if entries.is_empty() && backup.is_empty() {
                        ui.weak("Подходящих записей и резервных копий нет.");
                    }
                    for (index, entry) in entries.iter().enumerate() {
                        ui.push_id(("candidate", index), |ui| {
                            ui.collapsing(&entry.name, |ui| {
                                ui.label(format!("HKCU\\{RUN_KEY}"));
                                ui.label(&entry.command);
                                ui.weak("Указанный файл отсутствует.");
                                if ui
                                    .add_enabled(
                                        editable,
                                        egui::Button::new("Удалить эту запись с резервной копией"),
                                    )
                                    .clicked()
                                {
                                    action = Some((entry.clone(), false));
                                }
                            });
                        });
                    }
                    for (index, entry) in backup.iter().enumerate() {
                        ui.push_id(("backup", index), |ui| {
                            ui.collapsing(
                                format!("Резервная копия · {}", entry.name),
                                |ui| {
                                    ui.label(&entry.command);
                                    if ui
                                        .add_enabled(editable, egui::Button::new("Вернуть запись"))
                                        .clicked()
                                    {
                                        action = Some((entry.clone(), true));
                                    }
                                },
                            );
                        });
                    }
                }
                if let Some((entry, restore)) = action {
                    self.run(ui, move || {
                        Outcome::RegistryChanged(if restore {
                            restore_run(&entry)
                        } else {
                            remove_run(&entry)
                        })
                    });
                }
            },
        );
        crate::design::row(ui, "Оперативная память", "", true, |ui| {
            if ui
                .add_enabled(
                    self.task.is_none(),
                    egui::Button::new(if can_trim {
                        "Очистить резервный кэш RAM"
                    } else {
                        "Запросить права и очистить кэш RAM"
                    }),
                )
                .clicked()
            {
                self.run(ui, move || {
                    Outcome::Memory(if can_trim {
                        crate::memory_check::trim_low_priority_standby()
                    } else {
                        crate::memory_check::trim_with_elevation()
                    })
                });
            }
            if !can_trim {
                ui.weak("Windows требует права администратора для очистки кэша.");
            }
        });
        if self.task.is_some() {
            ui.spinner();
        }
        if let Some((message, error)) = &self.message {
            if *error {
                ui.colored_label(ui.visuals().warn_fg_color, message);
            } else {
                ui.label(message);
            }
        }
    }
}
