//! Entry point for the per-user input-mapping agent.
//!
//! Launched by launchd in the console user's Aqua session (see
//! `build/launchd/com.gabrielebaldassarre.override-hub.agent.plist`); all
//! logic lives in `hagibis_hub_mapper::agent`.

#[cfg(target_os = "macos")]
fn main() {
    if let Err(e) = hagibis_hub_mapper::agent::run() {
        eprintln!("hagibis-agent: fatal: {e}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "windows")]
fn main() {
    // Windows is a single-process runtime: RawInput exclusion + the
    // WH_KEYBOARD_LL hook need no elevation, so the agent alone owns
    // capture, dispatch, injection and the named-pipe control plane.
    if let Err(e) = hagibis_hub_mapper::agent::run() {
        eprintln!("hagibis-agent: fatal: {e}");
        std::process::exit(1);
    }
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn main() {
    eprintln!("hagibis-agent is unsupported on this platform");
    std::process::exit(1);
}
