//! Entry point for the privileged hub-seizer daemon.
//!
//! Launched by launchd as a root system daemon (see
//! `build/launchd/com.gabrielebaldassarre.override-hub.daemon.plist`); all
//! logic lives in `hagibis_hub_mapper::daemon`.

#[cfg(target_os = "macos")]
fn main() {
    let allow = match hagibis_hub_mapper::daemon::parse_daemon_args(std::env::args().skip(1)) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("hagibis-daemon: {e}");
            std::process::exit(2);
        }
    };
    hagibis_hub_mapper::daemon::run(allow);
    // `daemon::run` only returns if `xpc_main` somehow did — fatal under any
    // supervisor (launchd KeepAlive will relaunch us).
    eprintln!("hagibis-daemon: xpc_main returned unexpectedly");
    std::process::exit(1);
}

#[cfg(target_os = "windows")]
fn main() {
    // No root-equivalent daemon exists on Windows: RawInput
    // RIDEV_INPUTSINK|RIDEV_EXCLUDE + WH_KEYBOARD_LL run unprivileged, so
    // hagibis-agent.exe is the whole runtime (single process, per-user).
    eprintln!(
        "hagibis-daemon: not used on Windows — the per-user hagibis-agent.exe owns capture \
         (RawInput exclusion needs no elevation). Run hagibis-agent.exe instead."
    );
    std::process::exit(2);
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn main() {
    eprintln!("hagibis-daemon is unsupported on this platform");
    std::process::exit(1);
}
