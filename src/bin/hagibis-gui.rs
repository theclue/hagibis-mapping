//! Windows tray GUI entry point (`hagibis-gui.exe`).
//!
//! Pure control-plane client of `hagibis-agent.exe` over the named pipe
//! (same NDJSON 1.0 protocol as the macOS Swift menu-bar app): tray icon,
//! menu, live monitor. No capture, no injection, no elevation.

#[cfg(windows)]
fn main() {
    if let Err(e) = hagibis_hub_mapper::gui_win::run() {
        eprintln!("hagibis-gui: fatal: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("hagibis-gui is Windows-only (the macOS GUI is the Swift menu-bar app in gui/)");
    std::process::exit(2);
}
