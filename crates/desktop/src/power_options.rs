use crate::{booster, catalog, priority};
use serde::{Deserialize, Serialize};
use std::{fs, io, ptr};
use windows_sys::{
    Win32::System::{
        LibraryLoader::{GetModuleHandleW, GetProcAddress},
        Power::{
            GetSystemPowerStatus, PowerReadACValueIndex, PowerWriteACValueIndex,
            SYSTEM_POWER_STATUS,
        },
    },
    core::GUID,
    w,
};
const CPU: GUID = GUID::from_u128(0x54533251_82be_4824_96c1_47b60b740d00);
const PARKING: GUID = GUID::from_u128(0x0cc5b647_c1df_4637_891a_dec35c318583);
pub const BEST_PERFORMANCE: u128 = 0xded574b5_45a0_4f42_8737_46345c09c238;
const PARKING_JOURNAL: &str = "parking-original.json";
const SCHEME_JOURNAL: &str = "system-scheme-original.json";

pub fn scheme_status() -> io::Result<(bool, bool)> {
    let active = booster::active_scheme()?;
    let saved: Option<u128> = priority::load(&catalog::data_dir()?.join(SCHEME_JOURNAL))?;
    Ok((active == booster::HIGH_PERFORMANCE, saved.is_some()))
}

pub fn change_scheme(enable: bool) -> io::Result<()> {
    let dir = catalog::data_dir()?;
    fs::create_dir_all(&dir)?;
    let active = booster::active_scheme()?;
    let saved: Option<u128> = priority::load(&dir.join(SCHEME_JOURNAL))?;
    if enable && active != booster::HIGH_PERFORMANCE {
        if saved.is_some_and(|original| original != active) {
            return Err(io::Error::other(
                "Схема уже была изменена извне. Сначала закройте прежнюю запись восстановления.",
            ));
        }
        priority::store(&dir, SCHEME_JOURNAL, &Some(active))?;
        booster::set_scheme(booster::HIGH_PERFORMANCE)?;
        if booster::active_scheme()? != booster::HIGH_PERFORMANCE {
            return Err(io::Error::other("План питания не подтверждён Windows."));
        }
    } else if !enable && let Some(original) = saved {
        if active == booster::HIGH_PERFORMANCE {
            booster::set_scheme(original)?;
            if booster::active_scheme()? != original {
                return Err(io::Error::other("Не удалось вернуть прежний план питания."));
            }
        }
        priority::store(&dir, SCHEME_JOURNAL, &None::<u128>)?;
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
struct ParkingOriginal {
    scheme: u128,
    original: u32,
}

pub fn laptop() -> bool {
    let mut power = SYSTEM_POWER_STATUS::default();
    (unsafe { GetSystemPowerStatus(&mut power) } != 0) && power.BatteryFlag & 128 == 0
}

fn result(code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

fn parking(scheme: u128) -> io::Result<u32> {
    let mut value = 0;
    result(unsafe {
        PowerReadACValueIndex(
            ptr::null_mut(),
            &GUID::from_u128(scheme),
            &CPU,
            &PARKING,
            &mut value,
        )
    })?;
    Ok(value)
}

fn set_parking(scheme: u128, value: u32) -> io::Result<()> {
    result(unsafe {
        PowerWriteACValueIndex(
            ptr::null_mut(),
            &GUID::from_u128(scheme),
            &CPU,
            &PARKING,
            value,
        )
    })?;
    if booster::active_scheme()? == scheme {
        booster::set_scheme(scheme)?;
    }
    if parking(scheme)? != value {
        return Err(io::Error::other(
            "Windows не подтвердила настройку парковки ядер.",
        ));
    }
    Ok(())
}

pub fn parking_status() -> io::Result<(u32, bool)> {
    let scheme = booster::active_scheme()?;
    let entries: Vec<ParkingOriginal> =
        priority::load(&catalog::data_dir()?.join(PARKING_JOURNAL))?;
    Ok((
        parking(scheme)?,
        entries.iter().any(|entry| entry.scheme == scheme),
    ))
}

pub fn change_parking(disable: bool) -> io::Result<()> {
    let dir = catalog::data_dir()?;
    fs::create_dir_all(&dir)?;
    let scheme = booster::active_scheme()?;
    let current = parking(scheme)?;
    let mut entries: Vec<ParkingOriginal> = priority::load(&dir.join(PARKING_JOURNAL))?;
    let saved = entries.iter().position(|entry| entry.scheme == scheme);
    if disable {
        if laptop() {
            return Err(io::Error::other(
                "Этот профиль парковки предназначен для настольного ПК.",
            ));
        }
        if current == 100 {
            return Ok(());
        }
        if saved.is_none() {
            entries.push(ParkingOriginal {
                scheme,
                original: current,
            });
            priority::store(&dir, PARKING_JOURNAL, &entries)?;
        }
        set_parking(scheme, 100)?;
    } else if let Some(index) = saved {
        if current == 100 {
            set_parking(scheme, entries[index].original)?;
        }
        entries.remove(index);
        priority::store(&dir, PARKING_JOURNAL, &entries)?;
    }
    Ok(())
}

pub fn overlay() -> io::Result<u128> {
    let module = unsafe { GetModuleHandleW(w!("powrprof.dll")) };
    let get = (!module.is_null())
        .then(|| unsafe { GetProcAddress(module, c"PowerGetActualOverlayScheme".as_ptr().cast()) })
        .flatten()
        .ok_or_else(|| {
            io::Error::other("Windows не поддерживает чтение режима питания ноутбука.")
        })?;
    // The exported PowrProf function writes one GUID into the provided buffer.
    let get: unsafe extern "system" fn(*mut GUID) -> u32 = unsafe { std::mem::transmute(get) };
    let mut id = GUID::from_u128(0);
    result(unsafe { get(&mut id) })?;
    Ok((u128::from(id.data1) << 96)
        | (u128::from(id.data2) << 80)
        | (u128::from(id.data3) << 64)
        | u128::from(u64::from_be_bytes(id.data4)))
}

pub fn set_overlay(value: u128) -> io::Result<()> {
    let module = unsafe { GetModuleHandleW(w!("powrprof.dll")) };
    let set = (!module.is_null())
        .then(|| unsafe { GetProcAddress(module, c"PowerSetActiveOverlayScheme".as_ptr().cast()) })
        .flatten()
        .ok_or_else(|| {
            io::Error::other("Windows не поддерживает изменение режима питания ноутбука.")
        })?;
    // PowrProf takes the overlay GUID by value.
    let set: unsafe extern "system" fn(GUID) -> u32 = unsafe { std::mem::transmute(set) };
    result(unsafe { set(GUID::from_u128(value)) })
}

pub fn restore_parking() -> io::Result<bool> {
    let dir = catalog::data_dir()?;
    let mut entries: Vec<ParkingOriginal> = priority::load(&dir.join(PARKING_JOURNAL))?;
    let any = !entries.is_empty();
    let mut errors = crate::recovery::Errors::default();
    for index in (0..entries.len()).rev() {
        errors.attempt("Парковка ядер", || {
            let entry = &entries[index];
            if parking(entry.scheme)? == 100 {
                set_parking(entry.scheme, entry.original)?;
                if parking(entry.scheme)? != entry.original {
                    return Err(io::Error::other("Windows не подтвердила возврат парковки."));
                }
            }
            entries.remove(index);
            priority::store(&dir, PARKING_JOURNAL, &entries)
        });
    }
    errors.finish().map(|()| any)
}
