use crate::booster;
use serde::Serialize;
use std::{
    io::{self, Write},
    mem::size_of,
    path::Path,
    ptr,
};
use sysinfo::{Gpus, ProcessRefreshKind, ProcessesToUpdate, System};
use windows_sys::{
    Win32::System::{
        Performance::{
            PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE,
            PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
            PdhGetFormattedCounterValue, PdhOpenQueryW, QueryPerformanceCounter,
            QueryPerformanceFrequency,
        },
        ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION},
    },
    w,
};

struct Counters {
    query: PDH_HQUERY,
    read: PDH_HCOUNTER,
    write: PDH_HCOUNTER,
    latency: PDH_HCOUNTER,
    pages: PDH_HCOUNTER,
}

impl Counters {
    fn open() -> Option<Self> {
        let mut query = ptr::null_mut();
        // Open a read-only query on the local machine.
        if unsafe { PdhOpenQueryW(ptr::null(), 0, &mut query) } != 0 {
            return None;
        }
        let add = |path| {
            let mut handle = ptr::null_mut();
            // The input paths are static, nul-terminated UTF-16 strings.
            if unsafe { PdhAddEnglishCounterW(query, path, 0, &mut handle) } == 0 {
                handle
            } else {
                ptr::null_mut()
            }
        };
        Some(Self {
            query,
            read: add(w!(r"\PhysicalDisk(_Total)\Disk Read Bytes/sec")),
            write: add(w!(r"\PhysicalDisk(_Total)\Disk Write Bytes/sec")),
            latency: add(w!(r"\PhysicalDisk(_Total)\Avg. Disk sec/Transfer")),
            pages: add(w!(r"\Memory\Pages Input/sec")),
        })
    }

    fn collect(&self) -> bool {
        // The query remains open and owned by self.
        unsafe { PdhCollectQueryData(self.query) == 0 }
    }
}

impl Drop for Counters {
    fn drop(&mut self) {
        // Closing the query also frees its counters.
        unsafe { PdhCloseQuery(self.query) };
    }
}

fn counter(handle: PDH_HCOUNTER) -> Option<f64> {
    if handle.is_null() {
        return None;
    }
    let mut value = PDH_FMT_COUNTERVALUE::default();
    // PDH_FMT_DOUBLE selects the doubleValue member only for a valid result.
    let status =
        unsafe { PdhGetFormattedCounterValue(handle, PDH_FMT_DOUBLE, ptr::null_mut(), &mut value) };
    if status != 0 || !matches!(value.CStatus, PDH_CSTATUS_NEW_DATA | PDH_CSTATUS_VALID_DATA) {
        return None;
    }
    let number = unsafe { value.Anonymous.doubleValue };
    (number.is_finite() && number >= 0.0).then_some(number)
}

#[derive(Serialize)]
pub(crate) struct Memory {
    pub total_physical_bytes: u64,
    pub available_bytes: u64,
    pub commit_bytes: u64,
    pub commit_limit_bytes: u64,
}

pub(crate) fn memory() -> Option<Memory> {
    let len = size_of::<PERFORMANCE_INFORMATION>() as u32;
    let mut value = PERFORMANCE_INFORMATION {
        cb: len,
        ..Default::default()
    };
    // Windows writes a PERFORMANCE_INFORMATION struct on success.
    if unsafe { K32GetPerformanceInfo(&mut value, len) } == 0 {
        return None;
    }
    let bytes = |pages: usize| (pages as u64).saturating_mul(value.PageSize as u64);
    Some(Memory {
        total_physical_bytes: bytes(value.PhysicalTotal),
        available_bytes: bytes(value.PhysicalAvailable),
        commit_bytes: bytes(value.CommitTotal),
        commit_limit_bytes: bytes(value.CommitLimit),
    })
}

pub(crate) fn qpc() -> io::Result<i64> {
    let mut ticks = 0;
    // The pointer is valid for one signed 64-bit counter value.
    if unsafe { QueryPerformanceCounter(&mut ticks) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ticks)
}

#[derive(Serialize)]
struct ProcessSample {
    pid: u32,
    start_time_unix_s: u64,
    executable_name: String,
    cpu_percent_one_logical_core: f32,
    working_set_bytes: Option<u64>,
    private_commit_bytes: Option<u64>,
    io_read_bytes_per_second: f64,
    io_write_bytes_per_second: f64,
}

impl ProcessSample {
    fn io_total(&self) -> f64 {
        self.io_read_bytes_per_second + self.io_write_bytes_per_second
    }
}

#[derive(Serialize)]
struct GpuSample {
    name: String,
    summed_engine_usage_percent: Option<f32>,
    dedicated_memory_total_bytes: Option<u64>,
}

#[derive(Serialize)]
struct Sample {
    from_qpc: i64,
    through_qpc: i64,
    cpu_percent: f32,
    busiest_logical_cpu_percent: Option<f32>,
    memory: Option<Memory>,
    physical_disk_read_bytes_per_second: Option<f64>,
    physical_disk_write_bytes_per_second: Option<f64>,
    physical_disk_average_transfer_ms: Option<f64>,
    memory_pages_read_per_second: Option<f64>,
    gpu_adapters: Vec<GpuSample>,
    processes: Vec<ProcessSample>,
}

#[derive(Serialize)]
struct Report {
    schema_version: u8,
    qpc_ticks_per_second: i64,
    game_pid: u32,
    power_plan_at_start: Option<String>,
    power_plan_at_end: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    standby_experiment: Option<Result<crate::memory_check::StandbyTrim, String>>,
    samples: Vec<Sample>,
}

pub struct Recorder {
    report: Report,
    system: System,
    gpus: Option<Gpus>,
    counters: Option<Counters>,
    previous_qpc: i64,
}

impl Recorder {
    pub fn median_available_memory(&self) -> Option<u64> {
        let mut bytes: Vec<_> = self
            .report
            .samples
            .iter()
            .filter_map(|sample| sample.memory.as_ref().map(|memory| memory.available_bytes))
            .collect();
        if bytes.is_empty() {
            return None;
        }
        bytes.sort_unstable();
        let middle = bytes.len() / 2;
        Some(u64::midpoint(bytes[(bytes.len() - 1) / 2], bytes[middle]))
    }

    pub fn new(game_pid: u32) -> Result<Self, String> {
        let mut frequency = 0;
        // The pointer is valid for one signed 64-bit frequency value.
        if unsafe { QueryPerformanceFrequency(&mut frequency) } == 0 || frequency <= 0 {
            return Err("Не удалось получить частоту системного таймера.".into());
        }
        let mut system = System::new().map_err(|err| err.to_string())?;
        let counters = Counters::open();
        let gpus = Gpus::new_with_refreshed_list().ok();
        let previous_qpc = qpc().map_err(|err| err.to_string())?;
        refresh(&mut system);
        if let Some(counters) = &counters {
            counters.collect();
        }
        Ok(Self {
            report: Report {
                schema_version: 1,
                qpc_ticks_per_second: frequency,
                game_pid,
                power_plan_at_start: booster::current_plan_name().ok(),
                power_plan_at_end: None,
                standby_experiment: None,
                samples: Vec::new(),
            },
            system,
            gpus,
            counters,
            previous_qpc,
        })
    }

    pub fn sample(&mut self) -> io::Result<()> {
        let through_qpc = qpc()?;
        let elapsed =
            (through_qpc - self.previous_qpc) as f64 / self.report.qpc_ticks_per_second as f64;
        if elapsed <= 0.0 {
            return Ok(());
        }
        refresh(&mut self.system);
        let counters = self.counters.as_ref().filter(|query| query.collect());
        if let Some(gpus) = &mut self.gpus {
            gpus.refresh(true);
        }
        let processes = self
            .system
            .processes()
            .values()
            .filter(|p| p.pid().as_u32() != 0)
            .map(|p| {
                let io = p.disk_usage();
                let working_set = p.memory();
                let private_commit = p.virtual_memory();
                ProcessSample {
                    pid: p.pid().as_u32(),
                    start_time_unix_s: p.start_time(),
                    executable_name: p.name().to_string_lossy().into_owned(),
                    cpu_percent_one_logical_core: p.cpu_usage(),
                    working_set_bytes: (working_set != 0).then_some(working_set),
                    private_commit_bytes: (private_commit != 0).then_some(private_commit),
                    io_read_bytes_per_second: io.read_bytes as f64 / elapsed,
                    io_write_bytes_per_second: io.written_bytes as f64 / elapsed,
                }
            })
            .collect();

        self.report.samples.push(Sample {
            from_qpc: self.previous_qpc,
            through_qpc,
            cpu_percent: self.system.global_cpu_usage(),
            busiest_logical_cpu_percent: self
                .system
                .cpus()
                .iter()
                .map(|cpu| cpu.usage())
                .max_by(f32::total_cmp),
            memory: memory(),
            physical_disk_read_bytes_per_second: counters.and_then(|query| counter(query.read)),
            physical_disk_write_bytes_per_second: counters.and_then(|query| counter(query.write)),
            physical_disk_average_transfer_ms: counters
                .and_then(|query| counter(query.latency))
                .map(|s| s * 1000.0),
            memory_pages_read_per_second: counters.and_then(|query| counter(query.pages)),
            gpu_adapters: self
                .gpus
                .iter()
                .flat_map(|gpus| gpus.iter())
                .map(|gpu| GpuSample {
                    name: gpu.model().unwrap_or("Графический адаптер").to_owned(),
                    summed_engine_usage_percent: gpu.usage(),
                    dedicated_memory_total_bytes: gpu.total_memory(),
                })
                .collect(),
            processes: top_processes(processes, self.report.game_pid),
        });
        self.previous_qpc = through_qpc;
        Ok(())
    }

    pub fn save(mut self, path: &Path) -> io::Result<()> {
        if self.report.samples.is_empty() {
            return Err(io::Error::other(
                "Недостаточно данных для диагностики нагрузки.",
            ));
        }
        self.report.power_plan_at_end = booster::current_plan_name().ok();
        let mut file = tempfile::NamedTempFile::new_in(path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Отсутствует папка для диагностики",
            )
        })?)?;
        let mut writer = io::BufWriter::new(file.as_file_mut());
        serde_json::to_writer(&mut writer, &self.report)?;
        writer.flush()?;
        drop(writer);
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    }

    pub fn record_standby(
        &mut self,
        outcome: Option<Result<crate::memory_check::StandbyTrim, String>>,
    ) {
        self.report.standby_experiment = outcome;
    }
}

fn refresh(system: &mut System) {
    system.refresh_cpu_usage();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cpu()
            .with_memory()
            .with_disk_usage(),
    );
}

fn top_processes(mut samples: Vec<ProcessSample>, game_pid: u32) -> Vec<ProcessSample> {
    const TOP: usize = 5;
    samples.sort_unstable_by(|a, b| {
        b.cpu_percent_one_logical_core
            .total_cmp(&a.cpu_percent_one_logical_core)
            .then(a.pid.cmp(&b.pid))
    });
    let count = TOP.min(samples.len());
    let mut selected = samples.drain(..count).collect::<Vec<_>>();
    samples.sort_unstable_by(|a, b| {
        b.io_total()
            .total_cmp(&a.io_total())
            .then(a.pid.cmp(&b.pid))
    });
    selected.extend(samples.drain(..TOP.min(samples.len())));
    samples.sort_unstable_by(|a, b| {
        b.private_commit_bytes
            .cmp(&a.private_commit_bytes)
            .then(a.pid.cmp(&b.pid))
    });
    let memory_count = samples
        .iter()
        .take(TOP)
        .take_while(|sample| sample.private_commit_bytes.is_some())
        .count();
    selected.extend(samples.drain(..memory_count));
    if let Some(game) = samples.into_iter().find(|sample| sample.pid == game_pid) {
        selected.push(game);
    }
    selected
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{thread, time::Duration};

    #[test]
    fn report_preserves_qpc_interval_and_game_process() -> Result<(), Box<dyn std::error::Error>> {
        let pid = std::process::id();
        let mut recorder = Recorder::new(pid)?;
        thread::sleep(Duration::from_millis(300));
        recorder.sample()?;

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.system.json");
        recorder.save(&path)?;
        let report: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
        let sample = &report["samples"][0];
        let from = sample["from_qpc"].as_i64().unwrap();
        let through = sample["through_qpc"].as_i64().unwrap();
        assert!(through > from);
        assert!(report["qpc_ticks_per_second"].as_i64().unwrap() > 0);
        assert_eq!(report["game_pid"].as_u64(), Some(u64::from(pid)));
        assert!(
            sample["processes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|process| process["pid"].as_u64() == Some(u64::from(pid)))
        );
        Ok(())
    }
}
