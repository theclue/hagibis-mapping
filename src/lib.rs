// Per-user agent (hagibis-agent bin): daemon XPC client + engine loop +
// TOFU + JSON-RPC control socket. macOS-only — the bin still links other
// platforms via a stub main (mirrors the daemon).
#[cfg(target_os = "macos")]
pub mod agent;
pub mod backend;
pub mod config;
// Privileged launchd daemon (hagibis-daemon bin): Mach XPC server + IOKit
// seize. macOS-only — the bin still links other platforms via a stub main.
#[cfg(target_os = "macos")]
pub mod daemon;
pub mod engine;
pub mod error;
// Home-directory resolution shared with the agent (config/log paths). The
// old C FFI bridge for the GUI is gone; only the macOS real_home helper
// remains, crate-private.
pub(crate) mod ffi;
pub mod hid;
pub mod logging;
pub mod protocol;
pub mod tui;
pub mod xpc_schema;

mod cli;

/// Run the CLI / TUI event loop.  Blocks until Ctrl+C.
pub fn run() -> Result<(), error::Error> {
    cli::run()
}
