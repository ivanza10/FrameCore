use crate::{catalog, update_version::version};
use std::{
    env, fs, io,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const REPO: &str = "repos/ivanza10/FrameCore";
const NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, serde::Deserialize)]
pub struct Release {
    pub version: String,
    sha256: String,
    git_blob: String,
    presentmon: String,
}

pub struct Prepared {
    release: Release,
    stage: tempfile::TempDir,
}

impl Prepared {
    pub fn version(&self) -> &str {
        &self.release.version
    }

    pub fn install(self) -> Result<(), String> {
        let target = env::current_exe().map_err(|error| error.to_string())?;
        let failure = failure_path().map_err(|error| error.to_string())?;
        let mut command = powershell(include_str!("update/install.ps1"))?;
        command
            .env("FRAMECORE_UPDATE_STAGE", self.stage.path())
            .env("FRAMECORE_UPDATE_TARGET", target)
            .env("FRAMECORE_UPDATE_PRESENTMON", &self.release.presentmon)
            .env("FRAMECORE_UPDATE_PID", std::process::id().to_string())
            .env("FRAMECORE_UPDATE_FAILURE", failure);
        command
            .spawn()
            .map_err(|error| format!("Не удалось запустить установку: {error}"))?;
        let _ = self.stage.keep();
        Ok(())
    }
}

pub enum Status {
    Checking,
    Current,
    Available(Release),
    Downloading,
    Ready(Prepared),
    Error(String),
}

fn failure_path() -> io::Result<PathBuf> {
    let path = catalog::data_dir()?;
    fs::create_dir_all(&path)?;
    Ok(path.join("update-failed.txt"))
}

pub fn previous_failure() -> Option<String> {
    let path = failure_path().ok()?;
    let message = fs::read_to_string(path).ok()?;
    Some(message.chars().take(500).collect())
}

pub fn check() -> Result<Option<Release>, String> {
    let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
    let path = directory.path().join("manifest.json");
    download(
        &format!("{REPO}/contents/update-win-x64.json?ref=builds"),
        "application/vnd.github.raw+json",
        &path,
    )?;
    if fs::metadata(&path)
        .map_err(|error| error.to_string())?
        .len()
        > 8192
    {
        return Err("Манифест обновления слишком большой.".into());
    }
    let release: Release =
        serde_json::from_reader(fs::File::open(&path).map_err(|error| error.to_string())?)
            .map_err(|_| "GitHub вернул некорректный манифест обновления.")?;
    let remote = version(&release.version).ok_or("Недопустимый номер версии обновления.")?;
    let current = version(env!("CARGO_PKG_VERSION"))
        .ok_or("Текущая версия не поддерживает автообновление.")?;
    let valid_presentmon = release
        .presentmon
        .strip_prefix("PresentMon-")
        .and_then(|name| name.strip_suffix("-x64.exe"))
        .and_then(version)
        .is_some();
    if !valid_presentmon
        || release.sha256.len() != 64
        || !release.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        || release.git_blob.len() != 40
        || !release
            .git_blob
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("Недопустимые параметры пакета обновления.".into());
    }
    Ok((remote > current).then_some(release))
}

pub fn prepare(release: Release) -> Result<Prepared, String> {
    let stage = tempfile::Builder::new()
        .prefix("FrameCore-update-")
        .tempdir()
        .map_err(|error| error.to_string())?;
    let path = stage.path().join("payload.blob.json");
    download(
        &format!("{REPO}/git/blobs/{}", release.git_blob),
        "application/vnd.github+json",
        &path,
    )?;
    if fs::metadata(&path)
        .map_err(|error| error.to_string())?
        .len()
        > 100_663_296
    {
        return Err("Архив обновления слишком большой.".into());
    }
    let mut command = powershell(include_str!("update/stage.ps1"))?;
    command
        .env("FRAMECORE_UPDATE_STAGE", stage.path())
        .env("FRAMECORE_UPDATE_VERSION", &release.version)
        .env("FRAMECORE_UPDATE_HASH", &release.sha256)
        .env("FRAMECORE_UPDATE_PRESENTMON", &release.presentmon);
    match bounded(&mut command, Duration::from_secs(30))? {
        Some(0) => Ok(Prepared { release, stage }),
        Some(2) => Err("Контрольная сумма SHA-256 не совпала. Обновление не применено.".into()),
        _ => Err("Не удалось распаковать обновление.".into()),
    }
}

fn download(endpoint: &str, media_type: &str, path: &Path) -> Result<(), String> {
    if let Some(gh) = github_cli() {
        let file = fs::File::create(path).map_err(|error| error.to_string())?;
        let mut command = hidden(gh);
        command
            .args([
                "api",
                "--hostname",
                "github.com",
                "-H",
                &format!("Accept: {media_type}"),
                endpoint,
            ])
            .env("GH_PROMPT_DISABLED", "1")
            .stdout(file);
        if matches!(bounded(&mut command, Duration::from_secs(35)), Ok(Some(0))) {
            return Ok(());
        }
    }

    let mut command = powershell(include_str!("update/download.ps1"))?;
    command
        .env(
            "FRAMECORE_UPDATE_URL",
            format!("https://api.github.com/{endpoint}"),
        )
        .env("FRAMECORE_UPDATE_MEDIA", media_type)
        .env("FRAMECORE_UPDATE_OUTPUT", path);
    if bounded(&mut command, Duration::from_secs(35))? != Some(0) {
        return Err("GitHub недоступен. Для приватного репозитория войдите через GitHub CLI с доступом к FrameCore.".into());
    }
    Ok(())
}

fn github_cli() -> Option<PathBuf> {
    let locations = [
        ("ProgramFiles", r"GitHub CLI\gh.exe"),
        ("LOCALAPPDATA", r"Microsoft\WinGet\Links\gh.exe"),
    ];
    locations
        .into_iter()
        .filter_map(|(base, leaf)| Some(PathBuf::from(env::var_os(base)?).join(leaf)))
        .find(|path| path.is_absolute() && path.is_file())
}

fn powershell(script: &str) -> Result<Command, String> {
    let root = env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or("Не удалось найти системный PowerShell.")?;
    let mut command = hidden(root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"));
    command.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    Ok(command)
}

fn hidden(path: PathBuf) -> Command {
    let mut command = Command::new(path);
    command
        .creation_flags(NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn bounded(command: &mut Command, limit: Duration) -> Result<Option<i32>, String> {
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            return Ok(status.code());
        }
        if start.elapsed() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Превышено время ожидания обновления.".into());
        }
        thread::sleep(Duration::from_millis(125));
    }
}
