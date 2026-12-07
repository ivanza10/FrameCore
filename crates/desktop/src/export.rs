use crate::comparison::Series;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};
use zip::{ZipWriter, write::SimpleFileOptions};

// Preserve the numeric PresentMon v1 observations. Omit free text, unknown columns and other PIDs.
fn frames(path: &Path, pid: u32) -> io::Result<Vec<u8>> {
    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_path(path)?;
    let names = reader.headers()?.clone();
    let fields = [
        "ProcessID",
        "SwapChainAddress",
        "SyncInterval",
        "PresentFlags",
        "AllowsTearing",
        "Dropped",
        "TimeInSeconds",
        "QPCTime",
        "msInPresentAPI",
        "msBetweenPresents",
        "msUntilRenderComplete",
        "msUntilDisplayed",
        "msBetweenDisplayChange",
        "msFlipDelay",
        "msUntilRenderStart",
        "msGPUActive",
        "msSinceInput",
    ];
    let columns: Vec<_> = names
        .iter()
        .enumerate()
        .filter(|(_, name)| fields.iter().any(|f| f.eq_ignore_ascii_case(name)))
        .collect();
    let index = names
        .iter()
        .position(|v| v.eq_ignore_ascii_case("ProcessID"))
        .ok_or_else(|| io::Error::other("CSV без PID"))?;
    let mut out = csv::Writer::from_writer(Vec::new());
    out.write_record(columns.iter().map(|(_, s)| s))?;
    for row in reader.records() {
        let row = row?;
        if row[index].parse::<u32>() != Ok(pid) {
            continue;
        }
        out.write_record(columns.iter().map(|(i, _)| {
            let value = &row[*i];
            if value.parse::<f64>().is_ok()
                || value
                    .strip_prefix("0x")
                    .is_some_and(|hex| hex.bytes().all(|c| c.is_ascii_hexdigit()))
            {
                value
            } else {
                ""
            }
        }))?;
    }
    out.into_inner().map_err(|e| e.into_error())
}

fn numeric_fields(value: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|&key| {
                value
                    .get(key)
                    .filter(|v| v.is_number() || v.is_null())
                    .map(|v| (key.to_owned(), v.clone()))
            })
            .collect(),
    )
}

fn system(path: &Path) -> io::Result<Value> {
    let source: Value = serde_json::from_reader(fs::File::open(path)?)?;
    let mut result = numeric_fields(
        &source,
        &["schema_version", "game_pid", "qpc_ticks_per_second"],
    );
    let plan = |key: &str| -> Value {
        match source.get(key).and_then(Value::as_str) {
            Some(
                name @ ("Razer Cortex Power Plan"
                | "Balanced"
                | "High performance"
                | "Power saver"
                | "Сбалансированная"
                | "Высокая производительность"
                | "Экономия энергии"),
            ) => json!(name),
            Some(_) => json!("Другая схема"),
            None => Value::Null,
        }
    };
    result["power_plan_at_start"] = plan("power_plan_at_start");
    result["power_plan_at_end"] = plan("power_plan_at_end");
    let samples = source["samples"]
        .as_array()
        .ok_or_else(|| io::Error::other("JSON без системных выборок"))?;
    result["samples"] = Value::Array(
        samples
            .iter()
            .map(|sample| {
                let mut item = numeric_fields(
                    sample,
                    &[
                        "from_qpc",
                        "through_qpc",
                        "cpu_percent",
                        "busiest_logical_cpu_percent",
                        "physical_disk_read_bytes_per_second",
                        "physical_disk_write_bytes_per_second",
                        "physical_disk_average_transfer_ms",
                        "memory_pages_read_per_second",
                    ],
                );
                item["memory"] = numeric_fields(
                    &sample["memory"],
                    &[
                        "total_physical_bytes",
                        "available_bytes",
                        "commit_bytes",
                        "commit_limit_bytes",
                    ],
                );
                if let Some(gpus) = sample["gpu_adapters"].as_array() {
                    item["gpu_adapters"] = Value::Array(
                        gpus.iter()
                            .map(|g| {
                                numeric_fields(
                                    g,
                                    &[
                                        "summed_engine_usage_percent",
                                        "dedicated_memory_total_bytes",
                                    ],
                                )
                            })
                            .collect(),
                    );
                }
                item
            })
            .collect(),
    );
    if let Some(trim) = source.pointer("/standby_experiment/Ok") {
        result["standby_trim"] = numeric_fields(
            trim,
            &[
                "before_qpc",
                "after_qpc",
                "available_before_bytes",
                "available_after_bytes",
            ],
        );
    }
    Ok(result)
}

pub fn save(dir: &Path, series: &Series, scene: &str) -> io::Result<PathBuf> {
    let captures = dir.join("captures").canonicalize()?;
    let folder = dir.join("exports");
    fs::create_dir_all(&folder)?;
    let mut file = tempfile::NamedTempFile::new_in(&folder)?;
    let mut archive = ZipWriter::new(file.as_file_mut());
    let mut add = |name: &str, data: &[u8]| -> io::Result<()> {
        archive.start_file(
            name,
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
        )?;
        archive.write_all(data)
    };
    let mut runs = Vec::new();
    let mut report = format!(
        "FrameCore {}\n{}\nИнтервалы между вызовами Present. Low = 1000 / среднее время худшей доли кадров.\n",
        series.conditions.version, scene
    );
    for (i, run) in series.runs.iter().enumerate() {
        let path = run.csv.canonicalize()?;
        if path.parent() != Some(&captures) {
            return Err(io::Error::other("CSV находится вне папки замеров."));
        }
        let pid = path
            .file_stem()
            .and_then(|v| v.to_str())
            .and_then(|s| s.rsplit('-').next())
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| io::Error::other("Не удалось определить PID исходной записи."))?;
        let data = frames(&path, pid)?;
        let metrics = framecore_metrics::read_capture(&data[..], pid).map_err(io::Error::other)?;
        let base = format!("run-{:02}", i + 1);
        add(&format!("{base}.csv"), &data)?;
        if series.conditions.diagnostics {
            let path = path.with_extension("system.json").canonicalize()?;
            if path.parent() != Some(&captures) {
                return Err(io::Error::other("JSON находится вне папки замеров."));
            }
            add(
                &format!("{base}.system.json"),
                &serde_json::to_vec(&system(&path)?)?,
            )?;
        }
        let profile = run.profile.label();
        let settings=run.framecore.as_ref().map(|a|json!({"power_active":a.power_active,"adaptive_background":a.adaptive_background,"game_runtime":a.game_runtime,"sync_profile":a.sync_profile,"efficiency":a.efficiency,"memory_priority":a.memory_priority,"close_allowed_count":a.closing_apps.len(),"pause_windows_search":a.pause_windows_search}));
        runs.push(json!({"file":base,"profile":profile,"settings":settings,"events":run.events,"lowered_at_start":run.lowered_at_start,"average_fps":metrics.average_fps,"p99_ms":metrics.p99_ms,"low_1":metrics.low_1_fps,"low_01":metrics.low_01_fps,"frames_50_per_min":metrics.slow_frames_per_minute(),"frames_100_per_min":metrics.severe_per_minute}));
        report += &format!(
            "{} · {} · {:.1} FPS · 1% low {:.1} · p99 {:.2} мс · ≥50 мс/мин {:.1} · ≥100 мс/мин {:.1}\n",
            base,
            profile,
            metrics.average_fps,
            run.low_fps,
            metrics.p99_ms,
            metrics.slow_frames_per_minute(),
            metrics.severe_per_minute
        );
    }
    if let Some(verdict) = series.paired() {
        report += &verdict;
    }
    add("report.txt", report.as_bytes())?;
    let pm = if series
        .conditions
        .presentmon
        .file_name()
        .is_some_and(|v| v == "PresentMon-2.6.0-x64.exe")
    {
        "2.6.0 (по имени файла)"
    } else {
        "неизвестна"
    };
    add(
        "series.json",
        &serde_json::to_vec_pretty(
            &json!({"schema":1,"scene":scene,"framecore":series.conditions.version,"game_version":null,"presentmon":pm,"seconds":series.conditions.seconds,"diagnostics":series.conditions.diagnostics,"runs":runs,"excluded":series.excluded}),
        )?,
    )?;
    archive.finish()?;
    file.as_file().sync_all()?;
    let path = folder.join(format!(
        "FrameCore-analysis-{}.zip",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos()
    ));
    file.persist_noclobber(&path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::comparison::{Conditions, Journal, Profile, Run};
    use std::io::Read;
    #[test]
    fn legacy_journal_and_diagnostics_export_without_local_identifiers() {
        let dir = tempfile::tempdir().unwrap();
        let captures = dir.path().join("captures");
        fs::create_dir(&captures).unwrap();
        let path = captures.join("FrameCore-1-2-45.csv");
        let capture = "C:/Users/PRIVATE_NAME/game.exe,45,0x001,10\n".repeat(6000);
        fs::write(
            &path,
            format!("Application,ProcessID,SwapChainAddress,msBetweenPresents\n{capture}"),
        )
        .unwrap();
        fs::write(path.with_extension("system.json"),r#"{"game_pid":45,"power_plan_at_start":"PRIVATE_NAME","power_plan_at_end":"High performance","samples":[{"memory_pages_read_per_second":12,"processes":[{"executable_name":"PRIVATE_NAME"}],"gpu_adapters":[{"name":"PRIVATE_NAME"}]}]}"#).unwrap();
        let conditions = Conditions {
            executable: "/PRIVATE_NAME/game.exe".into(),
            presentmon: "/PRIVATE_NAME/pm.exe".into(),
            seconds: 60,
            diagnostics: true,
            version: "0.7.0".into(),
        };
        let run = Run {
            profile: Profile::QuickFrameCore,
            csv: path,
            events: vec![],
            average_fps: 100.,
            low_fps: 100.,
            slow_per_minute: 0.,
            available_memory_bytes: None,
            framecore: None,
            lowered_at_start: 0,
            trim_available_bytes: None,
        };
        Journal::append(dir.path(), "Таможня".into(), conditions.clone(), run).unwrap();
        let journal_path = dir.path().join("comparison-series.json");
        let mut old: Value = serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
        let series = old["series"]["Таможня"].as_object_mut().unwrap();
        series.remove("first_profile");
        series.remove("excluded");
        series["runs"][0].as_object_mut().unwrap().remove("events");
        fs::write(&journal_path, serde_json::to_vec(&old).unwrap()).unwrap();
        let journal = Journal::exclude(
            dir.path(),
            "Таможня".into(),
            conditions,
            Profile::QuickLeanFps,
            "Прогон остановлен",
        )
        .unwrap();
        let archive = save(dir.path(), journal.get("Таможня").unwrap(), "Таможня").unwrap();
        let mut zip = zip::ZipArchive::new(fs::File::open(archive).unwrap()).unwrap();
        assert_eq!(zip.len(), 4);
        for name in [
            "series.json",
            "report.txt",
            "run-01.csv",
            "run-01.system.json",
        ] {
            let mut data = String::new();
            zip.by_name(name)
                .unwrap()
                .read_to_string(&mut data)
                .unwrap();
            assert!(!data.contains("PRIVATE_NAME"));
            if name == "run-01.system.json" {
                let report: Value = serde_json::from_str(&data).unwrap();
                assert_eq!(report["power_plan_at_start"], "Другая схема");
                assert_eq!(report["power_plan_at_end"], "High performance");
            }
            if name == "series.json" {
                assert!(data.contains("Прогон остановлен"));
            }
        }
    }
}
