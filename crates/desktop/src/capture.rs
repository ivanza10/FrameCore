use crate::catalog::data_dir;
use framecore_metrics::{Capture, read_capture};
use std::{
    env, fs,
    io::{Read, Seek, SeekFrom},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct Benchmark {
    pub name: String,
    pub pid: u32,
    pub csv: PathBuf,
    pub capture: Capture,
}

pub fn packaged_presentmon() -> Option<PathBuf> {
    let binary = env::current_exe().ok()?;
    let path = binary.parent()?.join("PresentMon-2.6.0-x64.exe");
    path.is_file().then_some(path)
}

fn find_target(executable: &Path) -> Result<u32, String> {
    let selected = executable.canonicalize().map_err(|err| err.to_string())?;
    let mut system = System::new().map_err(|err| format!("Список процессов недоступен: {err}"))?;
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::Always),
    );
    let filename = selected
        .file_name()
        .ok_or("Не удалось определить имя EXE.")?;
    let mut matches = system.processes().iter().filter_map(|(pid, process)| {
        if !process.name().eq_ignore_ascii_case(filename) {
            return None;
        }
        let path = process.exe()?;
        let actual = path.canonicalize().ok()?;
        // Compare file identity after Windows has resolved path aliases.
        (actual == selected).then_some(pid.as_u32())
    });
    let pid = matches.next().ok_or(
        "Процесс с этим путём EXE не найден. Запустите игру и укажите игровой EXE, который виден в Диспетчере задач."
    )?;
    if matches.next().is_some() {
        return Err("Запущено несколько экземпляров игры с этим EXE.".into());
    }
    Ok(pid)
}

pub fn run(
    name: String,
    executable: PathBuf,
    presentmon: PathBuf,
    seconds: u64,
) -> Result<Benchmark, String> {
    let presentmon = presentmon
        .canonicalize()
        .map_err(|err| format!("PresentMon: {err}"))?;
    let pid = find_target(&executable)?;
    let captures = data_dir().map_err(|err| err.to_string())?.join("captures");
    fs::create_dir_all(&captures).map_err(|err| err.to_string())?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|err| err.to_string())?
        .as_nanos();
    let session = format!("FrameCore-{}-{now}", std::process::id());
    let path = captures.join(format!("{session}-{pid}.csv"));

    let mut diagnostic = tempfile::tempfile_in(&captures).map_err(|err| err.to_string())?;
    let output = diagnostic.try_clone().map_err(|err| err.to_string())?;
    let errors = diagnostic.try_clone().map_err(|err| err.to_string())?;
    let mut child = Command::new(presentmon)
        .args(["--process_id", &pid.to_string(), "--v1_metrics"])
        .arg("--output_file")
        .arg(&path)
        .args([
            "--timed",
            &seconds.to_string(),
            "--terminate_after_timed",
            "--no_console_stats",
            "--session_name",
            &session,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::from(output))
        .stderr(Stdio::from(errors))
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|err| format!("Не удалось запустить PresentMon: {err}"))?;
    let deadline = Instant::now() + Duration::from_secs(seconds + 20);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(250)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(match result {
                    Err(err) => format!("Ошибка ожидания PresentMon: {err}"),
                    _ => "PresentMon превысил время ожидания. Захват остановлен.".into(),
                });
            }
        }
    };
    if !status.success() {
        let mut output = Vec::new();
        if diagnostic.seek(SeekFrom::Start(0)).is_ok() {
            let _ = diagnostic.take(4096).read_to_end(&mut output);
        }
        return Err(format!(
            "PresentMon завершился с ошибкой ({status}). {}",
            String::from_utf8_lossy(&output).trim()
        ));
    }
    let csv = fs::File::open(&path).map_err(|err| format!("Не удалось открыть CSV: {err}"))?;
    let capture =
        read_capture(csv, pid).map_err(|err| format!("{err}\nCSV: {}", path.display()))?;
    Ok(Benchmark {
        name,
        pid,
        csv: path,
        capture,
    })
}
