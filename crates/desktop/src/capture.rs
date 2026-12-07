use crate::{catalog::data_dir, diagnostics, memory_check, watch};
use framecore_metrics::{Capture, read_capture};
use std::{
    env, fs,
    io::{Read, Seek, SeekFrom},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct Benchmark {
    pub name: String,
    pub executable: PathBuf,
    pub pid: u32,
    pub csv: PathBuf,
    pub capture: Capture,
    pub diagnostics: Option<Result<PathBuf, String>>,
    pub median_available_memory: Option<u64>,
    pub standby_trim: Option<Result<memory_check::StandbyTrim, String>>,
    pub cancelled: bool,
}

pub fn packaged_presentmon() -> Option<PathBuf> {
    let binary = env::current_exe().ok()?;
    let path = binary.parent()?.join("PresentMon-2.6.0-x64.exe");
    path.is_file().then_some(path)
}

fn find_target(executable: &Path) -> Result<u32, String> {
    let target = watch::Target::new(String::new(), executable).map_err(|err| err.to_string())?;
    let sessions =
        watch::running(&[target]).map_err(|err| format!("Список процессов недоступен: {err}"))?;
    match sessions.as_slice() {
        [session] => Ok(session.pid),
        [] => Err("Игра с указанным файлом .exe не запущена. Запустите игру и проверьте её путь в Диспетчере задач.".into()),
        _ => Err("Запущено несколько экземпляров игры с этим EXE.".into()),
    }
}

pub fn run(
    name: String,
    executable: PathBuf,
    presentmon: PathBuf,
    seconds: u64,
    collect_diagnostics: bool,
    trim_standby: bool,
    cancel: &AtomicBool,
) -> Result<Benchmark, String> {
    let presentmon = presentmon
        .canonicalize()
        .map_err(|err| format!("PresentMon: {err}"))?;
    let executable = executable.canonicalize().map_err(|err| err.to_string())?;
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
    // Initialize system counters before starting the timed trace.
    let mut recorder = collect_diagnostics.then(|| diagnostics::Recorder::new(pid));
    if cancel.load(Ordering::Relaxed) {
        return Err("Запись отменена до запуска PresentMon.".into());
    }
    let mut command = Command::new(&presentmon);
    command.arg("--qpc_time");
    let mut child = command
        .args(["--process_id", &pid.to_string(), "--v1_metrics"])
        .arg("--output_file")
        .arg(&path)
        .args([
            "--timed",
            &seconds.to_string(),
            "--terminate_after_timed",
            "--terminate_on_proc_exit",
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
    let mut deadline = Instant::now() + Duration::from_secs(seconds + 20);
    let interval = Duration::from_secs(1);
    let mut next_sample = Instant::now() + interval;
    let trim_at = Instant::now() + Duration::from_secs(5);
    let mut standby_trim = None;
    let mut stop = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < deadline => {}
            result => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(match result {
                    Err(err) => format!("Ошибка при завершении замера (PresentMon): {err}"),
                    _ if stop.is_some() => "Не удалось остановить запись FPS.".into(),
                    _ => {
                        "Замер остановлен, потому что PresentMon не завершил запись вовремя.".into()
                    }
                });
            }
        }
        if stop.is_none() && cancel.load(Ordering::Relaxed) {
            // Stop only the uniquely named trace that this capture started, allowing it to flush the CSV.
            match Command::new(&presentmon)
                .args(["--terminate_existing_session", "--session_name", &session])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
            {
                Ok(helper) => {
                    stop = Some(helper);
                    deadline = deadline.min(Instant::now() + Duration::from_secs(6));
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(format!("Не удалось остановить запись FPS: {err}"));
                }
            }
        }
        if stop.is_none() && Instant::now() >= next_sample {
            if let Some(Ok(sampler)) = &mut recorder
                && let Err(err) = sampler.sample()
            {
                recorder = Some(Err(err.to_string()));
            }
            next_sample = Instant::now() + interval;
        }
        if trim_standby
            && stop.is_none()
            && standby_trim.is_none()
            && !cancel.load(Ordering::Relaxed)
            && Instant::now() >= trim_at
        {
            standby_trim = Some(memory_check::trim_low_priority_standby());
        }
        thread::sleep(Duration::from_millis(100));
    };
    let cancelled = stop.is_some();
    if let Some(mut helper) = stop
        && matches!(helper.try_wait(), Ok(None) | Err(_))
    {
        let _ = helper.kill();
        let _ = helper.wait();
    }
    let status = status?;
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
    let median_available_memory = recorder
        .as_ref()
        .and_then(|sampler| sampler.as_ref().ok()?.median_available_memory());
    let diagnostics = recorder.map(|sampler| {
        let path = path.with_extension("system.json");
        sampler.and_then(|mut sampler| {
            sampler.record_standby(standby_trim.clone());
            sampler
                .save(&path)
                .map(|()| path)
                .map_err(|err| err.to_string())
        })
    });
    let csv = fs::File::open(&path).map_err(|err| {
        if cancelled && err.kind() == std::io::ErrorKind::NotFound {
            "Замер остановлен до записи первого кадра.".into()
        } else {
            format!("Не удалось открыть CSV: {err}")
        }
    })?;
    let capture =
        read_capture(csv, pid).map_err(|err| format!("{err}\nCSV: {}", path.display()))?;
    Ok(Benchmark {
        name,
        executable,
        pid,
        csv: path,
        capture,
        diagnostics,
        median_available_memory,
        standby_trim,
        cancelled,
    })
}
