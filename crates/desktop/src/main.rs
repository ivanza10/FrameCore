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
#[cfg(windows)]
mod elevation;
#[cfg(any(windows, test))]
mod export;
#[cfg(any(windows, test))]
mod game_folders;
#[cfg(windows)]
mod game_runtime;
#[cfg(any(windows, test))]
mod genres;
#[cfg(windows)]
mod hardware;
#[cfg(windows)]
mod history;
#[cfg(windows)]
mod maintenance;
#[cfg(windows)]
mod memory_check;
#[cfg(windows)]
mod power_options;
#[cfg(any(windows, test))]
mod power_trial;
#[cfg(windows)]
mod priority;
#[cfg(any(windows, test))]
mod priority_policy;
#[cfg(windows)]
mod processor_sets;
#[cfg(windows)]
mod ram_helper;
#[cfg(any(windows, test))]
mod recovery;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod update;
#[cfg(any(windows, test))]
mod update_version;
#[cfg(windows)]
mod watch;
#[cfg(windows)]
mod windows_tuning;

#[cfg(windows)]
fn main() -> eframe::Result {
    if let Some(result) = ram_helper::try_run() {
        std::process::exit(result);
    }
    if let Some(action) = elevation::Action::from_arguments() {
        std::process::exit(action.execute() as i32);
    }
    app::run()
}

#[cfg(not(windows))]
fn main() {
    eprintln!(
        "FrameCore {} предназначен для Windows 11.",
        env!("CARGO_PKG_VERSION")
    );
}
