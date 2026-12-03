use crate::diagnostics::{Memory, memory};
use std::{
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
use windows_sys::Win32::System::{
    Memory::{
        CreateMemoryResourceNotification, LowMemoryResourceNotification,
        QueryMemoryResourceNotification,
    },
    ProcessStatus::{K32EmptyWorkingSet, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
    Threading::GetCurrentProcess,
};

pub struct ProcessMemory {
    pub name: String,
    pub pid: u32,
    pub bytes: u64,
    pub private_bytes: u64,
}

pub struct Snapshot {
    pub memory: Memory,
    pub low_memory: Option<bool>,
    pub largest_processes: Vec<ProcessMemory>,
}

pub fn take_snapshot(with_processes: bool) -> Result<Snapshot, String> {
    let memory = memory().ok_or("Windows не вернула сведения о памяти.")?;
    let low_memory = windows_low_memory();
    if !with_processes {
        return Ok(Snapshot {
            memory,
            low_memory,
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
                private_bytes: process.virtual_memory(),
            })
        })
        .collect::<Vec<_>>();
    processes.sort_unstable_by(|a, b| {
        b.private_bytes
            .cmp(&a.private_bytes)
            .then(b.bytes.cmp(&a.bytes))
            .then(a.pid.cmp(&b.pid))
    });
    processes.truncate(8);
    Ok(Snapshot {
        memory,
        low_memory,
        largest_processes: processes,
    })
}

fn windows_low_memory() -> Option<bool> {
    let handle = unsafe { CreateMemoryResourceNotification(LowMemoryResourceNotification) };
    if handle.is_null() {
        return None;
    }
    // This notification owns a handle. It is read once and closed with the snapshot.
    let notification = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut low = 0;
    (unsafe { QueryMemoryResourceNotification(notification.as_raw_handle(), &mut low) } != 0)
        .then_some(low != 0)
}

pub struct OwnTrim {
    pub resident_before_bytes: u64,
    pub resident_after_bytes: u64,
    pub available_delta_bytes: Option<i128>,
}

pub fn trim_own_working_set() -> io::Result<OwnTrim> {
    let process = unsafe { GetCurrentProcess() };
    let resident = || {
        let length = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let mut counters = PROCESS_MEMORY_COUNTERS_EX {
            cb: length,
            ..Default::default()
        };
        // PSAPI accepts this extended structure when cb includes the extra field.
        if unsafe {
            K32GetProcessMemoryInfo(
                process,
                (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
                length,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(counters.WorkingSetSize as u64)
    };
    let before = resident()?;
    let available_before = memory().map(|sample| sample.available_bytes);
    // Only the FrameCore pseudo-handle is accepted. No other process is opened for writes.
    if unsafe { K32EmptyWorkingSet(process) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let after = resident()?;
    let available_after = memory().map(|sample| sample.available_bytes);
    Ok(OwnTrim {
        resident_before_bytes: before,
        resident_after_bytes: after,
        available_delta_bytes: available_before
            .zip(available_after)
            .map(|(before, after)| i128::from(after) - i128::from(before)),
    })
}
