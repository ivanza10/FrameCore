#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod background;
#[cfg(windows)]
mod background_actions;
#[cfg(windows)]
mod boost_session;
#[cfg(windows)]
mod booster;
#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod catalog;
#[cfg(any(windows, test))]
mod comparison;
#[cfg(windows)]
mod design;
#[cfg(windows)]
mod diagnostics;
#[cfg(any(windows, test))]
mod game_folders;
#[cfg(windows)]
mod hardware;
#[cfg(windows)]
mod memory_check;
#[cfg(any(windows, test))]
mod power_trial;
#[cfg(windows)]
mod priority;
#[cfg(any(windows, test))]
mod priority_policy;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod update;
#[cfg(any(windows, test))]
mod update_version;
#[cfg(windows)]
mod watch;

#[cfg(windows)]
fn main() -> eframe::Result {
    app::run()
}

#[cfg(not(windows))]
fn main() {
    eprintln!(
        "FrameCore {} предназначен для Windows 11.",
        env!("CARGO_PKG_VERSION")
    );
}
