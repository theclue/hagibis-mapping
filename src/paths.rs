//! Per-user paths, resolved per platform.
//!
//! macOS keeps the historical locations (`~/Library/Application
//! Support/override-hub`, `~/Library/Logs/override-hub`); Windows uses the
//! conventional per-user Roaming/Local app-data directories. The control
//! plane endpoint is a Unix socket file on macOS and a named pipe on
//! Windows; both speak the same NDJSON 1.0 protocol.

use std::path::PathBuf;

/// macOS: `~/Library/Application Support/override-hub`
/// Windows: `%APPDATA%\override-hub`
pub fn agent_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        crate::ffi::real_home().join("Library/Application Support/override-hub")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var("HOME")
            .map(|h| PathBuf::from(h).join(".config/override-hub"))
            .unwrap_or_else(|_| PathBuf::from(".config/override-hub"))
    }
    #[cfg(windows)]
    {
        std::env::var("APPDATA")
            .map(|d| PathBuf::from(d).join("override-hub"))
            .unwrap_or_else(|_| PathBuf::from(r"C:\override-hub"))
    }
}

/// macOS: `~/Library/Logs/override-hub`
/// Windows: `%LOCALAPPDATA%\override-hub\logs`
pub fn log_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        crate::ffi::real_home().join("Library/Logs/override-hub")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var("HOME")
            .map(|h| PathBuf::from(h).join(".local/state/override-hub/logs"))
            .unwrap_or_else(|_| PathBuf::from(".local/state/override-hub/logs"))
    }
    #[cfg(windows)]
    {
        std::env::var("LOCALAPPDATA")
            .map(|d| PathBuf::from(d).join(r"override-hub\logs"))
            .unwrap_or_else(|_| PathBuf::from(r"C:\override-hub\logs"))
    }
}

/// Default config file: `<agent_dir>/config.toml`.
pub fn config_path() -> PathBuf {
    agent_dir().join("config.toml")
}

/// Control-plane endpoint.
///
/// macOS/Unix: the socket file inside [`agent_dir`]. Windows: the named
/// pipe below (the agent creates it with a restrictive security
/// descriptor; the CLI/GUI open it with `CreateFileW`).
#[cfg(unix)]
pub fn agent_endpoint() -> PathBuf {
    agent_dir().join("agent.sock")
}

/// Windows named pipe serving the agent's NDJSON 1.0 control plane.
#[cfg(windows)]
pub const AGENT_PIPE_NAME: &str = r"\\.\pipe\com.gabrielebaldassarre.override-hub.agent";

/// SDDL for the agent pipe: SYSTEM, Administrators and the interactive
/// owner get full access; everyone else gets nothing. `GA` = generic all.
/// The owner SID is appended at runtime by the pipe server.
#[cfg(windows)]
pub const AGENT_PIPE_SDDL_BASE: &str =
    r"D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;IU)";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_dir_is_absolute_and_platform_scoped() {
        let d = agent_dir();
        assert!(d.is_absolute(), "agent dir must be absolute: {d:?}");
        assert!(d.ends_with("override-hub"));
    }

    #[test]
    fn config_path_lives_in_agent_dir() {
        assert_eq!(config_path(), agent_dir().join("config.toml"));
    }

    #[cfg(windows)]
    #[test]
    fn pipe_name_is_well_formed() {
        assert!(AGENT_PIPE_NAME.starts_with(r"\\.\pipe\"));
        assert!(AGENT_PIPE_NAME.len() < 256);
    }
}
