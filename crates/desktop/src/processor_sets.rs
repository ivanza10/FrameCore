use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io, mem::size_of, ptr, sync::OnceLock};
use windows_sys::Win32::{
    Foundation::HANDLE,
    System::{
        SystemInformation::{
            CACHE_RELATIONSHIP, CpuSetInformation, GROUP_AFFINITY,
            GetLogicalProcessorInformationEx, GetSystemCpuSetInformation, RelationCache,
            SYSTEM_CPU_SET_INFORMATION, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
        },
        Threading::{GetProcessDefaultCpuSets, SetProcessDefaultCpuSets},
    },
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum Cores {
    #[default]
    All,
    VCache,
    Performance,
}

#[derive(Default)]
struct Topology {
    cache: Option<Vec<u32>>,
    performance: Option<Vec<u32>>,
}

pub fn ids(cores: Cores) -> Option<&'static [u32]> {
    static TOPOLOGY: OnceLock<Topology> = OnceLock::new();
    if cores == Cores::All {
        return None;
    }
    let topology = TOPOLOGY.get_or_init(topology);
    match cores {
        Cores::All => None,
        Cores::VCache => topology.cache.as_deref(),
        Cores::Performance => topology.performance.as_deref(),
    }
}

fn table(query: impl Fn(*mut u8, &mut u32) -> bool) -> Option<Vec<u8>> {
    let mut length = 0;
    query(ptr::null_mut(), &mut length);
    if length == 0 || length > 4 * 1024 * 1024 {
        return None;
    }
    let mut storage = vec![0_u64; (length as usize).div_ceil(8)];
    if !query(storage.as_mut_ptr().cast(), &mut length) || length as usize > storage.len() * 8 {
        return None;
    }
    // Win32 wrote at most length bytes into the initialized aligned buffer.
    Some(unsafe { std::slice::from_raw_parts(storage.as_ptr().cast(), length as usize) }.to_vec())
}

fn records(mut table: &[u8], size_offset: usize) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        let header = table.get(size_offset..size_offset + 4)?;
        let size = u32::from_ne_bytes(header.try_into().ok()?) as usize;
        if size < 8 || size > table.len() {
            return None;
        }
        let (record, rest) = table.split_at(size);
        table = rest;
        Some(record)
    })
}

fn topology() -> Topology {
    let Some(table_bytes) = table(|output, length| {
        (unsafe { GetSystemCpuSetInformation(output.cast(), *length, length, ptr::null_mut(), 0) })
            != 0
    }) else {
        return Topology::default();
    };
    let cpus: Vec<_> = records(&table_bytes, 0)
        .filter_map(|record| {
            if record.len() < size_of::<SYSTEM_CPU_SET_INFORMATION>() {
                return None;
            }
            // Each record can be variably aligned. Read only the fixed CPU-set part.
            let record = unsafe {
                record
                    .as_ptr()
                    .cast::<SYSTEM_CPU_SET_INFORMATION>()
                    .read_unaligned()
            };
            if record.Type != CpuSetInformation {
                return None;
            }
            Some(unsafe { record.Anonymous.CpuSet })
        })
        .collect();
    let mut result = Topology::default();
    let choose = |scores: Vec<(u32, u32)>, cache: bool| {
        let low = scores.iter().map(|(_, score)| *score).min()?;
        let high = scores.iter().map(|(_, score)| *score).max()?;
        if low == high || cache && (low == 0 || high < low.saturating_mul(2)) {
            return None;
        }
        let mut selected: Vec<_> = scores
            .iter()
            .filter(|(_, score)| *score == high)
            .map(|(id, _)| *id)
            .collect();
        selected.sort_unstable();
        (selected.len() >= 4 && selected.len() < scores.len()).then_some(selected)
    };
    result.performance = choose(
        cpus.iter()
            .map(|cpu| (cpu.Id, u32::from(cpu.EfficiencyClass)))
            .collect(),
        false,
    );
    let brand: String = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
        .open_subkey(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0")
        .and_then(|key| key.get_value("ProcessorNameString"))
        .unwrap_or_default();
    if !brand.contains("AMD Ryzen") || !brand.contains("X3D") {
        return result;
    }
    let Some(l3_bytes) = table(|output, length| {
        (unsafe { GetLogicalProcessorInformationEx(RelationCache, output.cast(), length) }) != 0
    }) else {
        return result;
    };
    let mut l3 = BTreeMap::new();
    for record in records(&l3_bytes, 4) {
        let offset = std::mem::offset_of!(SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX, Anonymous);
        if record.len() < offset + size_of::<CACHE_RELATIONSHIP>() {
            continue;
        }
        let cache = unsafe {
            record
                .as_ptr()
                .add(offset)
                .cast::<CACHE_RELATIONSHIP>()
                .read_unaligned()
        };
        if cache.Level != 3 {
            continue;
        }
        let masks_start = offset + std::mem::offset_of!(CACHE_RELATIONSHIP, Anonymous);
        for index in 0..usize::from(cache.GroupCount.max(1)) {
            let from = masks_start + index * size_of::<GROUP_AFFINITY>();
            let Some(mask) = record.get(from..from + size_of::<GROUP_AFFINITY>()) else {
                break;
            };
            let affinity = unsafe { mask.as_ptr().cast::<GROUP_AFFINITY>().read_unaligned() };
            for bit in 0..usize::BITS {
                if affinity.Mask & (1usize << bit) != 0 {
                    l3.insert((affinity.Group, bit as u8), cache.CacheSize);
                }
            }
        }
    }
    result.cache = choose(
        cpus.iter()
            .map(|cpu| {
                (
                    cpu.Id,
                    l3.get(&(cpu.Group, cpu.LogicalProcessorIndex))
                        .copied()
                        .unwrap_or(0),
                )
            })
            .collect(),
        true,
    );
    result
}

pub fn get(process: HANDLE) -> io::Result<Vec<u32>> {
    let mut length = 0;
    let mut ids = vec![0; 256];
    if unsafe { GetProcessDefaultCpuSets(process, ids.as_mut_ptr(), ids.len() as u32, &mut length) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    ids.truncate(length as usize);
    ids.sort_unstable();
    Ok(ids)
}

pub fn set(process: HANDLE, ids: &[u32]) -> io::Result<()> {
    let pointer = if ids.is_empty() {
        ptr::null()
    } else {
        ids.as_ptr()
    };
    if unsafe { SetProcessDefaultCpuSets(process, pointer, ids.len() as u32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
