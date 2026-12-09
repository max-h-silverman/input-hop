#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
#[cfg(target_os = "macos")]
#[path = "mac.rs"]
mod platform;
#[cfg(windows)]
#[path = "windows.rs"]
mod platform;

fn main() {
    #[cfg(windows)]
    platform::initialize();
    match app::prepare() {
        Ok(()) => platform::menu(),
        Err(error) => platform::startup_error(&error.to_string()),
    }
}
