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
use windows_sys::Win32::{
    Foundation::{ERROR_NOT_ALL_ASSIGNED, GetLastError, LUID, RtlNtStatusToDosError},
    Security::{
        AdjustTokenPrivileges, ImpersonateSelf, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW,
        RevertToSelf, SE_PRIVILEGE_ENABLED, SecurityImpersonation, TOKEN_ADJUST_PRIVILEGES,
        TOKEN_PRIVILEGES, TOKEN_QUERY,
    },
    System::Threading::{GetCurrentThread, OpenThreadToken},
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

pub fn windows_low_memory() -> Option<bool> {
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

#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct StandbyTrim {
    pub available_before_bytes: Option<u64>,
    pub available_after_bytes: Option<u64>,
    pub before_qpc: Option<i64>,
    pub after_qpc: Option<i64>,
}

// SystemMemoryListInformation and MemoryPurgeLowPriorityStandbyList are NT interfaces.
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSetSystemInformation(class: u32, buffer: *mut std::ffi::c_void, length: u32) -> i32;
}

struct ThreadImpersonation;

impl Drop for ThreadImpersonation {
    fn drop(&mut self) {
        unsafe { RevertToSelf() };
    }
}

impl ThreadImpersonation {
    fn with_memory_privilege() -> Result<Self, String> {
        // Enable the privilege on this thread's impersonation token only.
        if unsafe { ImpersonateSelf(SecurityImpersonation) } == 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        let impersonation = Self;
        let mut token = std::ptr::null_mut();
        if unsafe {
            OpenThreadToken(
                GetCurrentThread(),
                TOKEN_QUERY | TOKEN_ADJUST_PRIVILEGES,
                1,
                &mut token,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().to_string());
        }
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let mut luid = LUID::default();
        let privilege = windows_sys::core::w!("SeProfileSingleProcessPrivilege");
        if unsafe { LookupPrivilegeValueW(std::ptr::null(), privilege, &mut luid) } == 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        if unsafe {
            AdjustTokenPrivileges(
                token.as_raw_handle(),
                0,
                &privileges,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error().to_string());
        }
        if unsafe { GetLastError() } == ERROR_NOT_ALL_ASSIGNED {
            return Err("Для очистки кэша RAM нужны права администратора.".into());
        }
        Ok(impersonation)
    }
}

pub fn can_trim_standby() -> bool {
    ThreadImpersonation::with_memory_privilege().is_ok()
}

pub fn trim_low_priority_standby() -> Result<StandbyTrim, String> {
    let _impersonation = ThreadImpersonation::with_memory_privilege()?;
    let available_before_bytes = memory().map(|snapshot| snapshot.available_bytes);
    let before_qpc = crate::diagnostics::qpc().ok();
    const SYSTEM_MEMORY_LIST_INFORMATION: u32 = 80;
    const PURGE_LOW_PRIORITY_STANDBY: u32 = 5;
    let mut command = PURGE_LOW_PRIORITY_STANDBY;
    let status = unsafe {
        NtSetSystemInformation(
            SYSTEM_MEMORY_LIST_INFORMATION,
            (&mut command as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
    };
    if status < 0 {
        return Err(format!(
            "Windows отклонила очистку standby-кэша: {}",
            io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32)
        ));
    }
    Ok(StandbyTrim {
        available_before_bytes,
        before_qpc,
        after_qpc: crate::diagnostics::qpc().ok(),
        available_after_bytes: memory().map(|snapshot| snapshot.available_bytes),
    })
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
