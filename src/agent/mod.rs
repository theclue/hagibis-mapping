//! Per-user input-mapping agent (`hagibis-agent` bin).
//!
//! The agent is the unprivileged half of the hub pipeline: the privileged
//! daemon (T6a, [`crate::daemon`]) owns the IOKit seize and forwards raw
//! input reports over XPC; this module receives them, runs the TOFU gate +
//! HID parse + dispatch + CGEvent injection (the mapping loop `cli::run`
//! used to do in-process — the CLI is now a pure client of this agent), owns the
//! config (load/save/TOFU pins — the agent is the single config writer),
//! and exposes a JSON-RPC NDJSON Unix socket
//! (`~/Library/Application Support/override-hub/agent.sock`, mode 0600) for
//! the GUI and CLI.
//!
//! # Threading model
//!
//! * *pipeline* thread — owns the XPC connection (create → retain/send →
//!   release → cancel per the daemon's refcount discipline), runs the
//!   engine/dispatch loop, reacts to reconnect errors with capped
//!   exponential backoff, polls daemon `status` every 5 s.
//! * *rpc* thread — UnixListener accept loop; per connection a reader
//!   (this thread) and a writer (spawned) so pushed events never block
//!   request handling.
//! * libxpc worker threads — event handler trampolines; they copy data out
//!   of XPC objects and hand owned [`xpc::DaemonEvent`]s over a channel.
//! * main thread — installs the Ctrl+C/SIGTERM flag and parks; on shutdown
//!   issues a best-effort `release` so the daemon stops the seize without
//!   waiting out the grace window.
//!
//! # Config & log ownership
//!
//! Paths are identical to the in-process CLI/GUI (`Library/Application
//! Support/override-hub/config.toml`, `Library/Logs/override-hub/
//! hagibis.log`) for drop-in compatibility. The log file is flock'd to a
//! single writer: while the agent runs (the intended steady state), the
//! in-process CLI cannot initialise logging concurrently — expected, since
//! it exists as the pre-daemon/dev fallback. `LogTail` is served from an
//! in-memory ring of the agent's own annotated lines (see [`logs`]).

#[cfg(target_os = "macos")]
pub mod engine;
pub mod devices;
pub mod fs_security;
pub mod link;
pub mod logs;
pub mod rpc;
#[cfg(target_os = "macos")]
pub mod tcc;
pub mod tofu;
#[cfg(target_os = "macos")]
pub mod xpc;
#[cfg(windows)]
pub mod win_engine;
#[cfg(windows)]
pub mod win_pipe;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::config::Config;
#[cfg(target_os = "macos")]
use crate::config::manager;
use crate::logging::LogLevel;
use crate::protocol::Event;

pub use link::{LinkMirror, LinkStatus};
use logs::{LogRing, PushBus};
use tofu::TofuState;

/// JSON-RPC protocol version the agent speaks — single source of truth is
/// [`crate::protocol::NDJSON_PROTOCOL`] (major must match the client's
/// `docs/protocol.md`).
pub const PROTOCOL_VERSION: &str = crate::protocol::NDJSON_PROTOCOL;

/// Validated result of one daemon discovery operation with a local deadline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryResult {
    pub request_id: u64,
    pub discovery_id: u64,
    pub daemon_lease_id: u64,
    pub deadline: std::time::Instant,
    pub identities: Vec<crate::protocol::DeviceIdentity>,
    pub observations: Vec<tofu::ObservedIdentity>,
}

/// Everything the pipeline (engine) thread asks of the socket handlers.
#[derive(Debug)]
pub enum OutCmd {
    /// Rebuild + send `seize_set` from the current config (or `release`
    /// when the config yields no explicit tuples).
    Reseize(std::sync::mpsc::Sender<Result<(), String>>),
    /// Send the daemon's `release` RPC (stop the seize now).
    Release(std::sync::mpsc::Sender<Result<(), String>>),
    /// Discover exactly one coarse selector without opening an exclusive seize.
    Discover(
        crate::protocol::DiscoverySelector,
        SessionId,
        usize,
        std::sync::mpsc::Sender<Result<DiscoveryResult, String>>,
    ),
    CancelSession(SessionId),
}

/// Opaque, process-local identity for one accepted socket connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionId(pub u128);

/// Shared agent state — cheap `Arc` clones across threads, all interior
/// state behind `Mutex`/atomics.
pub struct Shared {
    pub config_path: PathBuf,
    pub socket_path: PathBuf,
    pub config: Arc<Mutex<Config>>,
    /// Serializes read-modify-validate-save config transactions.
    pub config_writer: Mutex<()>,
    /// `EngineStop` pauses dispatch (frames keep arriving from the daemon;
    /// TOFU accounting continues). Startup default: on.
    pub engine_on: AtomicBool,
    pub daemon: Arc<Mutex<LinkMirror>>,
    pub tofu: Arc<Mutex<TofuState>>,
    pub bus: Arc<PushBus>,
    pub ring: Arc<LogRing>,
    pub cmds: std::sync::mpsc::Sender<OutCmd>,
    pub shutdown: Arc<AtomicBool>,
    pub daemon_generation: AtomicU64,
}

impl Shared {
    /// Build the state container; also hands back the command receiver the
    /// pipeline thread consumes (keeping it out of the shared struct avoids
    /// a mutex-wrapped single-consumer channel).
    pub fn new(
        config_path: PathBuf,
        socket_path: PathBuf,
        config: Config,
    ) -> (Self, std::sync::mpsc::Receiver<OutCmd>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let shared = Self {
            config_path,
            socket_path,
            config: Arc::new(Mutex::new(config)),
            config_writer: Mutex::new(()),
            engine_on: AtomicBool::new(true),
            daemon: Arc::new(Mutex::new(LinkMirror::default())),
            tofu: Arc::new(Mutex::new(TofuState::default())),
            bus: Arc::new(PushBus::default()),
            ring: Arc::new(LogRing::default()),
            cmds: tx,
            shutdown: Arc::new(AtomicBool::new(false)),
            daemon_generation: AtomicU64::new(0),
        };
        (shared, rx)
    }

    pub fn lock_config(&self) -> std::sync::MutexGuard<'_, Config> {
        self.config.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn lock_daemon(&self) -> std::sync::MutexGuard<'_, LinkMirror> {
        self.daemon.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn lock_tofu(&self) -> std::sync::MutexGuard<'_, TofuState> {
        self.tofu.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn stopping(&self) -> bool {
        self.shutdown.load(Ordering::Relaxed)
    }

    /// Annotated agent log line: file (via `crate::logging`) + ring +
    /// `LogLine` push for following clients.
    pub fn alog(&self, level: LogLevel, cat: &str, msg: &str) {
        let (name, line) = logs::render(level, cat, msg);
        match level {
            LogLevel::Error => crate::logging::error_log(cat, msg),
            LogLevel::Warn => crate::logging::warn_log(cat, msg),
            LogLevel::Info => crate::logging::info_log(cat, msg),
            LogLevel::Debug => crate::logging::debug(cat, msg),
        }
        self.ring.push(name, line.clone());
        self.bus.publish(
            Event::LogLine,
            Some(serde_json::json!({"level": name, "line": line})),
        );
    }

    /// Push event fan-out (does not log — callers that should also leave a
    /// log trace call `alog` alongside).
    pub fn emit(&self, event: Event, payload: serde_json::Value) {
        self.bus.publish(event, Some(payload));
    }

    /// Current engine state string per `docs/protocol.md`
    /// (`stopped`/`starting`/`running`/`error`).
    pub fn state(&self) -> &'static str {
        if !self.engine_on.load(Ordering::Relaxed) {
            return "stopped";
        }
        let d = self.lock_daemon();
        if d.link_failed {
            "error"
        } else if d.connected && d.status.seize_active() {
            "running"
        } else {
            "starting"
        }
    }
}

/// Per-user agent directory (macOS `~/Library/Application Support/
/// override-hub`, Windows `%APPDATA%\override-hub`) — same resolution the
/// CLI and GUI use. See [`crate::paths`].
pub fn agent_dir() -> PathBuf {
    crate::paths::agent_dir()
}

/// Log directory (macOS `~/Library/Logs/override-hub`, Windows
/// `%LOCALAPPDATA%\override-hub\logs`) — the agent is the writer.
pub fn log_dir() -> PathBuf {
    crate::paths::log_dir()
}

fn parse_loglevel(s: &str) -> LogLevel {
    match s {
        "debug" => LogLevel::Debug,
        "info" => LogLevel::Info,
        "warn" => LogLevel::Warn,
        "error" => LogLevel::Error,
        _ => LogLevel::Info,
    }
}

// WindowServer connection bootstrap for AppKit (`NSEvent` media-key posts,
// `NSWorkspace` focus) in a launchd-started agent that never runs an app
// loop. Non-nil result ⇒ WindowServer connection established for this
// process; a CLI inside Terminal.app gets the same implicitly by virtue of
// its session bootstrap.
unsafe extern "C" {
    fn NSApplicationLoad() -> std::ffi::c_int;
}

/// Agent entry point. macOS: XPC client of the root daemon (see
/// [`crate::daemon::run`]); Windows: single-process capture runtime
/// (see [`win_engine`]) — RawInput exclusion does not require elevation.
#[cfg(target_os = "macos")]
pub fn run() -> Result<(), String> {
    run_macos()
}

/// Windows entry point: single-process agent (capture + dispatch +
/// injection + named-pipe control plane).
#[cfg(windows)]
pub fn run() -> Result<(), String> {
    win_engine::run()
}

#[cfg(target_os = "macos")]
fn run_macos() -> Result<(), String> {
    let dir = agent_dir();
    fs_security::ensure_agent_dir(&dir).map_err(|e| format!("secure {}: {e}", dir.display()))?;
    let instance_lock = fs_security::acquire_instance_lock(&dir)
        .map_err(|e| format!("agent instance lock: {e}"))?;
    let config_path = dir.join("config.toml");
    let socket_path = dir.join("agent.sock");

    let config = manager::load_or_default(&config_path);
    let level = parse_loglevel(&config.logging.loglevel);
    // Single-writer flock: if the in-process CLI/GUI already holds
    // hagibis.log this fails — report loudly, launchd will retry.
    crate::logging::init(level, log_dir()).map_err(|e| format!("logging init: {e}"))?;

    let (shared_raw, cmd_rx) = Shared::new(config_path.clone(), socket_path.clone(), config);
    let shared = Arc::new(shared_raw);

    shared.alog(
        LogLevel::Info,
        "agent",
        &format!(
            "hagibis-agent starting pid={} version={} config={} socket={} (agent is the log/config owner)",
            std::process::id(),
            env!("APP_VERSION"),
            config_path.display(),
            socket_path.display(),
        ),
    );

    if unsafe { NSApplicationLoad() } == 0 {
        // Without a WindowServer connection injection/focus queries will
        // not work — keep running (status RPC reports it) but be explicit.
        shared.alog(
            LogLevel::Warn,
            "agent",
            "NSApplicationLoad failed — no WindowServer connection (LaunchAgent must run in the Aqua session)",
        );
    }
    if !tcc::can_inject() {
        shared.alog(
            LogLevel::Warn,
            "agent",
            "Accessibility (CGPostEvent) not granted yet — injection will fail until the user allows it",
        );
    }

    // Ctrl+C / SIGTERM under launchd: stop gracefully so the `release`
    // below lands and launchd's KeepAlive sees a clean shutdown.
    let shutdown_flag = shared.shutdown.clone();
    if let Err(e) = ctrlc::set_handler(move || {
        shutdown_flag.store(true, Ordering::Relaxed);
    }) {
        shared.alog(
            LogLevel::Warn,
            "agent",
            &format!("could not install signal handler: {e} (kill works anyway)"),
        );
    }

    engine::start(shared.clone(), cmd_rx);
    let (listener, socket_identity) =
        rpc::bind_socket_with_identity(&socket_path).map_err(|e| format!("agent socket: {e}"))?;
    let _listener_thread = rpc::spawn_listener(listener, shared.clone());

    while !shared.stopping() {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    shared.alog(
        LogLevel::Info,
        "agent",
        "shutting down (best-effort daemon release)",
    );
    let (tx, _rx) = std::sync::mpsc::channel();
    let _ = shared.cmds.send(OutCmd::Release(tx));
    // Give the pipeline a beat to push the release before the process exits;
    // the daemon's grace window makes an interrupted handoff harmless.
    std::thread::sleep(std::time::Duration::from_millis(150));
    drop(instance_lock);
    let _ = fs_security::remove_owned_socket(&socket_path, socket_identity.0, socket_identity.1);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_loglevel_maps_known_levels() {
        assert_eq!(parse_loglevel("debug"), LogLevel::Debug);
        assert_eq!(parse_loglevel("info"), LogLevel::Info);
        assert_eq!(parse_loglevel("warn"), LogLevel::Warn);
        assert_eq!(parse_loglevel("error"), LogLevel::Error);
    }

    #[test]
    fn parse_loglevel_unknown_falls_back_to_info() {
        assert_eq!(parse_loglevel("trace"), LogLevel::Info);
        assert_eq!(parse_loglevel(""), LogLevel::Info);
    }
}
