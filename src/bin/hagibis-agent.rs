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
    eprintln!(
        "hagibis-agent: Windows runtime is disabled/experimental; no mapping runtime is shipped"
    );
    std::process::exit(1);
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn main() {
    eprintln!("hagibis-agent is unsupported on this platform");
    std::process::exit(1);
}
