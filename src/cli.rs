//! CLI = thin terminal *client* of the per-user agent.
//!
//! The engine no longer runs in-process: it lives in `hagibis-agent`, which
//! owns the daemon seize, the dispatch loop, config and logs. This module
//! only talks to the agent's JSON-RPC NDJSON socket
//! (`~/Library/Application Support/override-hub/agent.sock`, see
//! `docs/protocol.md` and [`crate::protocol`]) and renders a live terminal
//! panel fed by `EngineStatus` polls (~1 s) plus push notifications
//! (`EngineStateChanged`, device events, `TccDenied`, `LogLine`).
//!
//! Lifecycle: `Hello` handshake → `LogTail{follow:true}` → panel loop. If the
//! socket is unreachable at startup the user gets an actionable message and
//! exit code [`EXIT_NO_AGENT`]; a mid-run drop reconnects with capped
//! exponential backoff and re-runs the handshake.
//!
//! The pure command/state/render layer below is unit-tested without any
//! socket; the Unix socket plumbing (`mod client`) drives it.

use std::collections::VecDeque;
use std::env;

use serde_json::Value;

use crate::error::Error;
use crate::protocol::{
    DiscoverySelector, Event, Frame, Method, Notification, Request, Response, RpcError,
};
use crate::tui::{GREEN, RESET};

/// Client protocol version (docs/protocol.md — same major as the agent).
pub const CLIENT_PROTOCOL_VERSION: &str = "1.0";

/// Distinct exit code when the agent socket cannot be reached.
pub const EXIT_NO_AGENT: i32 = 2;
pub const EXIT_USAGE: i32 = 64;
pub const EXIT_DISCOVERY: i32 = 65;
pub const EXIT_TRUST: i32 = 66;
pub const EXIT_PROTOCOL: i32 = 67;

const DIM: &str = "\x1b[2;37m";
const CYAN: &str = "\x1b[1;36m";
const RED: &str = "\x1b[1;31m";

// ── command → Request mapping (pure, unit-tested) ───────────────────────────

/// High-level actions the CLI performs against the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Hello,
    EngineStart,
    EngineStop,
    EngineStatus,
    ConfigGet,
    ConfigReload,
    TccStatus,
    DeviceDiscover {
        selector: DiscoverySelector,
        index: u32,
    },
    TrustPin {
        device_id: String,
        lease_token: String,
    },
    TrustBlock {
        device_id: String,
        lease_token: String,
    },
    LogTail {
        follow: bool,
    },
    TrustList,
    /// Local-only: exits the panel loop; never encoded.
    Quit,
}

/// Build the wire `Request` for a CLI command. [`Command::Quit`] is local-only
/// and has no wire representation, so it yields `None` — send sites must
/// handle that instead of ever encoding Quit on the socket.
pub fn build_request(id: u64, cmd: &Command) -> Option<Request> {
    let method = match cmd {
        Command::Hello => Method::Hello {
            version: CLIENT_PROTOCOL_VERSION.into(),
        },
        Command::EngineStart => Method::EngineStart,
        Command::EngineStop => Method::EngineStop,
        Command::EngineStatus => Method::EngineStatus,
        Command::ConfigGet => Method::ConfigGet,
        Command::ConfigReload => Method::ConfigReload,
        Command::TccStatus => Method::TccStatus,
        Command::DeviceDiscover { selector, index } => Method::DeviceDiscover {
            selector: *selector,
            index: *index,
        },
        Command::TrustPin {
            device_id,
            lease_token,
        } => Method::TrustPin {
            device_id: device_id.clone(),
            lease_token: lease_token.clone(),
        },
        Command::TrustBlock {
            device_id,
            lease_token,
        } => Method::TrustBlock {
            device_id: device_id.clone(),
            lease_token: lease_token.clone(),
        },
        Command::LogTail { follow } => Method::LogTail { follow: *follow },
        Command::TrustList => Method::TrustList,
        // Local-only (panel-loop exit): never encoded on the wire.
        Command::Quit => return None,
    };
    Some(Request::new(id, method))
}

/// Single-key bindings for the running panel (same spirit as the old
/// "Ctrl+C to exit" TUI — plus explicit start/stop of the agent engine).
pub fn command_for_key(key: u8) -> Option<Command> {
    match key {
        b's' => Some(Command::EngineStart),
        b'x' => Some(Command::EngineStop),
        b'r' => Some(Command::ConfigReload),
        b'c' => Some(Command::ConfigGet),
        b't' => Some(Command::TccStatus),
        b'q' | 0x03 /* Ctrl+C byte in raw mode */ => Some(Command::Quit),
        _ => None,
    }
}

/// Parse one NDJSON line into a frame; blank lines yield `None`.
pub fn parse_line(line: &str) -> Result<Option<Frame>, serde_json::Error> {
    crate::protocol::decode::<Frame>(line)
}

/// True when the agent's advertised protocol version is compatible (same
/// major number — protocol.md: breaking changes bump the major).
pub fn version_compatible(agent_version: &str) -> bool {
    // The client constant is "1.0", so split_once always succeeds here and
    // the major is taken from the constant itself — no hardcoded fallback
    // (the old `unwrap_or("1")` arm was unreachable dead code).
    let Some((client_major, _)) = CLIENT_PROTOCOL_VERSION.split_once('.') else {
        return false;
    };
    agent_version.split('.').next().unwrap_or_default() == client_major
}

/// States the agent may legitimately report right after `EngineStart`:
/// "running" (seize active) or "starting" (the reseize is still in flight).
/// Only "error"/"stopped" (or an unknown value) are failures.
fn engine_started_ok(state: Option<&str>) -> bool {
    matches!(state, Some("running") | Some("starting"))
}

/// Explicit, non-interactive trust operations.  These are deliberately
/// separate from the panel command set: a lease is valid only on this socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OneShotCommand {
    Simple(Command),

    Discover {
        config_index: usize,
        trust: Option<TrustAction>,
        identity_index: Option<usize>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustAction {
    Pin,
    Block,
}

pub fn parse_one_shot_args(args: &[String]) -> Result<OneShotCommand, String> {
    const USAGE: &str = "usage: override-hub <start|stop|status|trust|reload|config>\n\
         \x20      override-hub discover --config-index N [--pin|--block] [--identity-index N]";
    let Some(first) = args.first().map(String::as_str) else {
        return Err(USAGE.into());
    };
    match first {
        "start" => return Ok(OneShotCommand::Simple(Command::EngineStart)),
        "stop" => return Ok(OneShotCommand::Simple(Command::EngineStop)),
        "status" => return Ok(OneShotCommand::Simple(Command::EngineStatus)),
        "trust" => return Ok(OneShotCommand::Simple(Command::TrustList)),
        "reload" => return Ok(OneShotCommand::Simple(Command::ConfigReload)),
        "config" => return Ok(OneShotCommand::Simple(Command::ConfigGet)),
        "discover" => {}
        _ => return Err(USAGE.into()),
    }
    let mut config_index = None;
    let mut trust = None;
    let mut identity_index = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--config-index" | "--index" => {
                i += 1;
                config_index = Some(
                    args.get(i)
                        .ok_or("missing config index")?
                        .parse::<usize>()
                        .map_err(|_| "invalid config index")?,
                );
            }
            "--pin" => trust = Some(TrustAction::Pin),
            "--block" => trust = Some(TrustAction::Block),
            "--identity-index" => {
                i += 1;
                identity_index = Some(
                    args.get(i)
                        .ok_or("missing identity index")?
                        .parse::<usize>()
                        .map_err(|_| "invalid identity index")?,
                );
            }
            other => return Err(format!("unknown option: {other}")),
        }
        i += 1;
    }
    let config_index = config_index.ok_or("--config-index is required")?;
    if trust.is_some() && identity_index.is_none() {
        return Err("--identity-index is required with --pin or --block".into());
    }
    if trust.is_none() && identity_index.is_some() {
        return Err("--identity-index requires --pin or --block".into());
    }
    Ok(OneShotCommand::Discover {
        config_index,
        trust,
        identity_index,
    })
}

// ── display state (pure, unit-tested) ───────────────────────────────────────

const LOG_CAP: usize = 12;
const FEED_CAP: usize = 6;

/// Everything the terminal panel renders. Mutated only by the helpers below
/// (no I/O against the agent), so it is unit-testable.
#[derive(Debug, Clone, Default)]
pub struct UiState {
    pub connected: bool,
    pub reconnect_attempt: u32,
    /// `agent` string from the `Hello` result, e.g. "hagibis_hub_mapper 0.1.1".
    pub agent: String,
    pub engine_state: String,
    pub daemon_connected: bool,
    pub devices: Vec<String>,
    pub blocked_count: usize,
    /// (control, label) pairs from the live config's default mapping set.
    pub mapping: Vec<(String, String)>,
    /// (name, granted) per TCC permission, from `TccStatus`.
    pub tcc: Vec<(String, bool)>,
    pub log_lines: VecDeque<String>,
    pub log_count: usize,
    /// Recent device / TCC / config push events.
    pub feed: VecDeque<String>,
    /// Last RPC error or command ack.
    pub status_msg: String,
}

impl UiState {
    fn push_log(&mut self, line: String) {
        self.log_count += 1;
        if self.log_lines.len() == LOG_CAP {
            self.log_lines.pop_front();
        }
        self.log_lines.push_back(line);
    }

    fn push_feed(&mut self, line: String) {
        if self.feed.len() == FEED_CAP {
            self.feed.pop_front();
        }
        self.feed.push_back(line);
    }
}

/// Display label for one serialized `TargetEvent` (single-key externally
/// tagged object, e.g. `{"Keyboard":{"binding":"Ctrl+Q","label":""}}`).
pub fn event_label(ev: &Value) -> String {
    let (variant, inner) = match ev.as_object().and_then(|o| o.iter().next()) {
        Some((k, v)) => (k.clone(), v.clone()),
        None => return "?".into(),
    };
    let label = inner.get("label").and_then(|v| v.as_str()).unwrap_or("");
    if !label.is_empty() {
        return label.to_string();
    }
    if let Some(b) = inner.get("binding").and_then(|v| v.as_str()) {
        return b.to_string();
    }
    if let Some(t) = inner.get("key_type").and_then(|v| v.as_u64()) {
        return format!("{variant}({t})");
    }
    variant
}

/// Extract the default mapping labels from a `ConfigGet` result.
pub fn mapping_labels(cfg: &Value) -> Vec<(String, String)> {
    let d = &cfg["default"];
    [
        ("TL", "button_top_left"),
        ("TL-hold", "button_top_left_hold"),
        ("BR", "button_bottom_right"),
        ("BR-hold", "button_bottom_right_hold"),
        ("KnobCW", "knob_cw"),
        ("KnobCCW", "knob_ccw"),
        ("KnobClick", "knob_click"),
        ("Play", "play_pause"),
    ]
    .into_iter()
    .map(|(name, key)| {
        let label = match &d[key] {
            Value::Null => "?".to_string(),
            ev => event_label(ev),
        };
        (name.to_string(), label)
    })
    .collect()
}

/// Merge one RPC `Response` into the display state, per originating command.
pub fn merge_response(state: &mut UiState, cmd: &Command, resp: &Response) {
    if let Some(RpcError { code, msg }) = &resp.error {
        state.status_msg = format!("ERRORE agent (code {code}): {msg}");
        return;
    }
    let Some(res) = &resp.result else {
        return;
    };
    match cmd {
        Command::Hello => {
            state.agent = res["agent"].as_str().unwrap_or("agent").to_string();
            state.status_msg.clear();
        }
        Command::EngineStatus => {
            state.engine_state = res["state"].as_str().unwrap_or("unknown").to_string();
            state.daemon_connected = res["daemon"]["connected"].as_bool().unwrap_or(false);
            state.devices = res["devices"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            state.blocked_count = res["blocked"].as_array().map(|a| a.len()).unwrap_or(0);
        }
        Command::EngineStart | Command::EngineStop => {
            state.engine_state = res["state"].as_str().unwrap_or("unknown").to_string();
            state.status_msg = format!("OK: {}", state.engine_state);
        }
        Command::ConfigGet => {
            state.mapping = mapping_labels(res);
            state.status_msg = "config aggiornata".into();
        }
        Command::ConfigReload => {
            state.status_msg = "config reload invocata all'agent".into();
        }
        Command::TccStatus => {
            state.tcc = res["entries"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|e| {
                            (
                                e["name"].as_str().unwrap_or("?").to_string(),
                                e["granted"].as_bool().unwrap_or(false),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
        }
        Command::LogTail { .. } => {
            for l in res["lines"].as_array().into_iter().flatten() {
                if let Some(s) = l.as_str() {
                    state.push_log(s.to_string());
                }
            }
        }
        Command::DeviceDiscover { .. } | Command::TrustPin { .. } | Command::TrustBlock { .. } => {}
        Command::TrustList => {
            if let Some(devices) = res.get("devices").and_then(|d| d.as_array()) {
                state.status_msg = format!("dispositivi: {}", devices.len());
                for d in devices {
                    state.push_log(format!(
                        "  {} trust={} pinned={}",
                        d["device_id"].as_str().unwrap_or("?"),
                        d["trust"].as_str().unwrap_or("?"),
                        d["pinned"].as_bool().unwrap_or(false),
                    ));
                }
            }
        }
        Command::Quit => {}
    }
}

/// Handle one unsolicited push frame.
pub fn apply_notification(state: &mut UiState, n: &Notification) {
    let p = n.payload.clone().unwrap_or(Value::Null);
    match n.event {
        Event::EngineStateChanged => {
            if let Some(s) = p["state"].as_str() {
                state.engine_state = s.to_string();
            }
        }
        Event::DeviceAttached => state.push_feed(format!(
            "attaccato {} ({})",
            p["name"].as_str().unwrap_or("?"),
            p["device_id"].as_str().unwrap_or("?")
        )),
        Event::DeviceSeized => state.push_feed(format!(
            "in uso: {}",
            p["device_id"].as_str().unwrap_or("?")
        )),
        Event::DeviceRejected => state.push_feed(format!(
            "rifiutato {} ({})",
            p["device_id"].as_str().unwrap_or("?"),
            p["reason"].as_str().unwrap_or("?")
        )),
        Event::TccDenied => state.push_feed(format!(
            "TCC negato: {}",
            p["which"].as_str().unwrap_or("?")
        )),
        Event::ConfigReloaded => state.push_feed("config ricaricata".into()),
        Event::TrustPinRequest => state.push_feed(format!(
            "TOFU: nuovo dispositivo {} — assegna trust dalla GUI/config",
            p["device_id"].as_str().unwrap_or("?")
        )),
        Event::LogLine => {
            let level = p["level"].as_str().unwrap_or("info");
            let line = p["line"].as_str().unwrap_or("");
            state.push_log(format!("[{level}] {line}"));
        }
    }
}

/// Render the full panel (caller prepends CLEAR + HOME).
pub fn render(state: &UiState, socket: &str) -> String {
    let mut out = String::with_capacity(2048);
    out.push_str(&format!("{CYAN}HAGIBIS HUB MAPPER — client CLI{RESET}\n"));

    let link = if state.connected {
        let agent = state.agent.clone();
        format!("{GREEN}● connesso{RESET} · {agent} · {socket}")
    } else if state.reconnect_attempt > 0 {
        let n = state.reconnect_attempt;
        format!("{RED}●{RESET} riconnessione in corso (tentativo {n})")
    } else {
        format!("{RED}● non connesso{RESET} all'agent ({socket})")
    };
    out.push_str(&format!("Agent:    {link}\n"));

    let engine = match state.engine_state.as_str() {
        "running" => format!("{GREEN}RUNNING{RESET} — remapping attivo"),
        "starting" => format!("{CYAN}STARTING{RESET} — in attesa del daemon"),
        "error" => format!("{RED}ERROR{RESET} — link col daemon in errore"),
        "stopped" => "STOPPED — dispatch in pausa".to_string(),
        s => format!("{DIM}{s}{RESET}"),
    };
    let daemon = if state.daemon_connected {
        "ok"
    } else {
        "assente"
    };
    let devices = state.devices.len();
    let blocked = state.blocked_count;
    out.push_str(&format!(
        "Engine:   {engine}   daemon: {daemon}   device noti: {devices} (bloccati: {blocked})\n"
    ));

    out.push_str("Mapping:  ");
    if state.mapping.is_empty() {
        out.push_str(&format!("{DIM}(ConfigGet non ancora popolata){RESET}"));
    } else {
        let parts: Vec<String> = state
            .mapping
            .iter()
            .map(|(n, l)| format!("{n}={l}"))
            .collect();
        out.push_str(&parts.join("  "));
    }
    out.push('\n');

    out.push_str("TCC:      ");
    if state.tcc.is_empty() {
        out.push_str(&format!("{DIM}(TccStatus non richiesto){RESET}"));
    } else {
        let parts: Vec<String> = state
            .tcc
            .iter()
            .map(|(n, g)| {
                let mark = if *g {
                    format!("{GREEN}●{RESET}")
                } else {
                    format!("{RED}✗{RESET}")
                };
                format!("{n} {mark}")
            })
            .collect();
        out.push_str(&parts.join("  "));
    }
    out.push('\n');

    if let Some(last) = state.log_lines.back() {
        let count = state.log_count;
        out.push_str(&format!("Log:      {count} righe ricevute — ult: {last}\n"));
    }
    if let Some(ev) = state.feed.back() {
        out.push_str(&format!("Evento:   {ev}\n"));
    }
    if !state.status_msg.is_empty() {
        let msg = state.status_msg.clone();
        out.push_str(&format!("> {msg}\n"));
    }

    out.push_str(&format!(
        "\nTasti: {DIM}s{RESET}=start  {DIM}x{RESET}=stop  {DIM}r{RESET}=reload  \
         {DIM}c{RESET}=config  {DIM}t{RESET}=tcc  {DIM}q{RESET}/Ctrl+C=esci\n"
    ));
    out
}

/// Entry [`crate::run`] routes here: connect to the agent, hand-shake, paint.
/// Transport: Unix socket on macOS/Unix, named pipe on Windows — same
/// NDJSON 1.0 protocol either way.
pub fn run() -> Result<(), Error> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        client::run()
    } else {
        client::run_one_shot(&args)
    }
}

// ── Control-plane client: socket/pipe session + panel loop ──────────────────

mod client {
    use std::collections::HashMap;
    #[cfg(unix)]
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::net::UnixStream;
    #[cfg(unix)]
    use std::path::Path;
    #[cfg(all(test, unix))]
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{Receiver, Sender};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;
    #[cfg(unix)]
    use std::time::Instant;

    use crate::error::Error;
    use crate::protocol::{Frame, Response, StreamTransport, encode};
    #[cfg(unix)]
    use crate::protocol::UnixLineTransport as LineTransport;
    #[cfg(windows)]
    use crate::protocol::PipeLineTransport as LineTransport;
    #[cfg(unix)]
    use crate::tui::{HIDE, SHOW};
    use serde_json::Value;

    /// Human-readable control endpoint (for error messages).
    fn endpoint_display() -> String {
        #[cfg(unix)]
        {
            crate::paths::agent_endpoint().display().to_string()
        }
        #[cfg(windows)]
        {
            crate::paths::AGENT_PIPE_NAME.to_string()
        }
    }

    /// Control endpoint: socket path on Unix, pipe name on Windows.
    #[cfg(unix)]
    type Endpoint = std::path::PathBuf;
    #[cfg(windows)]
    type Endpoint = &'static str;

    fn agent_endpoint() -> Endpoint {
        #[cfg(unix)]
        {
            crate::paths::agent_endpoint()
        }
        #[cfg(windows)]
        {
            crate::paths::AGENT_PIPE_NAME
        }
    }

    /// Connect one line transport to the given endpoint.
    fn connect_agent_at(ep: &Endpoint) -> std::io::Result<LineTransport> {
        #[cfg(unix)]
        {
            let stream = UnixStream::connect(ep)?;
            LineTransport::new(stream)
        }
        #[cfg(windows)]
        {
            LineTransport::connect(ep)
        }
    }

    fn connect_agent() -> std::io::Result<LineTransport> {
        connect_agent_at(&agent_endpoint())
    }

    /// Open three transports on one endpoint: sync (handshake), writer,
    /// reader — the same underlying connection split for the session.
    fn open_streams_at(ep: &Endpoint) -> std::io::Result<(LineTransport, LineTransport, LineTransport)> {
        #[cfg(unix)]
        {
            let stream = UnixStream::connect(ep)?;
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            let sync = LineTransport::new(stream.try_clone()?)?;
            let writer = LineTransport::new(stream.try_clone()?)?;
            let reader = LineTransport::new(stream)?;
            Ok((sync, writer, reader))
        }
        #[cfg(windows)]
        {
            let t = LineTransport::connect(ep)?;
            let sync = t.duplicate()?;
            let writer = t.duplicate()?;
            Ok((sync, writer, t))
        }
    }

    use super::{
        CLIENT_PROTOCOL_VERSION, Command, DiscoverySelector, EXIT_DISCOVERY, EXIT_NO_AGENT,
        EXIT_PROTOCOL, EXIT_TRUST, EXIT_USAGE, OneShotCommand, TrustAction, UiState,
        apply_notification, build_request, engine_started_ok, merge_response,
        parse_line, render, version_compatible,
    };
    #[cfg(unix)]
    use super::command_for_key;

    const CLEAR: &str = "\x1b[2J";
    const HOME: &str = "\x1b[H";
    const BACKOFF_MIN: Duration = Duration::from_millis(500);
    const BACKOFF_MAX: Duration = Duration::from_secs(8);

    static RUNNING: AtomicBool = AtomicBool::new(true);

    fn running() -> bool {
        RUNNING.load(Ordering::Relaxed)
    }

    /// Message demuxed by the reader thread onto the main (UI) thread.
    pub enum ClientMsg {
        Frame(Frame),
        Closed,
    }

    /// A live agent session: writer half + push/response inbox.
    pub struct Session {
        writer: LineTransport,
        pub rx: Receiver<ClientMsg>,
        next_id: u64,
        _reader: JoinHandle<()>,
    }

    impl Session {
        /// Encode + send one command, returning its id (the caller maps
        /// id → Command to route the eventual Response).
        pub fn send(&mut self, cmd: &Command) -> std::io::Result<u64> {
            let id = self.next_id;
            self.next_id += 1;
            let Some(request) = build_request(id, cmd) else {
                // Quit is intercepted before dispatch; reaching this arm
                // means a non-wire command slipped through — refuse to send.
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "command has no wire representation",
                ));
            };
            let line = encode(&request)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            self.writer.send_line(&line)?;
            Ok(id)
        }
    }

    /// One synchronous request/response on the handshake stream (used *before*
    /// the reader thread exists). Blank lines and other frames are skipped;
    /// EOF is an error.
    fn rpc_sync(
        t: &mut LineTransport,
        id_gen: &mut u64,
        cmd: &Command,
    ) -> std::io::Result<Response> {
        let id = *id_gen;
        *id_gen += 1;
        let Some(request) = build_request(id, cmd) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "command has no wire representation",
            ));
        };
        let line = encode(&request)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        t.send_line(&line)?;
        loop {
            match t.read_line()? {
                None => return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof)),
                Some(line) => {
                    if let Ok(Some(Frame::Response(r))) = parse_line(&line) {
                        if r.id == id {
                            return Ok(r);
                        }
                    }
                }
            }
        }
    }

    fn response_result(response: Response, stage: &str) -> Result<Value, String> {
        if let Some(error) = response.error {
            return Err(format!("{stage}: {}", error.msg));
        }
        response
            .result
            .ok_or_else(|| format!("{stage}: missing result"))
    }

    fn trust_device_id(identity: &Value) -> Result<String, String> {
        let identity: crate::protocol::DeviceIdentity = serde_json::from_value(identity.clone())
            .map_err(|error| format!("invalid discovery identity: {error}"))?;
        identity.validate().map_err(str::to_string)?;
        Ok(format!(
            "0x{:04x}:0x{:04x}:0x{:04x}:0x{:04x}:0x{:08x}",
            identity.vid, identity.pid, identity.usage_page, identity.usage, identity.location,
        ))
    }

    fn one_shot_selector(config: &Value, index: usize) -> Result<DiscoverySelector, String> {
        let entry = config["device"]["seize"]
            .as_array()
            .and_then(|entries| entries.get(index))
            .ok_or_else(|| "config index out of range".to_string())?;
        let identity = entry["identity"]["trust"].as_str().unwrap_or("pending");
        if !identity.eq_ignore_ascii_case("pending") {
            return Err("config entry trust is not pending".into());
        }
        let number = |key: &str| -> Result<u16, String> {
            let raw = entry[key]
                .as_str()
                .ok_or_else(|| format!("config entry missing {key}"))?;
            let raw = raw
                .strip_prefix("0x")
                .or_else(|| raw.strip_prefix("0X"))
                .unwrap_or(raw);
            u16::from_str_radix(raw, 16).map_err(|_| format!("invalid config entry {key}"))
        };
        let selector = DiscoverySelector {
            vid: number("vendor_id")?,
            pid: number("product_id")?,
            usage_page: u16::try_from(
                entry["usage_page"]
                    .as_u64()
                    .ok_or("config entry missing usage_page")?,
            )
            .map_err(|_| "config entry usage_page out of u16 range")?,
            usage: u16::try_from(
                entry["usage"]
                    .as_u64()
                    .ok_or("config entry missing usage")?,
            )
            .map_err(|_| "config entry usage out of u16 range")?,
        };
        selector.validate().map_err(str::to_string)?;
        Ok(selector)
    }

    /// Run discovery and optional trust without entering raw mode or opening a
    /// second connection. The lease token is only emitted for discover-only.
    pub fn run_one_shot(args: &[String]) -> Result<(), Error> {
        let command = match super::parse_one_shot_args(args) {
            Ok(command) => command,
            Err(error) => {
                println!("{}", serde_json::json!({"error": error}));
                std::process::exit(EXIT_USAGE);
            }
        };
        if let OneShotCommand::Simple(cmd) = command {
            let mut transport = match connect_agent() {
                Ok(t) => t,
                Err(error) => {
                    println!("{}", serde_json::json!({"error": error.to_string()}));
                    std::process::exit(EXIT_NO_AGENT);
                }
            };
            #[cfg(unix)]
            let _ = transport.set_read_timeout(Some(Duration::from_secs(5)));
            let mut id = 0;
            let hello = rpc_sync(&mut transport, &mut id, &Command::Hello)
                .unwrap_or_else(|e| {
                    println!("{}", serde_json::json!({"error": format!("hello: {e}")}));
                    std::process::exit(EXIT_PROTOCOL);
                });
            if let Some(err) = hello.error {
                println!("{}", serde_json::json!({"error": err.msg}));
                std::process::exit(EXIT_PROTOCOL);
            }
            let resp = rpc_sync(&mut transport, &mut id, &cmd).unwrap_or_else(|e| {
                println!("{}", serde_json::json!({"error": e.to_string()}));
                std::process::exit(EXIT_PROTOCOL);
            });
            match resp.error {
                Some(err) => {
                    println!("{}", serde_json::json!({"error": err.msg}));
                    std::process::exit(EXIT_TRUST);
                }
                None => {
                    println!("{}", serde_json::json!({"ok": true, "result": resp.result.unwrap_or(serde_json::Value::Null)}));
                }
            }
            return Ok(());
        }
        let OneShotCommand::Discover {
            config_index,
            trust,
            identity_index,
        } = command
        else {
            unreachable!("Simple commands return early above")
        };
        // parse_one_shot_args enforces trust ⇔ identity_index; bound once here
        // so the trust path below fails explicitly instead of unwrapping.
        let identity_index = identity_index.ok_or_else(|| {
            Error::Other("--identity-index is required with --pin or --block".to_string())
        })?;
        let mut transport = match connect_agent() {
            Ok(t) => t,
            Err(error) => {
                println!("{}", serde_json::json!({"error": error.to_string()}));
                std::process::exit(EXIT_NO_AGENT);
            }
        };
        #[cfg(unix)]
        let _ = transport.set_read_timeout(Some(Duration::from_secs(5)));
        let mut id = 0;
        let fail = |code: i32, stage: &str, error: String| -> ! {
            println!(
                "{}",
                serde_json::json!({"error": format!("{stage}: {error}")})
            );
            std::process::exit(code)
        };
        let hello = rpc_sync(&mut transport, &mut id, &Command::Hello)
            .unwrap_or_else(|e| fail(EXIT_PROTOCOL, "hello", e.to_string()));
        let version = hello
            .result
            .as_ref()
            .and_then(|r| r["version"].as_str())
            .unwrap_or("");
        if !version_compatible(version) {
            fail(EXIT_PROTOCOL, "hello", "incompatible protocol".into());
        }
        let config = rpc_sync(&mut transport, &mut id, &Command::ConfigGet)
            .map_err(|e| Error::Other(e.to_string()))
            .and_then(|r| response_result(r, "config").map_err(Error::Other))
            .unwrap_or_else(|e| fail(EXIT_PROTOCOL, "config", e.to_string()));
        let selector = one_shot_selector(&config, config_index)
            .unwrap_or_else(|e| fail(EXIT_USAGE, "config", e));
        let status = rpc_sync(&mut transport, &mut id, &Command::EngineStatus)
            .unwrap_or_else(|e| fail(EXIT_PROTOCOL, "status", e.to_string()));
        let status =
            response_result(status, "status").unwrap_or_else(|e| fail(EXIT_PROTOCOL, "status", e));
        let was_running = status["state"].as_str() == Some("running")
            || status["state"].as_str() == Some("starting");
        if was_running {
            let stopped = rpc_sync(&mut transport, &mut id, &Command::EngineStop)
                .unwrap_or_else(|e| fail(EXIT_PROTOCOL, "stop", e.to_string()));
            let stopped =
                response_result(stopped, "stop").unwrap_or_else(|e| fail(EXIT_PROTOCOL, "stop", e));
            if stopped["state"].as_str() != Some("stopped")
                || stopped["daemon"]["seize_active"].as_bool() == Some(true)
            {
                fail(
                    EXIT_PROTOCOL,
                    "stop",
                    "engine did not acknowledge stopped/released".into(),
                );
            }
        }
        let discover_index = u32::try_from(config_index)
            .map_err(|_| "config index out of u32 range".to_string())
            .unwrap_or_else(|e| fail(EXIT_USAGE, "config", e));
        let discovered = rpc_sync(
            &mut transport,
            &mut id,
            &Command::DeviceDiscover {
                selector,
                index: discover_index,
            },
        )
        .unwrap_or_else(|e| fail(EXIT_DISCOVERY, "discover", e.to_string()));
        let discovered = response_result(discovered, "discover")
            .unwrap_or_else(|e| fail(EXIT_DISCOVERY, "discover", e));
        let token = discovered["lease_token"].as_str().unwrap_or("").to_string();
        let identities = discovered["identities"].clone();
        let Some(action) = trust else {
            println!(
                "{}",
                serde_json::json!({"status":"complete", "config_index":config_index, "identities":identities, "lease_token":token, "expires_in_ms":discovered["expires_in_ms"]})
            );
            return Ok(());
        };
        let selected = identity_index;
        let identity = identities
            .as_array()
            .and_then(|items| items.get(selected))
            .unwrap_or_else(|| fail(EXIT_USAGE, "identity", "identity index out of range".into()));
        let device_id =
            trust_device_id(identity).unwrap_or_else(|e| fail(EXIT_USAGE, "identity", e));
        let trust_command = match action {
            TrustAction::Pin => Command::TrustPin {
                device_id,
                lease_token: token,
            },
            TrustAction::Block => Command::TrustBlock {
                device_id,
                lease_token: token,
            },
        };
        rpc_sync(&mut transport, &mut id, &trust_command)
            .map_err(|e| Error::Other(e.to_string()))
            .and_then(|r| response_result(r, "trust").map_err(Error::Other))
            .unwrap_or_else(|e| fail(EXIT_TRUST, "trust", e.to_string()));
        if was_running {
            let started = rpc_sync(&mut transport, &mut id, &Command::EngineStart)
                .unwrap_or_else(|e| fail(EXIT_PROTOCOL, "restart", e.to_string()));
            let started = response_result(started, "restart")
                .unwrap_or_else(|e| fail(EXIT_PROTOCOL, "restart", e));
            // Right after a reseize the agent may legitimately answer
            // "starting" (seize not confirmed yet); only "error"/"stopped"
            // (or an unknown state) are failures.
            let restarted_state = started["state"].as_str();
            if !engine_started_ok(restarted_state) {
                fail(
                    EXIT_PROTOCOL,
                    "restart",
                    format!("engine did not acknowledge running/starting (got {restarted_state:?})"),
                );
            }
        }
        println!(
            "{}",
            serde_json::json!({"status":"trusted", "action":match action { TrustAction::Pin => "pin", TrustAction::Block => "block" }, "config_index":config_index, "identity_index":selected, "engine_restarted":was_running})
        );
        Ok(())
    }

    /// Read frames until EOF/tear, forwarding to the UI thread; EOF becomes a
    /// single `Closed` message so the loop can start the reconnect backoff.
    fn reader_loop(mut t: LineTransport, tx: Sender<ClientMsg>) {
        loop {
            match t.read_line() {
                Ok(Some(line)) => {
                    if let Ok(Some(frame)) = parse_line(&line) {
                        if tx.send(ClientMsg::Frame(frame)).is_err() {
                            return; // UI thread gone
                        }
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }
        let _ = tx.send(ClientMsg::Closed);
    }

    /// Connect + handshake (`Hello`, major-version gate, `LogTail{follow:true}`).
    /// The agent requires Hello as the very first frame (docs/protocol.md),
    /// hence the synchronous phase here before the reader thread starts.
    pub fn open_session() -> Result<(Session, UiState), std::io::Error> {
        open_session_at(&agent_endpoint())
    }

    fn open_session_at(ep: &Endpoint) -> Result<(Session, UiState), std::io::Error> {
        // Bounded handshake on the sync half, then back to blocking reads.
        let (mut sync, writer_t, reader_t) = open_streams_at(ep)?;
        let mut id_gen = 0u64;

        let hello = rpc_sync(&mut sync, &mut id_gen, &Command::Hello)?;
        let version = hello
            .result
            .as_ref()
            .and_then(|r| r["version"].as_str())
            .unwrap_or("");
        if !version_compatible(version) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "protocollo incompatibile: agent={version:?}, client=\
                     {CLIENT_PROTOCOL_VERSION:?} — aggiornare hagibis"
                ),
            ));
        }
        let mut state = UiState::default();
        merge_response(&mut state, &Command::Hello, &hello);

        let logtail = rpc_sync(&mut sync, &mut id_gen, &Command::LogTail { follow: true })?;
        merge_response(&mut state, &Command::LogTail { follow: true }, &logtail);

        // The timeout is socket-wide and shared with the clones: clear it so
        // the reader thread's blocking read never sees a WouldBlock.
        #[cfg(unix)]
        {
            use crate::protocol::UnixLineTransport as ULT;
            let _ = ULT::clear_timeouts(&sync);
        }
        drop(sync);

        let (tx, rx) = std::sync::mpsc::channel();
        let writer = writer_t;
        let reader = thread::Builder::new()
            .name("cli-rpc-reader".into())
            .spawn(move || reader_loop(reader_t, tx))?;
        Ok((
            Session {
                writer,
                rx,
                next_id: id_gen,
                _reader: reader,
            },
            state,
        ))
    }

    /// Raw-mode stdin guard: restores the original termios on drop.
    #[cfg(unix)]
    struct RawTerminal {
        original: libc::termios,
    }

    #[cfg(unix)]
    impl RawTerminal {
        fn enable() -> Option<Self> {
            unsafe {
                let mut t: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(libc::STDIN_FILENO, &mut t) != 0 {
                    return None;
                }
                let mut raw = t;
                raw.c_lflag &= !(libc::ICANON | libc::ECHO);
                raw.c_cc[libc::VMIN] = 0;
                raw.c_cc[libc::VTIME] = 0;
                if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) != 0 {
                    return None;
                }
                Some(Self { original: t })
            }
        }
    }

    #[cfg(unix)]
    impl Drop for RawTerminal {
        fn drop(&mut self) {
            unsafe {
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.original);
            }
        }
    }

    /// Non-blocking single-key read; `timeout` doubles as the loop tick so
    /// key handling and redraw cadence share one `poll`.
    #[cfg(unix)]
    fn read_key(timeout: Duration) -> Option<u8> {
        let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut pfd, 1, ms) } <= 0 {
            return None;
        }
        let mut buf = [0u8; 1];
        let n = unsafe { libc::read(libc::STDIN_FILENO, buf.as_mut_ptr() as *mut libc::c_void, 1) };
        if n == 1 { Some(buf[0]) } else { None }
    }

    /// Send one command and register its id for response routing. A failed
    /// write means the agent vanished: tear the session down.
    fn dispatch(
        session: &mut Option<Session>,
        state: &mut UiState,
        pending: &mut HashMap<u64, Command>,
        cmd: &Command,
    ) {
        let Some(s) = session.as_mut() else { return };
        match s.send(cmd) {
            Ok(id) => {
                pending.insert(id, cmd.clone());
            }
            Err(e) => {
                state.status_msg = format!("invio non riuscito: {e}");
                drop(session.take());
                mark_disconnected(state, pending);
            }
        }
    }

    fn mark_disconnected(state: &mut UiState, pending: &mut HashMap<u64, Command>) {
        state.connected = false;
        state.reconnect_attempt = 0;
        pending.clear(); // per-session ids restart at 0 after a reconnect
    }

    /// Read-only state refresh after (re)connect.
    fn refresh(
        session: &mut Option<Session>,
        state: &mut UiState,
        pending: &mut HashMap<u64, Command>,
    ) {
        for cmd in [
            Command::EngineStatus,
            Command::ConfigGet,
            Command::TccStatus,
        ] {
            dispatch(session, state, pending, &cmd);
        }
    }

    pub fn run() -> Result<(), Error> {
        // Ctrl+C: raw mode delivers the 0x03 byte (→ Quit); this flag still
        // catches SIGINT when raw mode could not be enabled (piped stdin).
        if let Err(e) = ctrlc::set_handler(|| RUNNING.store(false, Ordering::Relaxed)) {
            eprintln!("avviso: Ctrl+C non intercettabile ({e}) — usa 'q' o kill il processo");
        }

        let socket_disp = endpoint_display();

        let (first, mut state) = match open_session() {
            Ok(s) => s,
            Err(e) => {
                #[cfg(unix)]
                let hint = "L'agent ('hagibis-agent') non risulta in esecuzione. Avviarlo con:\n  \
                     hagibis-agent\n\
                     oppure, se installato come LaunchAgent:\n  \
                     launchctl bootstrap gui/$UID \\\n    \
                     ~/Library/LaunchAgents/com.gabrielebaldassarre.override-hub.agent.plist";
                #[cfg(windows)]
                let hint = "L'agent ('hagibis-agent.exe') non risulta in esecuzione.\n  \
                     Avviarlo con: hagibis-agent.exe\n\
                     oppure eseguire scripts\\install.ps1 per l'avvio automatico al logon.";
                eprintln!("Errore: agent non raggiungibile su {socket_disp}\n  causa: {e}\n\n{hint}");
                std::process::exit(EXIT_NO_AGENT);
            }
        };
        #[cfg(unix)]
        return tui_loop(socket_disp, first, state);
        #[cfg(windows)]
        return line_loop(socket_disp, first, state);
    }

    /// Windows interactive loop: line-oriented commands on stdin (Windows
    /// has no termios raw mode here); responses and pushes print as they
    /// arrive. Commands: start stop status reload config trust quit.
    #[cfg(windows)]
    fn line_loop(socket_disp: String, first: Session, mut state: UiState) -> Result<(), Error> {
        use std::io::BufRead;
        let mut session = Some(first);
        state.connected = true;
        let mut pending: HashMap<u64, Command> = HashMap::new();
        refresh(&mut session, &mut state, &mut pending);
        println!("Hagibis Mapping — agent su {socket_disp}");
        println!("Comandi: start | stop | status | reload | config | trust | quit");
        let stdin = std::io::stdin();
        loop {
            // Drain pending frames first (non-blocking).
            if let Some(s) = session.as_mut() {
                while let Ok(msg) = s.rx.try_recv() {
                    match msg {
                        ClientMsg::Frame(Frame::Response(r)) => {
                            if let Some(cmd) = pending.remove(&r.id) {
                                merge_response(&mut state, &cmd, &r);
                            }
                            println!("{}", render(&state, &socket_disp));
                        }
                        ClientMsg::Frame(Frame::Notification(n)) => {
                            apply_notification(&mut state, &n);
                            println!("{}", render(&state, &socket_disp));
                        }
                        ClientMsg::Frame(Frame::Request(_)) => {}
                        ClientMsg::Closed => {
                            session = None;
                            mark_disconnected(&mut state, &mut pending);
                            break;
                        }
                    }
                }
            }
            if session.is_none() {
                match open_session() {
                    Ok((s, mut fresh)) => {
                        fresh.connected = true;
                        state = fresh;
                        session = Some(s);
                        refresh(&mut session, &mut state, &mut pending);
                    }
                    Err(_) => {
                        eprintln!("agent non raggiungibile su {socket_disp}; riprovo tra 2s");
                        thread::sleep(Duration::from_secs(2));
                        continue;
                    }
                }
            }
            print!("> ");
            let _ = std::io::Write::flush(&mut std::io::stdout());
            let mut line = String::new();
            if stdin.lock().read_line(&mut line).unwrap_or(0) == 0 {
                break Ok(());
            }
            let cmd = match line.trim().to_ascii_lowercase().as_str() {
                "start" => Some(Command::EngineStart),
                "stop" => Some(Command::EngineStop),
                "status" => Some(Command::EngineStatus),
                "reload" => Some(Command::ConfigReload),
                "config" => Some(Command::ConfigGet),
                "trust" => Some(Command::TrustList),
                "quit" | "q" | "exit" => break Ok(()),
                "" => None,
                other => {
                    eprintln!("comando sconosciuto: {other}");
                    None
                }
            };
            if let Some(cmd) = cmd {
                dispatch(&mut session, &mut state, &mut pending, &cmd);
            }
        }
    }

    #[cfg(unix)]
    fn tui_loop(socket_disp: String, first: Session, mut state: UiState) -> Result<(), Error> {
        let mut session = Some(first);
        state.connected = true;
        let mut pending: HashMap<u64, Command> = HashMap::new();
        refresh(&mut session, &mut state, &mut pending);

        let _raw = RawTerminal::enable(); // None ⇒ keys lost, display + SIGINT ok
        let mut stdout = std::io::stdout();
        write!(stdout, "{HIDE}")?;
        stdout.flush()?;

        let mut last_poll = Instant::now();
        let mut backoff = BACKOFF_MIN;
        let mut next_retry = Instant::now() + backoff;

        let result: Result<(), Error> = loop {
            if let Some(key) = read_key(Duration::from_millis(100)) {
                if let Some(cmd) = command_for_key(key) {
                    match cmd {
                        Command::Quit => break Ok(()),
                        _ if state.connected => {
                            dispatch(&mut session, &mut state, &mut pending, &cmd);
                        }
                        _ => {
                            state.status_msg = "agent non connesso — comandi in pausa".into();
                        }
                    }
                }
            }

            // Drain frames pushed by the reader thread.
            let mut closed = false;
            if let Some(s) = session.as_mut() {
                while let Ok(msg) = s.rx.try_recv() {
                    match msg {
                        ClientMsg::Frame(Frame::Response(r)) => {
                            if let Some(cmd) = pending.remove(&r.id) {
                                merge_response(&mut state, &cmd, &r);
                            }
                        }
                        ClientMsg::Frame(Frame::Notification(n)) => {
                            apply_notification(&mut state, &n);
                        }
                        ClientMsg::Frame(Frame::Request(_)) => {} // agent never asks
                        ClientMsg::Closed => {
                            closed = true;
                            break;
                        }
                    }
                }
            }
            if closed {
                drop(session.take());
                mark_disconnected(&mut state, &mut pending);
                next_retry = Instant::now() + backoff;
            }

            // Reconnect with capped exponential backoff; open_session re-runs
            // the mandatory Hello after any stream drop (protocol.md).
            if session.is_none() && running() && Instant::now() >= next_retry {
                state.reconnect_attempt += 1;
                match open_session() {
                    Ok((s, mut fresh)) => {
                        fresh.connected = true;
                        fresh.mapping = state.mapping.clone();
                        fresh.tcc = state.tcc.clone();
                        state = fresh;
                        session = Some(s);
                        backoff = BACKOFF_MIN;
                        refresh(&mut session, &mut state, &mut pending);
                    }
                    Err(_) => {
                        backoff = (backoff * 2).min(BACKOFF_MAX);
                        next_retry = Instant::now() + backoff;
                    }
                }
            }

            // ~1 s EngineStatus poll; pushes keep the panel fresh in between.
            if session.is_some() && last_poll.elapsed() >= Duration::from_secs(1) {
                last_poll = Instant::now();
                dispatch(
                    &mut session,
                    &mut state,
                    &mut pending,
                    &Command::EngineStatus,
                );
            }

            if !running() {
                break Ok(()); // SIGINT outside raw mode
            }
            let frame = format!("{CLEAR}{HOME}{}", render(&state, &socket_disp));
            if write!(stdout, "{frame}").is_err() || stdout.flush().is_err() {
                break Ok(()); // terminal gone
            }
            if !running() {
                break Ok(());
            }
        };

        // Restore cursor on every exit path (error or clean quit).
        let _ = write!(stdout, "{SHOW}\n");
        let _ = stdout.flush();
        result
    }

    #[cfg(all(test, unix))]
    mod tests {
        use super::*;
        use crate::protocol::{Event, Method, Notification, UnixLineTransport};
        use serde_json::{Value, json};
        use std::os::unix::net::{UnixListener, UnixStream as US};
        use std::sync::mpsc;

        /// Read one request, reply `result` under its id, return the method.
        fn scripted_reply(t: &mut UnixLineTransport, result: Value) -> Method {
            let line = t.read_line().unwrap().unwrap();
            let Frame::Request(req) = parse_line(&line).unwrap().unwrap() else {
                panic!("request expected")
            };
            let m = req.method.clone();
            let ok = encode(&Frame::Response(Response::ok(req.id, result))).unwrap();
            t.send_line(&ok).unwrap();
            m
        }

        #[test]
        fn one_shot_selector_rejects_out_of_range_numbers_instead_of_truncating() {
            let entry = |usage_page: serde_json::Value, usage: serde_json::Value| {
                json!({
                    "device": {"seize": [{
                        "vendor_id": "0x05AC", "product_id": "0x029C",
                        "usage_page": usage_page, "usage": usage,
                        "identity": {"trust": "pending"}
                    }]}
                })
            };
            // 0x10000 does not fit u16: error, not a truncating `as u16`.
            let e = one_shot_selector(&entry(json!(0x10000), json!(1)), 0).unwrap_err();
            assert!(e.contains("usage_page"), "{e}");
            let e = one_shot_selector(&entry(json!(1), json!(70000)), 0).unwrap_err();
            assert!(e.contains("usage"), "{e}");
            // In-range values still parse.
            let s = one_shot_selector(&entry(json!(0x000C), json!(0x0001)), 0).unwrap();
            assert_eq!((s.vid, s.pid, s.usage_page, s.usage), (0x05AC, 0x029C, 0x0C, 1));
        }

        #[test]
        fn rpc_sync_skips_blank_and_notification_lines() {
            let (ca, sb) = US::pair().unwrap();
            let mut client = UnixLineTransport::new(ca).unwrap();
            let mut server = UnixLineTransport::new(sb).unwrap();
            let h = thread::spawn(move || {
                server.send_line("").unwrap();
                let n = encode(&Frame::Notification(Notification::new(
                    Event::TccDenied,
                    None,
                )))
                .unwrap();
                server.send_line(&n).unwrap();
                let m = scripted_reply(&mut server, json!({"state": "stopped"}));
                assert!(matches!(m, Method::EngineStatus));
            });
            let mut id = 5;
            let r = rpc_sync(&mut client, &mut id, &Command::EngineStatus).unwrap();
            assert_eq!(r.id, 5);
            assert_eq!(id, 6);
            assert_eq!(r.result.unwrap()["state"], "stopped");
            drop(client);
            h.join().unwrap();
        }

        #[test]
        fn rpc_sync_reports_eof() {
            let (ca, sb) = US::pair().unwrap();
            let mut client = UnixLineTransport::new(ca).unwrap();
            let mut id = 0;
            let h = thread::spawn(move || drop(sb));
            h.join().unwrap();
            // A queued request still writes; the read must error cleanly.
            let e = rpc_sync(&mut client, &mut id, &Command::Hello).unwrap_err();
            assert!(
                matches!(
                    e.kind(),
                    std::io::ErrorKind::UnexpectedEof
                        | std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::ConnectionReset
                ),
                "{:?}",
                e.kind()
            );
        }

        #[test]
        fn discovery_identity_builds_canonical_trust_id_for_pin_and_block() {
            let identity = json!({
                "device_id": "0x1234ABCD",
                "vid": 0x0C76,
                "pid": 0x1710,
                "usage_page": 0x0001,
                "usage": 0x0080,
                "location": 0x1234ABCD,
                "product": "UC-1102"
            });
            let device_id = trust_device_id(&identity).unwrap();
            assert_eq!(device_id, "0x0c76:0x1710:0x0001:0x0080:0x1234abcd");
            for command in [
                Command::TrustPin {
                    device_id: device_id.clone(),
                    lease_token: "lease".into(),
                },
                Command::TrustBlock {
                    device_id,
                    lease_token: "lease".into(),
                },
            ] {
                let wire = encode(&build_request(9, &command).unwrap()).unwrap();
                assert!(wire.contains("0x0c76:0x1710:0x0001:0x0080:0x1234abcd"));
                assert!(wire.contains("\"lease_token\":\"lease\""));
            }
        }

        #[test]
        fn malformed_discovery_identity_is_rejected_before_trust() {
            let cases = [
                json!({"device_id":"0x12345678","vid":1,"pid":2,"usage_page":3,"location":0x12345678,"product":"x"}),
                json!({"device_id":"0x12345678","vid":1,"pid":2,"usage_page":3,"usage":0,"location":0x12345678,"product":"x"}),
                json!({"device_id":"0x12345678","vid":1,"pid":2,"usage_page":3,"usage":4,"location":0x87654321u32,"product":"x"}),
                json!({"device_id":"0x12345678","vid":65536,"pid":2,"usage_page":3,"usage":4,"location":0x12345678,"product":"x"}),
            ];
            for identity in cases {
                assert!(trust_device_id(&identity).is_err());
            }
        }

        #[test]
        fn open_session_handshakes_then_ids_continue() {
            let dir = std::env::temp_dir().join("override-hub-cli-open-session");
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let sock = dir.join("agent.sock");
            let listener = UnixListener::bind(&sock).unwrap();
            let hello = json!({"version": "1.0", "agent": "hagibis_hub_mapper test"});
            let agent = thread::spawn(move || {
                let (s, _) = listener.accept().unwrap();
                let mut t = UnixLineTransport::new(s).unwrap();
                assert!(matches!(
                    scripted_reply(&mut t, hello.clone()),
                    Method::Hello { .. }
                ));
                assert!(matches!(
                    scripted_reply(&mut t, json!({"lines": ["[info] boot"], "follow": true})),
                    Method::LogTail { follow: true }
                ));
                // Hand the client a short window to emit its refresh burst,
                // then hang up (EOF ⇒ Closed on the reader thread).
                std::thread::sleep(Duration::from_millis(200));
            });

            let (mut session, state) = open_session_at(&sock).unwrap();
            assert_eq!(state.agent, "hagibis_hub_mapper test");
            assert_eq!(state.log_lines.len(), 1);
            assert_eq!(session.send(&Command::EngineStart).unwrap(), 2);
            assert_eq!(session.send(&Command::EngineStop).unwrap(), 3);
            drop(session);
            agent.join().unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn open_session_rejects_incompatible_major() {
            let dir = std::env::temp_dir().join("override-hub-cli-badver");
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let sock = dir.join("agent.sock");
            let listener = UnixListener::bind(&sock).unwrap();
            let agent = thread::spawn(move || {
                let (s, _) = listener.accept().unwrap();
                let mut t = UnixLineTransport::new(s).unwrap();
                assert!(matches!(
                    scripted_reply(&mut t, json!({"version": "2.0", "agent": "x"})),
                    Method::Hello { .. }
                ));
            });
            let e = match open_session_at(&sock) {
                Err(e) => e,
                Ok(_) => panic!("incompatible major must be rejected"),
            };
            assert!(e.to_string().contains("protocollo incompatibile"), "{e}");
            agent.join().unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn open_session_connect_error_when_no_socket() {
            let r = open_session_at(&PathBuf::from("/tmp/definitely-not-hagibis.sock"));
            assert!(r.is_err());
        }

        #[test]
        fn reader_loop_delivers_frames_in_order_then_closed() {
            let (ca, sb) = US::pair().unwrap();
            let mut server = UnixLineTransport::new(sb).unwrap();
            let (tx, rx) = mpsc::channel();
            let h = thread::spawn(move || reader_loop(UnixLineTransport::new(ca).unwrap(), tx));
            server
                .send_line(&encode(&Frame::Response(Response::ok(1, json!(null)))).unwrap())
                .unwrap();
            server
                .send_line(
                    &encode(&Frame::Notification(Notification::new(
                        Event::LogLine,
                        Some(json!({"line": "hi"})),
                    )))
                    .unwrap(),
                )
                .unwrap();
            server.send_line("").unwrap();
            drop(server);
            assert!(matches!(
                rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                ClientMsg::Frame(Frame::Response(r)) if r.id == 1
            ));
            assert!(matches!(
                rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                ClientMsg::Frame(Frame::Notification(_))
            ));
            assert!(matches!(
                rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                ClientMsg::Closed
            ));
            h.join().unwrap();
        }

        #[test]
        fn dispatch_on_dead_session_marks_disconnected() {
            // A session whose peer dropped fails on send → tear-down path.
            let dir = std::env::temp_dir().join("override-hub-cli-dead");
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let sock = dir.join("agent.sock");
            let listener = UnixListener::bind(&sock).unwrap();
            let hello = json!({"version": "1.0", "agent": "x"});
            let agent = thread::spawn(move || {
                let (s, _) = listener.accept().unwrap();
                let mut t = UnixLineTransport::new(s).unwrap();
                scripted_reply(&mut t, hello);
                scripted_reply(&mut t, json!({"lines": [], "follow": true}));
                // Give the handshake-phase stream a beat, then hang up hard.
                std::thread::sleep(Duration::from_millis(150));
                drop(t);
            });
            let (first, mut state) = open_session_at(&sock).unwrap();
            state.connected = true;
            let mut session = Some(first);
            let mut pending = HashMap::new();
            // The reader thread must surface the peer's EOF as Closed, and
            // the tear-down path must leave the state disconnected.
            let mut saw_closed = false;
            for _ in 0..100 {
                match session
                    .as_mut()
                    .unwrap()
                    .rx
                    .recv_timeout(Duration::from_millis(50))
                {
                    Ok(ClientMsg::Closed) => {
                        saw_closed = true;
                        break;
                    }
                    Ok(ClientMsg::Frame(_)) => continue,
                    Err(_) => continue, // timeout: keep waiting inside the window
                }
            }
            assert!(saw_closed, "reader never delivered Closed after EOF");
            mark_disconnected(&mut state, &mut pending);
            assert!(!state.connected);
            assert!(pending.is_empty());
            drop(session.take());
            agent.join().unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::protocol::{Notification, encode};
    use serde_json::json;

    #[test]
    fn build_request_maps_commands_to_wire_methods() {
        assert_eq!(
            encode(&build_request(7, &Command::EngineStart).unwrap()).unwrap(),
            r#"{"id":7,"method":"EngineStart"}"#
        );
        assert_eq!(
            encode(&build_request(8, &Command::EngineStop).unwrap()).unwrap(),
            r#"{"id":8,"method":"EngineStop"}"#
        );
        assert_eq!(
            encode(&build_request(9, &Command::EngineStatus).unwrap()).unwrap(),
            r#"{"id":9,"method":"EngineStatus"}"#
        );
        assert_eq!(
            encode(&build_request(10, &Command::ConfigGet).unwrap()).unwrap(),
            r#"{"id":10,"method":"ConfigGet"}"#
        );
        assert_eq!(
            encode(&build_request(11, &Command::ConfigReload).unwrap()).unwrap(),
            r#"{"id":11,"method":"ConfigReload"}"#
        );
        assert_eq!(
            encode(&build_request(12, &Command::TccStatus).unwrap()).unwrap(),
            r#"{"id":12,"method":"TccStatus"}"#
        );
        assert_eq!(
            encode(&build_request(13, &Command::LogTail { follow: true }).unwrap()).unwrap(),
            r#"{"id":13,"method":{"LogTail":{"follow":true}}}"#
        );
        assert_eq!(
            encode(&build_request(4, &Command::LogTail { follow: false }).unwrap()).unwrap(),
            r#"{"id":4,"method":{"LogTail":{"follow":false}}}"#
        );
        assert_eq!(
            encode(&build_request(0, &Command::Hello).unwrap()).unwrap(),
            format!(r#"{{"id":0,"method":{{"Hello":{{"version":"{CLIENT_PROTOCOL_VERSION}"}}}}}}"#)
        );
        // Quit is local-only: it must be impossible to encode on the wire.
        assert!(build_request(99, &Command::Quit).is_none());
    }

    #[test]
    fn engine_start_accepts_running_or_starting_only() {
        // After a reseize the agent may legitimately still be "starting";
        // only error/stopped (or garbage) are failures.
        assert!(engine_started_ok(Some("running")));
        assert!(engine_started_ok(Some("starting")));
        assert!(!engine_started_ok(Some("error")));
        assert!(!engine_started_ok(Some("stopped")));
        assert!(!engine_started_ok(Some("bogus")));
        assert!(!engine_started_ok(None));
    }

    #[test]
    fn key_bindings_map_to_commands() {
        assert_eq!(command_for_key(b's'), Some(Command::EngineStart));
        assert_eq!(command_for_key(b'x'), Some(Command::EngineStop));
        assert_eq!(command_for_key(b'r'), Some(Command::ConfigReload));
        assert_eq!(command_for_key(b'c'), Some(Command::ConfigGet));
        assert_eq!(command_for_key(b't'), Some(Command::TccStatus));
        assert_eq!(command_for_key(b'q'), Some(Command::Quit));
        assert_eq!(command_for_key(0x03), Some(Command::Quit));
        assert_eq!(command_for_key(b'z'), None);
        assert_eq!(command_for_key(b'\n'), None);
    }

    #[test]
    fn parse_line_demuxes_frame_shapes_and_ignores_blanks() {
        assert_eq!(parse_line("").unwrap(), None);
        assert_eq!(parse_line("  \n").unwrap(), None);

        let f = parse_line(r#"{"id":1,"result":{"state":"running"}}"#)
            .unwrap()
            .unwrap();
        match f {
            Frame::Response(r) => {
                assert_eq!(r.id, 1);
                assert_eq!(r.result.unwrap()["state"], "running");
            }
            other => panic!("response expected, got {other:?}"),
        }

        let f = parse_line(r#"{"event":"EngineStateChanged","payload":{"state":"stopped"}}"#)
            .unwrap()
            .unwrap();
        match f {
            Frame::Notification(n) => assert_eq!(n.event, Event::EngineStateChanged),
            other => panic!("notification expected, got {other:?}"),
        }

        let f = parse_line(r#"{"id":2,"error":{"code":2,"msg":"engine stopped"}}"#)
            .unwrap()
            .unwrap();
        assert!(matches!(f, Frame::Response(r) if r.error.is_some()));

        assert!(parse_line("not json").is_err());
    }

    #[test]
    fn version_gate_uses_major_only() {
        assert!(version_compatible("1.0"));
        assert!(version_compatible("1.7"));
        assert!(!version_compatible("2.0"));
        assert!(!version_compatible(""));
    }

    #[test]
    fn one_shot_parser_requires_explicit_pending_index_and_action_index() {
        let args = |items: &[&str]| items.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        assert!(parse_one_shot_args(&args(&["discover", "--config-index", "1"])).is_ok());
        assert!(parse_one_shot_args(&args(&["discover"])).is_err());
        assert!(parse_one_shot_args(&args(&["discover", "--config-index", "1", "--pin"])).is_err());
        assert!(
            parse_one_shot_args(&args(&[
                "discover",
                "--config-index",
                "1",
                "--block",
                "--identity-index",
                "0",
            ]))
            .is_ok()
        );
    }

    #[test]
    fn merge_response_reads_engine_status_errors_and_start_stop() {
        let mut st = UiState::default();
        let resp = Response::ok(
            1,
            json!({"state": "running", "devices": ["0x0c76:0x1710:0x01"],
                   "blocked": [{"a": 1}], "daemon": {"connected": true}}),
        );
        merge_response(&mut st, &Command::EngineStatus, &resp);
        assert_eq!(st.engine_state, "running");
        assert!(st.daemon_connected);
        assert_eq!(st.devices, vec!["0x0c76:0x1710:0x01".to_string()]);
        assert_eq!(st.blocked_count, 1);

        merge_response(
            &mut st,
            &Command::EngineStop,
            &Response::err(2, 2, "engine stopped"),
        );
        assert!(st.status_msg.contains("engine stopped"));
        assert!(st.status_msg.contains("code 2"));

        merge_response(
            &mut st,
            &Command::EngineStart,
            &Response::ok(3, json!({"state": "starting"})),
        );
        assert_eq!(st.engine_state, "starting");
        assert!(st.status_msg.contains("OK"));
    }

    #[test]
    fn merge_response_extracts_config_labels_and_logtail_lines() {
        let mut st = UiState::default();
        let cfg = json!({"default": {
            "button_top_left": {"Keyboard": {"binding": "Ctrl+Q", "label": ""}},
            "play_pause": {"MediaKey": {"key_type": 16, "label": "Media"}},
            "knob_cw": null
        }});
        merge_response(&mut st, &Command::ConfigGet, &Response::ok(1, cfg));
        assert_eq!(st.mapping.len(), 8);
        assert_eq!(st.mapping[0], ("TL".to_string(), "Ctrl+Q".to_string()));
        assert_eq!(st.mapping[7].1, "Media");
        assert_eq!(st.mapping[4].1, "?"); // KnobCW entry was null

        let named = json!({"Keyboard": {"binding": "Cmd+Shift+4", "label": "Screenshot"}});
        assert_eq!(event_label(&named), "Screenshot");

        merge_response(
            &mut st,
            &Command::LogTail { follow: false },
            &Response::ok(
                2,
                json!({"lines": ["[info] a", "[info] b"], "follow": false}),
            ),
        );
        assert_eq!(st.log_count, 2);
        assert_eq!(st.log_lines.len(), 2);
    }

    #[test]
    fn notifications_update_display_state() {
        let mut st = UiState::default();
        apply_notification(
            &mut st,
            &Notification::new(Event::EngineStateChanged, Some(json!({"state": "stopped"}))),
        );
        assert_eq!(st.engine_state, "stopped");

        apply_notification(
            &mut st,
            &Notification::new(
                Event::LogLine,
                Some(json!({"level": "info", "line": "device grabbed"})),
            ),
        );
        assert_eq!(st.log_count, 1);
        assert_eq!(st.log_lines.back().unwrap(), "[info] device grabbed");

        apply_notification(
            &mut st,
            &Notification::new(
                Event::DeviceRejected,
                Some(json!({"device_id": "1:2:3", "reason": "not trusted"})),
            ),
        );
        assert!(st.feed.back().unwrap().contains("not trusted"));

        apply_notification(
            &mut st,
            &Notification::new(Event::TccDenied, Some(json!({"which": "accessibility"}))),
        );
        assert!(st.feed.back().unwrap().contains("accessibility"));

        // Log ring buffer cap holds while the counter keeps growing.
        for _ in 0..(LOG_CAP + 5) {
            apply_notification(
                &mut st,
                &Notification::new(Event::LogLine, Some(json!({"line": "x"}))),
            );
        }
        assert_eq!(st.log_lines.len(), LOG_CAP);
        assert_eq!(st.log_count, 1 + LOG_CAP + 5);
    }

    #[test]
    fn render_shows_link_engine_labels_and_legend() {
        let mut st = UiState::default();
        st.connected = true;
        st.agent = "hagibis_hub_mapper 0.1.1".into();
        st.engine_state = "running".into();
        st.mapping = vec![("TL".into(), "Ctrl+Q".into())];
        st.tcc = vec![("accessibility".into(), true)];
        let s = render(&st, "/tmp/agent.sock");
        assert!(s.contains("connesso"));
        assert!(s.contains("RUNNING"));
        assert!(s.contains("TL=Ctrl+Q"));
        assert!(s.contains("agent.sock"));
        assert!(s.contains("start"));
        assert!(s.contains("esci"));

        st.connected = false;
        st.reconnect_attempt = 3;
        let s = render(&st, "/tmp/agent.sock");
        assert!(s.contains("riconnessione"));
        assert!(s.contains("tentativo 3"));
    }

    /// One pass over the full display model: every notification kind lands in
    /// the feed/log, the untested merge arms (TccStatus / ConfigReload /
    /// error) mutate state, and each engine-state variant renders. This is
    /// the offline half of the reconnection panel — no agent needed.
    #[test]
    fn notifications_merge_and_render_cover_every_panel_variant() {
        let mut st = UiState::default();

        // All eight push kinds.
        apply_notification(
            &mut st,
            &Notification::new(
                Event::EngineStateChanged,
                Some(serde_json::json!({"state": "error"})),
            ),
        );
        for (ev, payload) in [
            (
                Event::DeviceAttached,
                serde_json::json!({"name": "UC-1102", "device_id": "0x0A"}),
            ),
            (
                Event::DeviceSeized,
                serde_json::json!({"device_id": "0x0A"}),
            ),
            (
                Event::DeviceRejected,
                serde_json::json!({"device_id": "0x0B", "reason": "identity-mismatch"}),
            ),
            (Event::TccDenied, serde_json::json!({"which": "cg-event"})),
            (Event::ConfigReloaded, Value::Null),
            (
                Event::TrustPinRequest,
                serde_json::json!({"device_id": "0x0C"}),
            ),
            (
                Event::LogLine,
                serde_json::json!({"level": "debug", "line": "seize ok"}),
            ),
        ] {
            apply_notification(&mut st, &Notification::new(ev, Some(payload)));
        }
        assert_eq!(st.engine_state, "error");
        assert_eq!(st.feed.len(), 6); // exactly FEED_CAP: all six event feeds kept
        assert_eq!(st.log_count, 1);
        assert!(st.feed.back().unwrap().contains("TOFU"));
        let s = render(&st, "/tmp/a.sock");
        assert!(s.contains("ERROR")); // error engine variant
        assert!(s.contains("Evento:") && s.contains("TOFU")); // feed row rendered

        // TccStatus merge: granted + missing-field fallbacks.
        let resp = Response::ok(
            3,
            serde_json::json!({"entries": [
                {"name": "accessibility", "granted": true},
                {"granted": false},
                {"name": "input"},
            ]}),
        );
        merge_response(&mut st, &Command::TccStatus, &resp);
        assert_eq!(st.tcc[0], ("accessibility".into(), true));
        assert_eq!(st.tcc[1], ("?".into(), false));
        assert_eq!(st.tcc[2], ("input".into(), false));

        // ConfigReload ack + agent error path.
        merge_response(
            &mut st,
            &Command::ConfigReload,
            &Response::ok(4, serde_json::json!({})),
        );
        assert!(st.status_msg.contains("reload"));
        merge_response(
            &mut st,
            &Command::EngineStart,
            &Response::err(5, 2, "bad args"),
        );
        assert!(st.status_msg.contains("ERRORE agent (code 2)"));

        // Remaining render variants: starting / stopped / unknown state,
        // daemon ok + device counters, and the never-connected line.
        for (es, want) in [
            ("starting", "STARTING"),
            ("stopped", "STOPPED"),
            ("whatever", "whatever"),
        ] {
            let mut probe = UiState::default();
            probe.engine_state = es.into();
            probe.daemon_connected = true;
            probe.devices = vec!["0x0A".into()];
            probe.blocked_count = 1;
            probe.status_msg = "ping".into();
            let rendered = render(&probe, "/tmp/a.sock");
            assert!(rendered.contains(want));
            assert!(rendered.contains("daemon: ok"));
            assert!(rendered.contains("device noti: 1 (bloccati: 1)"));
            assert!(rendered.contains("> ping"));
        }
        let blank = render(&UiState::default(), "/tmp/none.sock");
        assert!(blank.contains("non connesso"));
        assert!(blank.contains("/tmp/none.sock"));
    }
}
