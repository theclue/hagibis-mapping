//! Link-state mirror shared by the RPC layer on every platform.
//!
//! On macOS the fields are populated from the root daemon's XPC
//! `status_reply` (see `agent::xpc::DaemonStatus`); on Windows the
//! single-process agent populates them directly from its own capture
//! state. The RPC handlers only read these fields, so the wire contract
//! stays identical across platforms.

/// Fields of the link status (`status_reply` on macOS, local capture state
/// on Windows).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct LinkStatus {
    pub console_uid: u64,
    pub agent_connected: bool,
    /// 0 = off, 1 = active.
    pub seize_state: u64,
    pub captured: u64,
    pub forwarded: u64,
    pub dropped_no_console_agent: u64,
    pub raw_queue_lost: u64,
    pub rejected_low_uid: u64,
    pub evictions: u64,
    pub policy_rejects: u64,
    pub send_errors: u64,
    pub seize_opens: u64,
    pub seize_failures: u64,
    pub grace_left_s: u64,
}

impl LinkStatus {
    pub fn seize_active(&self) -> bool {
        self.seize_state == 1
    }
}

/// Mirror of the capture/link side, published to the RPC layer.
#[derive(Debug, Clone, serde::Serialize)]
pub struct LinkMirror {
    /// A live capture link exists right now (macOS: XPC client connected;
    /// Windows: always true while the agent runs).
    pub connected: bool,
    /// Every (re)connect attempt failed since the last success — drives
    /// the `error` engine state.
    pub link_failed: bool,
    /// Negotiation values (macOS `hello_reply`; empty on Windows).
    pub proto: String,
    pub daemon_version: String,
    pub console_uid: u64,
    /// Last complete status snapshot.
    pub status: LinkStatus,
    /// Human-readable reason of the latest FAILED seize, `None` once a
    /// seize is accepted again.
    pub last_seize_error: Option<String>,
}

impl Default for LinkMirror {
    fn default() -> Self {
        Self {
            connected: false,
            link_failed: false,
            proto: String::new(),
            daemon_version: String::new(),
            console_uid: 0,
            status: LinkStatus::default(),
            last_seize_error: None,
        }
    }
}
