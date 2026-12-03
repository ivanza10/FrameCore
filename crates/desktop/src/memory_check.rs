use crate::diagnostics::{Memory, memory};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

pub struct ProcessMemory {
    pub name: String,
    pub pid: u32,
    pub bytes: u64,
}

pub struct Snapshot {
    pub memory: Memory,
    pub largest_processes: Vec<ProcessMemory>,
}

pub fn take_snapshot(with_processes: bool) -> Result<Snapshot, String> {
    let memory = memory().ok_or("Windows не вернула сведения о памяти.")?;
    if !with_processes {
        return Ok(Snapshot {
            memory,
            largest_processes: Vec::new(),
        });
    }
    let mut system = System::new().map_err(|error| error.to_string())?;
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_memory(),
    );
    let mut processes = system
        .processes()
        .values()
        .filter_map(|process| {
            let bytes = process.memory();
            (bytes > 0).then(|| ProcessMemory {
                name: process.name().to_string_lossy().into_owned(),
                pid: process.pid().as_u32(),
                bytes,
            })
        })
        .collect::<Vec<_>>();
    processes.sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes).then(a.pid.cmp(&b.pid)));
    processes.truncate(8);
    Ok(Snapshot {
        memory,
        largest_processes: processes,
    })
}
