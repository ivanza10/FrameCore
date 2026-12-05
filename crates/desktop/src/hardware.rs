use serde::Deserialize;
use std::{mem::size_of, path::PathBuf, ptr, thread};
use sysinfo::{DiskKind, Disks, Gpus, System};
use windows_sys::Win32::Graphics::Gdi::{
    DEVMODEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS,
    EnumDisplayDevicesW, EnumDisplaySettingsW,
};
use wmi::WMIConnection;

pub struct Hardware {
    pub os: String,
    pub cpu: String,
    pub physical_cores: Option<usize>,
    pub modules: Vec<MemoryModule>,
    pub drivers: Vec<Driver>,
    pub displays: Vec<String>,
    pub disks: Vec<String>,
    pub storage_types: Vec<(PathBuf, DiskKind)>,
    pub memory_integrity: Option<bool>,
    pub hags_configured: Option<bool>,
    pub windows_game_mode: Option<bool>,
    pub wmi_available: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct MemoryModule {
    pub capacity: Option<u64>,
    pub configured_clock_speed: Option<u32>,
    pub manufacturer: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Driver {
    pub name: Option<String>,
    pub driver_version: Option<String>,
}

pub struct Usage {
    pub cpu: f32,
    pub threads: Vec<(f32, u64)>,
    pub ram_total: u64,
    pub ram_available: u64,
    pub gpus: Vec<Gpu>,
}

pub struct Gpu {
    pub name: String,
    pub usage: Option<f32>,
    pub vram_total: Option<u64>,
    pub framecore_vram_used: Option<u64>,
}

pub struct Scanner {
    system: System,
    gpus: Option<Gpus>,
}

impl Scanner {
    pub fn new() -> Result<(Self, Hardware), String> {
        let mut system = System::new().map_err(|err| err.to_string())?;
        system.refresh_cpu_all();
        let wmi = WMIConnection::new().ok();
        let disks = Disks::new_with_refreshed_list().ok();
        let storage_types = disks
            .as_ref()
            .map(|disks| {
                disks
                    .iter()
                    .map(|disk| (disk.mount_point().to_path_buf(), disk.kind()))
                    .collect()
            })
            .unwrap_or_default();
        let hardware = Hardware {
            os: System::long_os_version().unwrap_or_else(|_| "Windows".into()),
            cpu: system
                .cpus()
                .first()
                .map(|cpu| cpu.brand())
                .filter(|name| !name.trim().is_empty())
                .unwrap_or("Не определён")
                .trim()
                .to_owned(),
            physical_cores: System::physical_core_count().ok(),
            modules: wmi
                .as_ref()
                .and_then(|wmi| {
                    wmi.raw_query(
                "SELECT Capacity, ConfiguredClockSpeed, Manufacturer FROM Win32_PhysicalMemory"
            ).ok()
                })
                .unwrap_or_default(),
            drivers: wmi
                .as_ref()
                .and_then(|wmi| {
                    wmi.raw_query("SELECT Name, DriverVersion FROM Win32_VideoController")
                        .ok()
                })
                .unwrap_or_default(),
            displays: displays(),
            disks: disks
                .map(|disks| {
                    disks
                        .iter()
                        .map(|disk| {
                            format!(
                                "{}  {} / {} ГиБ свободно",
                                disk.mount_point().display(),
                                gib(disk.available_space()),
                                gib(disk.total_space())
                            )
                        })
                        .collect()
                })
                .unwrap_or_default(),
            storage_types,
            memory_integrity: winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE).open_subkey(r"SYSTEM\CurrentControlSet\Control\DeviceGuard\Scenarios\HypervisorEnforcedCodeIntegrity")
                .and_then(|key| key.get_value::<u32, _>("Enabled")).ok().map(|value| value != 0),
            hags_configured: crate::windows_tuning::hags_configured(),
            windows_game_mode: crate::windows_tuning::game_mode_configured(),
            wmi_available: wmi.is_some(),
        };
        let gpus = Gpus::new_with_refreshed_list().ok();
        thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
        Ok((Self { system, gpus }, hardware))
    }

    pub fn sample(&mut self) -> Usage {
        self.system.refresh_cpu_all();
        self.system.refresh_memory();
        if let Some(gpus) = &mut self.gpus {
            gpus.refresh(true);
        }
        Usage {
            cpu: self.system.global_cpu_usage(),
            threads: self
                .system
                .cpus()
                .iter()
                .map(|cpu| (cpu.usage(), cpu.frequency()))
                .collect(),
            ram_total: self.system.total_memory(),
            ram_available: self.system.available_memory(),
            gpus: self
                .gpus
                .as_ref()
                .into_iter()
                .flat_map(|gpus| gpus.iter())
                .map(|gpu| Gpu {
                    name: gpu.model().unwrap_or("Графический адаптер").to_owned(),
                    usage: gpu.usage(),
                    vram_total: gpu.total_memory(),
                    framecore_vram_used: gpu.used_memory(),
                })
                .collect(),
        }
    }
}

pub fn gib(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
}

fn displays() -> Vec<String> {
    let mut result = Vec::new();
    for index in 0.. {
        let mut device = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        // Both Win32 calls write to sized output structs. DeviceName is the nul-terminated name returned by GDI.
        if unsafe { EnumDisplayDevicesW(ptr::null(), index, &mut device, 0) } == 0 {
            break;
        }
        if device.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP == 0 {
            continue;
        }
        let mut mode = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if unsafe {
            EnumDisplaySettingsW(device.DeviceName.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode)
        } != 0
        {
            let refresh = if mode.dmDisplayFrequency > 1 {
                format!("{} Гц", mode.dmDisplayFrequency)
            } else {
                "частота не определена".into()
            };
            let mut monitor = DISPLAY_DEVICEW {
                cb: size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            let name =
                if unsafe { EnumDisplayDevicesW(device.DeviceName.as_ptr(), 0, &mut monitor, 0) }
                    != 0
                {
                    &monitor.DeviceString
                } else {
                    &device.DeviceName[..]
                };
            let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            result.push(format!(
                "{} · {} × {} · {refresh}",
                String::from_utf16_lossy(&name[..end]),
                mode.dmPelsWidth,
                mode.dmPelsHeight
            ));
        }
    }
    result
}
