//! JSON-RPC NDJSON control socket for GUI + CLI.
//!
//! Socket: `~/Library/Application Support/override-hub/agent.sock`, created
//! 0600, stale socket files removed at startup, single-instance enforced by
//! probing the old listener (a live one ⇒ hard bind error). Framing and
//! frame types come from [`crate::protocol`]; wire contract is
//! `docs/protocol.md`.
//!
//! Concurrency: one accept loop; per connection two threads — a reader
//! (runs `handle_request` per line) and a writer (sole socket writer,
//! fed by one channel carrying both responses and pushed notifications).
//! This keeps a stalled or vanished client from ever blocking request
//! processing, let alone the engine.

#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, MetadataExt};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(unix)]
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::thread;

use serde_json::{Value, json};

use crate::config::Config;
use crate::config::manager;
use crate::logging::LogLevel;
use crate::protocol::{
    Event, Frame, MAX_RPC_CONNECTIONS, Method, RPC_OUTBOUND_QUEUE_CAPACITY, Request, Response,
    StreamTransport, decode, encode,
};
#[cfg(unix)]
use crate::protocol::{RPC_HANDSHAKE_TIMEOUT, RPC_IDLE_TIMEOUT, RPC_WRITE_TIMEOUT};
#[cfg(unix)]
use crate::protocol::UnixLineTransport;

use super::OutCmd;
use super::SessionId;
use super::Shared;
use super::devices;
#[cfg(target_os = "macos")]
use super::engine;
#[cfg(target_os = "macos")]
use super::tcc;
use super::tofu;

/// Error codes (implementation-defined per protocol.md, ≥ 1).
const E_HANDSHAKE: i64 = 1;
const E_BAD_ARGS: i64 = 2;
const E_INTERNAL: i64 = 3;

/// In-flight request queue between the reader and the worker thread, and the
/// max time the reader waits for the worker to pick a request up before
/// answering E_INTERNAL ("request worker busy"). Only a disconnected worker
/// is fatal — a merely busy one must not fail valid pipelined requests.
const REQUEST_QUEUE_CAPACITY: usize = 8;
const REQUEST_QUEUE_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// Bind (and single-instance-guard) the agent socket. Test-only wrapper —
/// production binds via [`bind_socket_with_identity`] and serves via
/// `serve_conn_with_permit`.
#[cfg(all(test, unix))]
pub fn bind_socket(path: &Path) -> Result<UnixListener, String> {
    Ok(bind_socket_with_identity(path)?.0)
}

/// Bind after validating the parent and return the bound socket's device/inode.
#[cfg(unix)]
pub fn bind_socket_with_identity(path: &Path) -> Result<(UnixListener, (u64, u64)), String> {
    crate::config::manager::validate_secure_directory(path.parent().ok_or("socket has no parent")?)
        .map_err(|e| format!("socket directory: {e}"))?;
    let stale_identity = match std::fs::symlink_metadata(path) {
        Ok(meta) => Some((meta.dev(), meta.ino())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("stat socket: {e}")),
    };
    if let Some(identity) = stale_identity {
        // Stale-socket discipline: a live listener answers `connect`; a dead
        // one errors, so the leftover file can be removed.
        match UnixStream::connect(path) {
            Ok(_) => {
                return Err(format!(
                    "another hagibis-agent is listening on {}",
                    path.display()
                ));
            }
            Err(_) => {
                super::fs_security::remove_stale_socket_if_identity(path, identity)
                    .map_err(|e| format!("remove stale {}: {e}", path.display()))?;
            }
        }
    }
    // Bind under a restrictive umask so the socket file is never briefly
    // world-accessible between bind(2) and the chmod 0600 below. The agent
    // binds once at startup before any worker thread exists, so the
    // process-global umask is restored immediately after.
    let old_umask = unsafe { libc::umask(0o077) };
    let bound = UnixListener::bind(path);
    unsafe { libc::umask(old_umask) };
    let listener = bound.map_err(|e| format!("bind: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("chmod socket: {e}"))?;
    }
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("stat socket: {e}"))?;
    let uid = unsafe { libc::geteuid() } as u32;
    if !meta.file_type().is_socket() || meta.uid() != uid || meta.mode() & 0o777 != 0o600 {
        return Err("bound socket failed security verification".into());
    }
    Ok((listener, (meta.dev(), meta.ino())))
}

#[cfg(unix)]
pub fn spawn_listener(listener: UnixListener, shared: Arc<Shared>) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("agent-rpc".into())
        .spawn(move || {
            for incoming in listener.incoming() {
                match incoming {
                    Ok(stream) => {
                        let Some(permit) = ConnectionPermit::acquire() else {
                            // Reject before creating a per-client thread or session state.
                            drop(stream);
                            continue;
                        };
                        let s = shared.clone();
                        if let Err(e) = thread::Builder::new()
                            .name("agent-rpc-conn".into())
                            .spawn(move || serve_unix_conn(s, stream, permit))
                        {
                            shared.alog(LogLevel::Error, "agent-rpc", &format!("spawn conn: {e}"));
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        if shared.stopping() {
                            return;
                        }
                        thread::sleep(std::time::Duration::from_millis(25));
                    }
                    Err(e) => {
                        shared.alog(LogLevel::Error, "agent-rpc", &format!("accept failed: {e}"));
                        if shared.stopping() {
                            return;
                        }
                        thread::sleep(std::time::Duration::from_millis(100));
                    }
                }
            }
        })
        .expect("spawn agent-rpc")
}

/// Drive one client connection until EOF (test-only wrapper — production
/// accepts via the listener loop and calls `serve_unix_conn`).
#[cfg(all(test, unix))]
pub fn serve_conn(shared: Arc<Shared>, stream: UnixStream) {
    let Some(permit) = ConnectionPermit::acquire() else {
        return;
    };
    serve_unix_conn(shared, stream, permit);
}

/// Unix entry: peer-credential gate + timeouts, then hand two line
/// transports (reader/writer) to the generic connection driver.
#[cfg(unix)]
pub fn serve_unix_conn(shared: Arc<Shared>, stream: UnixStream, permit: ConnectionPermit) {
    // Peer-credential gate on every accepted connection: the socket is 0600,
    // but a foreign-uid peer (e.g. via a passed fd) must never reach the
    // request handlers — reject, log, close.
    if let Err(reason) = check_peer_credentials(&stream) {
        shared.alog(
            LogLevel::Warn,
            "agent-rpc",
            &format!("rejected connection from foreign peer: {reason}"),
        );
        return;
    }
    let _ = stream.set_read_timeout(Some(RPC_HANDSHAKE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(RPC_WRITE_TIMEOUT));
    let writer_stream = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => {
            return;
        }
    };
    let reader_t = match UnixLineTransport::new(stream) {
        Ok(t) => t,
        Err(_) => return,
    };
    let writer_t = match UnixLineTransport::new(writer_stream) {
        Ok(t) => t,
        Err(_) => return,
    };
    serve_conn_with_permit(shared, reader_t, writer_t, permit);
}

/// Pure peer-admission kernel: a peer is admitted only when its uid equals
/// the agent's euid. The test environment connects as the same uid (so the
/// accept path passes there); the foreign-uid reject path is asserted here
/// because an in-process test cannot drop to another uid.
#[cfg(unix)]
fn peer_uid_allowed(peer: libc::uid_t, euid: libc::uid_t) -> bool {
    peer == euid
}

/// Query the connecting process's uid and admit only our own euid.
#[cfg(unix)]
fn check_peer_credentials(stream: &UnixStream) -> Result<(), String> {
    let peer = peer_uid(stream).map_err(|e| format!("peer credential query failed: {e}"))?;
    let euid = unsafe { libc::geteuid() } as libc::uid_t;
    if !peer_uid_allowed(peer, euid) {
        return Err(format!("peer uid {peer} != agent euid {euid}"));
    }
    Ok(())
}

/// Peer uid of a connected Unix stream socket (macOS: `getpeereid(2)`).
#[cfg(target_os = "macos")]
fn peer_uid(stream: &UnixStream) -> io::Result<libc::uid_t> {
    use std::os::unix::io::AsRawFd;
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(uid)
}

/// Peer uid of a connected Unix stream socket (other Unix: `SO_PEERCRED`).
#[cfg(all(unix, not(target_os = "macos")))]
fn peer_uid(stream: &UnixStream) -> io::Result<libc::uid_t> {
    use std::os::unix::io::AsRawFd;
    let mut uid: libc::uid_t = 0;
    let mut len = std::mem::size_of::<libc::uid_t>() as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut uid as *mut libc::uid_t as *mut libc::c_void,
            &mut len,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(uid)
}

/// Generic per-connection driver: `reader` feeds request frames, `writer`
/// is the sole outbound writer (responses + pushed notifications ride the
/// same queue). Works over any [`StreamTransport`] — a Unix socket on
/// macOS/Unix, a named pipe on Windows (see `agent::win_pipe`).
pub fn serve_conn_with_permit<R, W>(
    shared: Arc<Shared>,
    mut reader: R,
    writer: W,
    _permit: ConnectionPermit,
) where
    R: StreamTransport,
    W: StreamTransport + Send + 'static,
{
    let session_id = match allocate_session_id() {
        Ok(id) => id,
        Err(reason) => {
            shared.alog(
                LogLevel::Error,
                "agent-rpc",
                "session allocation failed: CSPRNG unavailable",
            );
            let _ = reason;
            return;
        }
    };
    let (tx, rx) = sync_channel::<String>(RPC_OUTBOUND_QUEUE_CAPACITY);
    let disconnected = Arc::new(AtomicBool::new(false));
    let sub_id = shared.bus.subscribe(tx.clone(), false);

    // Sole transport writer: responses + notifications, in queue order.
    let writer_disconnected = disconnected.clone();
    let writer_shared = shared.clone();
    let writer = thread::spawn(move || {
        let mut t = writer;
        while !writer_disconnected.load(Ordering::Acquire) {
            let line = match rx.recv_timeout(std::time::Duration::from_millis(100)) {
                Ok(line) => line,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            };
            if t.send_line(&line).is_err() {
                writer_disconnected.store(true, Ordering::Release);
                writer_shared.lock_tofu().revoke_session(session_id);
                break;
            }
        }
    });

    let (request_tx, request_rx) = sync_channel::<Request>(REQUEST_QUEUE_CAPACITY);
    let worker_shared = shared.clone();
    let worker_tx = tx.clone();
    let worker_disconnected = disconnected.clone();
    let worker = thread::spawn(move || {
        let mut handshaked = false;
        while let Ok(req) = request_rx.recv() {
            if worker_disconnected.load(Ordering::Acquire) {
                break;
            }
            let is_hello = matches!(req.method, Method::Hello { .. });
            if !handshaked && !is_hello {
                if !enqueue_response(
                    &worker_tx,
                    line_err(req.id, E_HANDSHAKE, "Hello required first"),
                ) {
                    break;
                }
                continue;
            }
            let req_id = req.id;
            for frame in handle_request_with_session(
                &worker_shared,
                &mut handshaked,
                req,
                sub_id,
                session_id,
            ) {
                match encode(&frame) {
                    Ok(line) => {
                        if !enqueue_response(&worker_tx, line) {
                            return;
                        }
                    }
                    Err(e) => {
                        // Never leave the client hanging on a response we
                        // failed to serialize: answer with an error frame.
                        if !enqueue_response(
                            &worker_tx,
                            line_err(req_id, E_INTERNAL, &format!("response encode failed: {e}")),
                        ) {
                            return;
                        }
                    }
                }
            }
        }
    });
    'read: loop {
        match reader.read_line() {
            Ok(None) => {
                shared.lock_tofu().revoke_session(session_id);
                break;
            }
            Ok(Some(line)) => {
                // Decode leniently: an id-less frame still gets a reply.
                let value: Value = match decode::<Value>(&line) {
                    Ok(Some(v)) => v,
                    _ => {
                        if !enqueue_response(&tx, line_err(0, E_BAD_ARGS, "invalid JSON frame")) {
                            break;
                        }
                        continue;
                    }
                };
                let id = value.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                let req: Request = match serde_json::from_value(value.clone()) {
                    Ok(r) => r,
                    Err(_) => {
                        if value.get("event").is_some() {
                            // Notification from the client — protocol has no
                            // client→agent pushes; ignore silently.
                            continue;
                        }
                        if !enqueue_response(&tx, line_err(id, E_BAD_ARGS, "malformed request")) {
                            break;
                        }
                        continue;
                    }
                };
                // Hand the request to the worker: a stable stand-in for
                // send_timeout (try_send in a bounded wait — send_timeout is
                // unstable on stable Rust). The real queue buffer plus the
                // short wait absorbs valid pipelined requests; only a
                // disconnected worker is fatal, and a request that still
                // cannot be queued gets an explicit error so the client
                // never hangs waiting for a response.
                let mut outgoing = req;
                let queue_deadline = std::time::Instant::now() + REQUEST_QUEUE_WAIT;
                loop {
                    match request_tx.try_send(outgoing) {
                        Ok(()) => break,
                        Err(TrySendError::Full(returned)) => {
                            outgoing = returned;
                            if std::time::Instant::now() >= queue_deadline {
                                if !enqueue_response(
                                    &tx,
                                    line_err(id, E_INTERNAL, "request worker busy"),
                                ) {
                                    disconnected.store(true, Ordering::Release);
                                    break 'read;
                                }
                                break;
                            }
                            thread::sleep(std::time::Duration::from_millis(5));
                        }
                        Err(TrySendError::Disconnected(_)) => {
                            disconnected.store(true, Ordering::Release);
                            break 'read;
                        }
                    }
                }
            }
            Err(_) => {
                shared.lock_tofu().revoke_session(session_id);
                break;
            }
        }
    }

    disconnected.store(true, Ordering::Release);
    shared.bus.unsubscribe(sub_id);
    shared.lock_tofu().revoke_session(session_id);
    let _ = shared.cmds.send(OutCmd::CancelSession(session_id));
    drop(request_tx);
    let _ = worker.join();
    drop(tx); // close the queue → writer thread drains + exits
    let _ = writer.join();
    release_session_id(session_id);
}

fn enqueue_response(tx: &SyncSender<String>, line: String) -> bool {
    !matches!(
        tx.try_send(line),
        Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_))
    )
}

static CONNECTIONS: AtomicUsize = AtomicUsize::new(0);

pub(crate) struct ConnectionPermit;

impl ConnectionPermit {
    pub(crate) fn acquire() -> Option<Self> {
        CONNECTIONS
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < MAX_RPC_CONNECTIONS).then_some(count + 1)
            })
            .ok()
            .map(|_| Self)
    }
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        let previous = CONNECTIONS.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(previous > 0, "RPC connection counter underflow");
    }
}

const SESSION_RETRIES: usize = 8;
static SESSIONS: OnceLock<Mutex<std::collections::HashSet<SessionId>>> = OnceLock::new();

fn allocate_session_id() -> Result<SessionId, &'static str> {
    let sessions = SESSIONS.get_or_init(|| Mutex::new(std::collections::HashSet::new()));
    for _ in 0..SESSION_RETRIES {
        let token = tofu::TofuState::mint_random_token().map_err(|_| "CSPRNG unavailable")?;
        let id = SessionId(
            u128::from_str_radix(&token[2..], 16)
                .map_err(|_| "invalid random session identifier")?,
        );
        if id.0 == 0 {
            continue;
        }
        let mut active = sessions.lock().unwrap_or_else(|e| e.into_inner());
        if active.insert(id) {
            return Ok(id);
        }
    }
    Err("session identifier collision retry limit exceeded")
}

fn release_session_id(id: SessionId) {
    if let Some(sessions) = SESSIONS.get() {
        sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
    }
}

fn line_err(id: u64, code: i64, msg: &str) -> String {
    encode(&Frame::Response(Response::err(id, code, msg))).unwrap_or_default()
}

fn mint_available_token(shared: &Shared) -> Result<String, String> {
    for _ in 0..SESSION_RETRIES {
        let token =
            tofu::TofuState::mint_random_token().map_err(|_| "CSPRNG unavailable".to_string())?;
        if shared.lock_tofu().lease_token_available(&token) {
            return Ok(token);
        }
    }
    Err("CSPRNG collision retry limit exceeded".into())
}

/// Core dispatch: one [`Request`] in, zero-or-more outbound [`Frame`]s out
/// (a [`Frame::Notification`] emission rides the same channel). Pure enough
/// to unit-test without a socket for most methods. Test-only wrapper —
/// production dispatches via `handle_request_with_session`.
#[cfg(test)]
pub fn handle_request(
    shared: &Arc<Shared>,
    handshaked: &mut bool,
    req: Request,
    sub_id: u64,
) -> Vec<Frame> {
    handle_request_with_session(shared, handshaked, req, sub_id, SessionId(0))
}

fn handle_request_with_session(
    shared: &Arc<Shared>,
    handshaked: &mut bool,
    req: Request,
    sub_id: u64,
    session_id: SessionId,
) -> Vec<Frame> {
    let id = req.id;
    match req.method {
        Method::Hello { version } => {
            if version != crate::agent::PROTOCOL_VERSION {
                return vec![line_response(Response::err(
                    id,
                    E_HANDSHAKE,
                    "unsupported protocol version",
                ))];
            }
            *handshaked = true;
            shared.alog(
                LogLevel::Info,
                "agent-rpc",
                &format!("client hello (protocol {version:?})"),
            );
            vec![line_result(
                id,
                json!({
                    "version": crate::agent::PROTOCOL_VERSION,
                    "agent": format!("hagibis_hub_mapper {}", env!("APP_VERSION")),
                }),
            )]
        }
        Method::EngineStart => {
            shared.engine_on.store(true, Ordering::Relaxed);
            let (reply_tx, reply_rx) = std::sync::mpsc::channel();
            if shared.cmds.send(OutCmd::Reseize(reply_tx)).is_err() {
                return vec![line_response(Response::err(
                    id,
                    E_INTERNAL,
                    "engine pipeline unavailable",
                ))];
            }
            let result = reply_rx.recv_timeout(std::time::Duration::from_secs(2));
            shared.alog(LogLevel::Info, "agent-rpc", "EngineStart");
            match result {
                Ok(Ok(())) => state_frames(shared, id),
                Ok(Err(e)) => vec![line_response(Response::err(id, E_INTERNAL, e))],
                Err(_) => vec![line_response(Response::err(
                    id,
                    E_INTERNAL,
                    "daemon did not confirm engine start",
                ))],
            }
        }
        Method::EngineStop => {
            shared.engine_on.store(false, Ordering::Relaxed);
            let (reply_tx, reply_rx) = std::sync::mpsc::channel();
            if shared.cmds.send(OutCmd::Release(reply_tx)).is_err() {
                return vec![line_response(Response::err(
                    id,
                    E_INTERNAL,
                    "engine pipeline unavailable",
                ))];
            }
            let result = reply_rx.recv_timeout(std::time::Duration::from_secs(2));
            shared.alog(LogLevel::Info, "agent-rpc", "EngineStop");
            match result {
                Ok(Ok(())) => state_frames(shared, id),
                Ok(Err(e)) => vec![line_response(Response::err(id, E_INTERNAL, e))],
                Err(_) => vec![line_response(Response::err(
                    id,
                    E_INTERNAL,
                    "daemon did not confirm engine stop",
                ))],
            }
        }
        Method::EngineStatus => {
            let d = shared.lock_daemon();
            let daemon_json = serde_json::to_value(&*d).unwrap_or(Value::Null);
            drop(d);
            let devices: Vec<String> = shared
                .lock_tofu()
                .observed()
                .map(|o| o.key.id_string())
                .collect();
            let blocked =
                serde_json::to_value(shared.lock_tofu().drop_snapshot()).unwrap_or(Value::Null);
            vec![line_result(
                id,
                json!({
                    "state": shared.state(),
                    "devices": devices,
                    "blocked": blocked,
                    "daemon": daemon_json,
                }),
            )]
        }
        Method::ConfigGet => {
            let cfg = shared.lock_config();
            match serde_json::to_value(cfg.clone()) {
                Ok(v) => vec![line_result(id, v)],
                Err(e) => vec![line_response(Response::err(
                    id,
                    E_INTERNAL,
                    format!("encode: {e}"),
                ))],
            }
        }
        Method::ConfigSave { json: cfg_json } => match save_config_value(shared, cfg_json) {
            Ok(path_str) => vec![
                line_result(id, json!({"path": path_str})),
                notif(Event::ConfigReloaded, json!({})),
            ],
            Err(msg) => vec![line_response(Response::err(id, E_BAD_ARGS, msg))],
        },
        Method::ConfigReload => {
            let _writer = shared
                .config_writer
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let path = shared.config_path.clone();
            let loaded = manager::load_or_default(&path);
            match validate(&loaded) {
                Err(msg) => vec![line_response(Response::err(id, E_BAD_ARGS, msg))],
                Ok(()) => {
                    *shared.lock_config() = loaded;
                    shared.lock_tofu().reset_announcements();
                    shared.lock_daemon().last_seize_error = None;
                    let (tx, _rx) = std::sync::mpsc::channel();
                    let _ = shared.cmds.send(OutCmd::Reseize(tx));
                    shared.alog(LogLevel::Info, "agent-rpc", "ConfigReload ok");
                    vec![
                        line_result(id, json!({})),
                        notif(Event::ConfigReloaded, json!({})),
                    ]
                }
            }
        }
        Method::LogTail { follow } => {
            shared.bus.set_log_follow(sub_id, follow);
            let lines: Vec<String> = shared
                .ring
                .snapshot()
                .into_iter()
                .map(|l| format!("[{}] {}", l.level, l.line))
                .collect();
            vec![line_result(id, json!({"lines": lines, "follow": follow}))]
        }
        Method::TccStatus => {
            let d = shared.lock_daemon();
            let extra = json!({
                "daemon_connected": d.connected,
                "seize_active": d.status.seize_active(),
                "console_agent": d.status.agent_connected,
            });
            drop(d);
            #[cfg(target_os = "macos")]
            {
                vec![line_result(
                    id,
                    json!({ "entries": tcc::status_entries(), "seize": extra }),
                )]
            }
            #[cfg(not(target_os = "macos"))]
            {
                // TCC is a macOS concept; on Windows no consent prompt is
                // needed, so report an empty entry list with the link state.
                vec![line_result(
                    id,
                    json!({ "entries": [], "seize": extra }),
                )]
            }
        }
        Method::TccTriggerPrompt { which } => {
            #[cfg(target_os = "macos")]
            {
                match tcc::trigger_prompt(&which) {
                    Ok(()) => {
                        shared.alog(
                            LogLevel::Info,
                            "agent-rpc",
                            &format!("TccTriggerPrompt({which}) — consent dialog handed to TCC"),
                        );
                        vec![line_result(id, json!({}))]
                    }
                    Err(e) => vec![line_response(Response::err(id, E_BAD_ARGS, e))],
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = which;
                vec![line_response(Response::err(
                    id,
                    E_BAD_ARGS,
                    "TCC consent prompts are macOS-only; Windows needs none",
                ))]
            }
        }
        Method::DeviceDiscover { selector, index } => {
            let request = crate::protocol::DeviceDiscoverRequest { selector, index };
            if let Err(e) = request.validate() {
                return vec![line_response(Response::err(id, E_BAD_ARGS, e))];
            }
            let cfg = shared.lock_config();
            let Some(entry) = cfg.device.seize.get(index as usize) else {
                return vec![line_response(Response::err(
                    id,
                    E_BAD_ARGS,
                    "selector index out of range",
                ))];
            };
            let selector_matches = entry.vendor_id_u16() == Some(request.selector.vid)
                && entry.product_id_u16() == Some(request.selector.pid)
                && entry.usage_page == Some(request.selector.usage_page)
                && entry.usage == Some(request.selector.usage);
            let pending = entry.identity.as_ref().is_some_and(|identity| {
                matches!(identity.trust, crate::config::types::Trust::Pending)
            });
            drop(cfg);
            if !selector_matches || !pending {
                return vec![line_response(Response::err(
                    id,
                    E_BAD_ARGS,
                    "discovery requires an exact pending selector",
                ))];
            }
            if shared.engine_on.load(Ordering::Relaxed)
                || shared.lock_daemon().status.seize_active()
            {
                return vec![line_response(Response::err(
                    id,
                    E_BAD_ARGS,
                    "stop engine first",
                ))];
            }
            let (reply_tx, reply_rx) = std::sync::mpsc::channel();
            if shared
                .cmds
                .send(OutCmd::Discover(
                    request.selector,
                    session_id,
                    index as usize,
                    reply_tx,
                ))
                .is_err()
            {
                return vec![line_response(Response::err(
                    id,
                    E_INTERNAL,
                    "engine pipeline unavailable",
                ))];
            }
            match reply_rx.recv_timeout(std::time::Duration::from_secs(3)) {
                Ok(Ok(result)) => {
                    let expires_in_ms = result
                        .deadline
                        .saturating_duration_since(std::time::Instant::now())
                        .as_millis() as u64;
                    let token = match mint_available_token(shared) {
                        Ok(token) => token,
                        Err(e) => return vec![line_response(Response::err(id, E_INTERNAL, e))],
                    };
                    if let Err(e) = shared.lock_tofu().add_discovery_lease(
                        result.discovery_id,
                        &token,
                        result.deadline,
                        shared.daemon_generation.load(Ordering::Acquire),
                        session_id,
                        index as usize,
                        request.selector,
                        result.observations.clone(),
                    ) {
                        return vec![line_response(Response::err(
                            id,
                            E_INTERNAL,
                            format!("discovery lease unavailable: {e:?}"),
                        ))];
                    }
                    let validated = crate::protocol::DeviceDiscoverResult {
                        status: crate::protocol::DeviceDiscoverStatus::Complete,
                        discovery_id: Some(result.discovery_id),
                        lease_token: Some(token.clone()),
                        expires_in_ms: Some(expires_in_ms),
                        identities: result.identities,
                        error: None,
                    };
                    if let Err(e) = validated.validate() {
                        vec![line_response(Response::err(id, E_INTERNAL, e))]
                    } else {
                        vec![line_result(
                            id,
                            json!({
                                "status": "complete",
                                "discovery_id": validated.discovery_id,
                                "lease_token": validated.lease_token,
                                "expires_in_ms": validated.expires_in_ms,
                                "identities": validated.identities,
                            }),
                        )]
                    }
                }
                Ok(Err(e)) => vec![line_response(Response::err(id, E_INTERNAL, e))],
                Err(_) => vec![line_response(Response::err(
                    id,
                    E_INTERNAL,
                    "daemon discovery timed out",
                ))],
            }
        }
        Method::TrustList => {
            vec![line_result(
                id,
                json!({"devices": devices::device_entries(shared)}),
            )]
        }
        Method::TrustPin {
            device_id,
            lease_token,
        } => set_trust_rpc(
            shared,
            id,
            &device_id,
            lease_token,
            session_id,
            crate::config::types::Trust::Pinned,
        ),
        Method::TrustBlock {
            device_id,
            lease_token,
        } => set_trust_rpc(
            shared,
            id,
            &device_id,
            lease_token,
            session_id,
            crate::config::types::Trust::Blocked,
        ),
    }
}

fn set_trust_rpc(
    shared: &Arc<Shared>,
    id: u64,
    device_id: &str,
    lease_token: String,
    session_id: SessionId,
    trust: crate::config::types::Trust,
) -> Vec<Frame> {
    let Some(key) = tofu::InterfaceKey::parse(device_id) else {
        return vec![line_response(Response::err(
            id,
            E_BAD_ARGS,
            format!(
                "device_id must be \"vid:pid:usage_page:usage:location\" \
                 (e.g. 0x0c76:0x1710:0x000c:0x0001:0x01a2b3c4), got {device_id:?}"
            ),
        ))];
    };
    let _writer = shared
        .config_writer
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let cfg = shared.lock_config().clone();
    let Some(entry) = tofu::find_entry(
        &cfg,
        &tofu::DeviceKey {
            vid: key.vid,
            pid: key.pid,
            location: key.location,
        },
        (key.usage_page, key.usage),
    ) else {
        return vec![line_response(Response::err(
            id,
            E_BAD_ARGS,
            "no matching config entry",
        ))];
    };
    let selector = crate::protocol::DiscoverySelector {
        vid: key.vid as u16,
        pid: key.pid as u16,
        usage_page: key.usage_page,
        usage: key.usage,
    };
    let observed = match shared.lock_tofu().begin_reservation(
        &lease_token,
        &key,
        shared.daemon_generation.load(Ordering::Acquire),
        session_id,
        entry,
        &selector,
    ) {
        Ok(observed) => observed,
        Err(_) => {
            return vec![line_response(Response::err(
                id,
                E_BAD_ARGS,
                "discovery lease is missing, expired, or from another daemon generation",
            ))];
        }
    };
    let result = (|| {
        let mut cfg = shared.lock_config().clone();
        let Some(stored) = cfg.device.seize.get(entry) else {
            return Err("discovery selector became stale".to_string());
        };
        if stored.vendor_id_u16() != Some(selector.vid)
            || stored.product_id_u16() != Some(selector.pid)
            || stored.usage_page != Some(selector.usage_page)
            || stored.usage != Some(selector.usage)
            || (trust == crate::config::types::Trust::Pinned
                && !stored
                    .identity
                    .as_ref()
                    .is_some_and(|i| i.trust == crate::config::types::Trust::Pending))
        {
            return Err("discovery selector or trust became stale".to_string());
        }
        if observed.key.location == 0 {
            return Err("location 0 cannot be trusted".to_string());
        }
        let mut ident = stored.identity.clone().unwrap_or_default();
        ident.trust = trust;
        ident.location_id = Some(tofu::location_hex(observed.key.location));
        ident.product = Some(observed.product.clone());
        ident.serial = observed.serial.clone();
        // Windows pins carry the SetupAPI container id + RawInput interface
        // path; on macOS these stay `None`.
        ident.container_id = observed.container_id.clone();
        ident.interface_id = observed.interface_id.clone();
        cfg.device.seize[entry].identity = Some(ident);
        validate(&cfg)?;
        shared
            .lock_tofu()
            .start_persistence(&lease_token, session_id)
            .map_err(|_| "discovery lease was revoked before persistence".to_string())?;
        if let Err(e) = manager::save(&cfg, &shared.config_path) {
            shared.lock_tofu().rollback_persistence(
                &lease_token,
                session_id,
                shared.daemon_generation.load(Ordering::Acquire),
            );
            return Err(format!("save: {e}"));
        }
        *shared.lock_config() = cfg;
        Ok(())
    })();
    if let Err(e) = result {
        // A failed pre-admission validation still owns a Reserved lease;
        // failed persistence has already performed its phase-specific cleanup.
        shared.lock_tofu().rollback_failed_reservation(
            &lease_token,
            session_id,
            shared.daemon_generation.load(Ordering::Acquire),
        );
        return vec![line_response(Response::err(id, E_INTERNAL, e))];
    }
    // Persistence admission makes this completion infallible: cancellation
    // and expiry are intentionally ignored after the disk write linearizes.
    debug_assert!(
        shared
            .lock_tofu()
            .commit_reservation(&lease_token, session_id)
            .is_ok()
    );
    shared.lock_tofu().reset_announcements();
    let (tx, _rx) = std::sync::mpsc::channel();
    let apply_pending = shared.cmds.send(OutCmd::Reseize(tx)).is_err();
    if apply_pending {
        shared.alog(
            LogLevel::Error,
            "agent-rpc",
            "durable trust commit queued reconciliation failed",
        );
    }
    shared.alog(
        LogLevel::Info,
        "agent-rpc",
        &format!(
            "trust {device_id} → {}",
            format!("{trust:?}").to_lowercase()
        ),
    );
    vec![
        line_result(
            id,
            json!({"committed": true, "apply_pending": apply_pending}),
        ),
        notif(Event::ConfigReloaded, json!({})),
    ]
}

fn line_result(id: u64, result: Value) -> Frame {
    Frame::Response(Response::ok(id, result))
}

fn line_response(r: Response) -> Frame {
    Frame::Response(r)
}

fn notif(event: Event, payload: Value) -> Frame {
    Frame::Notification(crate::protocol::Notification::new(event, Some(payload)))
}

/// EngineStart/EngineStop reply with the fresh state + one shared
/// `EngineStateChanged` push (protocol.md).
fn state_frames(shared: &Shared, id: u64) -> Vec<Frame> {
    let state = shared.state();
    vec![
        line_result(id, json!({"state": state})),
        notif(Event::EngineStateChanged, json!({"state": state})),
    ]
}

// ── config validation (same rules as the in-process FFI path) ────────────────

fn validate(config: &Config) -> Result<(), String> {
    let mut mappings: Vec<&Option<crate::config::TargetEvent>> = vec![
        &config.default.button_top_left,
        &config.default.button_top_left_hold,
        &config.default.button_bottom_right,
        &config.default.button_bottom_right_hold,
        &config.default.play_pause,
        &config.default.knob_cw,
        &config.default.knob_ccw,
        &config.default.knob_click,
    ];
    for p in &config.profiles {
        mappings.extend([
            &p.mappings.button_top_left,
            &p.mappings.button_top_left_hold,
            &p.mappings.button_bottom_right,
            &p.mappings.button_bottom_right_hold,
            &p.mappings.play_pause,
            &p.mappings.knob_cw,
            &p.mappings.knob_ccw,
            &p.mappings.knob_click,
        ]);
    }
    for m in mappings {
        if let Some(crate::config::TargetEvent::Keyboard { binding, .. }) = m {
            if !binding.is_empty() && crate::config::combo::parse_combo(binding).is_none() {
                return Err(format!("invalid keyboard binding {binding:?}"));
            }
        }
        if let Some(e) = m
            && e.is_destructive()
            && !config.allow_destructive
        {
            return Err(format!(
                "destructive event '{}' bound but allow_destructive is false",
                e.label()
            ));
        }
    }
    Ok(())
}

/// Parse + validate + persist + swap + (re)seize. Returns the saved path.
fn save_config_value(shared: &Arc<Shared>, cfg_json: Value) -> Result<String, String> {
    let _writer = shared
        .config_writer
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let config: Config =
        serde_json::from_value(cfg_json).map_err(|e| format!("config parse: {e}"))?;
    let config = crate::config::types::migrate(config)?;
    validate(&config)?;
    let path = shared.config_path.clone();
    manager::save(&config, &path).map_err(|e| format!("save: {e}"))?;
    *shared.lock_config() = config;
    shared.lock_tofu().reset_announcements();
    shared.lock_daemon().last_seize_error = None;
    let (tx, _rx) = std::sync::mpsc::channel();
    let _ = shared.cmds.send(OutCmd::Reseize(tx));
    shared.alog(
        LogLevel::Info,
        "agent-rpc",
        &format!("ConfigSave ok → {} (seize set refreshed)", path.display()),
    );
    path.to_str()
        .map(|s| s.to_string())
        .ok_or_else(|| "non-utf8 path".into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::protocol::{Notification, read_message, write_message};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream as US;

    fn test_shared(tag: &str) -> (Arc<Shared>, crate::config::Config) {
        let dir = std::env::temp_dir().join(format!("override-hub-agent-rpc-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("config.toml");
        let cfg = crate::config::manager::load_or_default(&config_path);
        let (raw, _rx) = Shared::new(config_path, dir.join("agent.sock"), cfg.clone());
        (Arc::new(raw), cfg)
    }

    fn req(id: u64, method: Method) -> Request {
        Request::new(id, method)
    }

    fn first_response(frames: Vec<Frame>) -> Response {
        frames
            .into_iter()
            .find_map(|f| match f {
                Frame::Response(r) => Some(r),
                _ => None,
            })
            .expect("response expected")
    }

    #[test]
    fn hello_then_engine_status_roundtrip() {
        let (shared, _cfg) = test_shared("hello");
        let mut h = false;
        let reply = first_response(handle_request(
            &shared,
            &mut h,
            req(
                0,
                Method::Hello {
                    version: "1.0".into(),
                },
            ),
            1,
        ));
        assert!(reply.error.is_none());
        assert_eq!(reply.result.as_ref().unwrap()["version"], json!("1.0"));
        assert!(h);

        // Pre-handshake requirement check uses a fresh flag:
        let mut h2 = false;
        let e = first_response(handle_request(
            &shared,
            &mut h2,
            req(1, Method::EngineStatus),
            1,
        ));
        // Pre-handshake enforcement lives in serve_conn; handle_request
        // answers the method standalone:
        assert!(e.error.is_none());
        assert_eq!(e.result.unwrap()["state"], json!("starting")); // engine on, daemon not connected
    }

    #[test]
    fn engine_start_stop_tracks_state() {
        let (shared, _) = test_shared("engine");
        shared.engine_on.store(true, Ordering::Relaxed);
        shared.lock_daemon().connected = true;
        shared.lock_daemon().status.seize_state = 1;
        let r = first_response(state_frames(&shared, 1));
        assert_eq!(r.result.unwrap()["state"], json!(shared.state()));
        shared.engine_on.store(false, Ordering::Relaxed);
        let frames = state_frames(&shared, 2);
        let resp = first_response(frames.clone());
        assert_eq!(resp.result.unwrap()["state"], "stopped");
        // And exactly one EngineStateChanged notification rides along…
        assert!(frames.iter().any(|f| matches!(
            f,
            Frame::Notification(Notification {
                event: Event::EngineStateChanged,
                ..
            })
        )));
        assert!(!shared.engine_on.load(Ordering::Relaxed));
    }

    #[test]
    fn save_rejects_bad_binding_and_restores_good() {
        let (shared, mut cfg) = test_shared("save");
        // Invalid combo:
        let mut bad = cfg.clone();
        bad.default.button_top_left = Some(crate::config::TargetEvent::Keyboard {
            binding: "Ctrl+Bogus".into(),
            label: "".into(),
        });
        let e = first_response(handle_request(
            &shared,
            &mut true,
            req(
                9,
                Method::ConfigSave {
                    json: serde_json::to_value(&bad).unwrap(),
                },
            ),
            1,
        ));
        assert!(e.error.unwrap().msg.contains("Bogus"));
        // Destructive without the flag:
        cfg.default.play_pause = Some(crate::config::TargetEvent::SystemEvent {
            subtype: 11,
            data: 0,
            label: "".into(),
        });
        let e = first_response(handle_request(
            &shared,
            &mut true,
            req(
                10,
                Method::ConfigSave {
                    json: serde_json::to_value(&cfg).unwrap(),
                },
            ),
            1,
        ));
        assert!(e.error.unwrap().msg.contains("destructive"));
        // A clean save succeeds and is readable back:
        let ok_cfg = crate::config::Config::default();
        let r = first_response(handle_request(
            &shared,
            &mut true,
            req(
                11,
                Method::ConfigSave {
                    json: serde_json::to_value(&ok_cfg).unwrap(),
                },
            ),
            1,
        ));
        assert!(r.error.is_none());
        assert!(r.result.unwrap()["path"].is_string());
        let got = first_response(handle_request(
            &shared,
            &mut true,
            req(12, Method::ConfigGet),
            1,
        ));
        assert_eq!(got.result.unwrap()["allow_destructive"], json!(false));
    }

    #[test]
    fn trust_pin_and_block_write_config() {
        let (shared, base) = test_shared("trust");
        let mut complete = base.clone();
        let identity = complete.device.seize[0].identity.as_mut().unwrap();
        identity.product = Some("UC-1102AG".into());
        identity.serial = Some("fixture-serial".into());
        *shared.lock_config() = complete;
        shared.lock_tofu().observe(tofu::ObservedIdentity {
            key: tofu::InterfaceKey {
                vid: 0x05ac,
                pid: 0x029c,
                usage_page: 1,
                usage: 6,
                location: 0x00aa00bb,
                ..Default::default()
            },
            product: "UC-1102AG".into(),
            serial: Some("fixture-serial".into()),
            ..Default::default()
        });
        shared.lock_tofu().add_discovery_lease(
            1,
            "0x1",
            std::time::Instant::now() + std::time::Duration::from_secs(30),
            0,
            SessionId(0),
            0,
            crate::protocol::DiscoverySelector {
                vid: 0x05ac,
                pid: 0x029c,
                usage_page: 1,
                usage: 6,
            },
            vec![tofu::ObservedIdentity {
                key: tofu::InterfaceKey {
                    vid: 0x05ac,
                    pid: 0x029c,
                    usage_page: 1,
                    usage: 6,
                    location: 0x00aa00bb,
                ..Default::default()
                },
                product: "UC-1102AG".into(),
                serial: Some("fixture-serial".into()),
                ..Default::default()
            }],
        );
        // Address the first seize interface by its complete observed identity.
        let id_str = format!(
            "{}:{}:0x{:04x}:0x{:04x}:0x00aa00bb",
            base.device.seize[0].vendor_id.to_lowercase(),
            base.device.seize[0].product_id.to_lowercase(),
            base.device.seize[0].usage_page.unwrap(),
            base.device.seize[0].usage.unwrap(),
        );
        let r = first_response(handle_request(
            &shared,
            &mut true,
            req(
                1,
                Method::TrustPin {
                    device_id: id_str.clone(),
                    lease_token: "0x1".into(),
                },
            ),
            1,
        ));
        assert!(r.error.is_none(), "{:?}", r.error);
        let list = first_response(handle_request(
            &shared,
            &mut true,
            req(2, Method::TrustList),
            1,
        ));
        let devices = list.result.unwrap()["devices"].as_array().unwrap().clone();
        let mine = devices
            .iter()
            .find(|d| d["entry"] == json!(0))
            .expect("pinned device listed");
        assert_eq!(mine["pinned"], json!(true));
        shared.lock_tofu().add_discovery_lease(
            2,
            "0x2",
            std::time::Instant::now() + std::time::Duration::from_secs(30),
            0,
            SessionId(0),
            0,
            crate::protocol::DiscoverySelector {
                vid: 0x05ac,
                pid: 0x029c,
                usage_page: 1,
                usage: 6,
            },
            vec![tofu::ObservedIdentity {
                key: tofu::InterfaceKey {
                    vid: 0x05ac,
                    pid: 0x029c,
                    usage_page: 1,
                    usage: 6,
                    location: 0x00aa00bb,
                ..Default::default()
                },
                product: "UC-1102AG".into(),
                serial: Some("fixture-serial".into()),
                ..Default::default()
            }],
        );
        // Block flips it:
        first_response(handle_request(
            &shared,
            &mut true,
            req(
                3,
                Method::TrustBlock {
                    device_id: id_str,
                    lease_token: "0x2".into(),
                },
            ),
            1,
        ));
        let list = first_response(handle_request(
            &shared,
            &mut true,
            req(4, Method::TrustList),
            1,
        ));
        let devices = list.result.unwrap()["devices"].as_array().unwrap().clone();
        let mine = devices.iter().find(|d| d["blocked"] == json!(true));
        assert!(mine.is_some());
        let pinned = shared.lock_config().device.seize[0]
            .identity
            .clone()
            .unwrap();
        assert_eq!(pinned.product.as_deref(), Some("UC-1102AG"));
        assert_eq!(pinned.serial.as_deref(), Some("fixture-serial"));
        // Persistence: re-load sees the block.
        let on_disk = manager::load_or_default(&shared.config_path);
        assert!(
            on_disk.device.seize.iter().any(|m| m
                .identity
                .as_ref()
                .is_some_and(|i| i.trust == crate::config::types::Trust::Blocked)),
            "blocked trust must survive a reload"
        );
    }

    #[test]
    fn logtail_returns_ring_and_follow_switches_bus() {
        let (shared, _) = test_shared("logtail");
        shared.alog(LogLevel::Info, "test", "hello ring");
        let r = first_response(handle_request(
            &shared,
            &mut true,
            req(1, Method::LogTail { follow: false }),
            1,
        ));
        let lines = r.result.unwrap()["lines"].as_array().unwrap().clone();
        assert!(
            lines
                .iter()
                .any(|l| l.as_str().unwrap().contains("hello ring"))
        );
    }

    #[test]
    fn unknown_device_id_shape_is_an_error() {
        let (shared, _) = test_shared("badid");
        let r = first_response(handle_request(
            &shared,
            &mut true,
            req(
                1,
                Method::TrustPin {
                    device_id: "not-a-key".into(),
                    lease_token: "0x0".into(),
                },
            ),
            1,
        ));
        let e = r.error.unwrap();
        assert_eq!(e.code, E_BAD_ARGS);
        // The message documents the canonical 5-component interface key
        // (docs/protocol.md), not the obsolete 3-component form.
        assert!(
            e.msg.contains("vid:pid:usage_page:usage:location"),
            "{}",
            e.msg
        );
        assert!(
            e.msg.contains("0x0c76:0x1710:0x000c:0x0001:0x01a2b3c4"),
            "{}",
            e.msg
        );
    }

    #[test]
    fn trust_rejects_noncanonical_interface_key_shapes() {
        let (shared, _) = test_shared("bad-interface-key");
        for device_id in [
            "0x05ac:0x029c:0x00aa00bb",                // obsolete three-component key
            "0X05ac:0x029c:0x0001:0x0006:0x00aa00bb",  // wrong prefix
            "0x10000:0x029c:0x0001:0x0006:0x00aa00bb", // VID over width
            "0x05ac:0x029c:0x10000:0x0006:0x00aa00bb", // usage over width
            "0x05ac:0x029c:0x0001:0x0006:0x100000000", // location over width
        ] {
            let r = first_response(handle_request(
                &shared,
                &mut true,
                req(
                    1,
                    Method::TrustPin {
                        device_id: device_id.into(),
                        lease_token: "0x0".into(),
                    },
                ),
                1,
            ));
            assert_eq!(r.error.unwrap().code, E_BAD_ARGS, "{device_id}");
        }
    }

    // ── socket-pair integration (protocol handlers over a real stream) ──────

    #[test]
    fn unix_pair_serves_handshake_and_status() {
        let (shared, _) = test_shared("pair");
        let (client, server) = US::pair().unwrap();
        let s2 = shared.clone();
        let t = thread::spawn(move || serve_conn(s2, server));

        let mut c = UnixLineTransport::new(client).unwrap();
        write_message(
            &mut c,
            &req(
                0,
                Method::Hello {
                    version: "1.0".into(),
                },
            ),
        )
        .unwrap();
        let f: Frame = read_message(&mut c).unwrap().unwrap();
        let Frame::Response(r) = f else {
            panic!("resp expected")
        };
        assert!(r.error.is_none());

        write_message(&mut c, &req(1, Method::EngineStatus)).unwrap();
        let f: Frame = read_message(&mut c).unwrap().unwrap();
        let Frame::Response(r) = f else {
            panic!("resp expected")
        };
        assert_eq!(r.result.unwrap()["state"], json!(shared.state()));

        // A push event reaches an *unsubscribed-from-log* client too:
        shared.emit(Event::TccDenied, json!({"which": "accessibility"}));
        let f: Frame = read_message(&mut c).unwrap().unwrap();
        match f {
            Frame::Notification(n) => assert_eq!(n.event, Event::TccDenied),
            other => panic!("notification expected, got {other:?}"),
        }

        drop(c); // EOF: serve_conn unwinds the writer thread.
        t.join().unwrap();
        assert_eq!(shared.bus.subscriber_count(), 0);
    }

    #[test]
    fn bind_socket_rejects_live_listener_and_clears_stale() {
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join("override-hub-agent-rpc-bind");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sock = dir.join("agent.sock");

        // stale file → bind ok
        let stale = UnixListener::bind(&sock).unwrap();
        drop(stale);
        let l = bind_socket(&sock).expect("stale cleared");
        // live listener → second bind fails fast
        assert!(bind_socket(&sock).is_err());
        drop(l);
        // after the listener is gone, the leftover file is cleared again
        assert!(bind_socket(&sock).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Framing-layer discipline of serve_conn: undecodable garbage,
    /// malformed requests, and pre-handshake traffic each get their specific
    /// error line, while client-originated `event` frames are ignored
    /// silently (the protocol defines no client→agent pushes).
    #[test]
    fn serve_conn_enforces_framing_and_handshake() {
        let (shared, _) = test_shared("framing");
        let (client, server) = US::pair().unwrap();
        let s2 = shared.clone();
        let t = thread::spawn(move || serve_conn(s2, server));
        let mut c = UnixLineTransport::new(client).unwrap();

        // 1. Not even JSON → id-0 error.
        c.send_line("}}} not json").unwrap();
        let f: Frame = read_message(&mut c).unwrap().unwrap();
        let Frame::Response(r) = f else {
            panic!("resp1 expected")
        };
        assert_eq!(r.id, 0);
        assert_eq!(r.error.as_ref().unwrap().code, E_BAD_ARGS);
        assert!(r.error.unwrap().msg.contains("invalid JSON"));

        // 2. Valid JSON but the "method" tag can't deserialize → malformed.
        c.send_line(r#"{"id":6,"method":42}"#).unwrap();
        let f: Frame = read_message(&mut c).unwrap().unwrap();
        let Frame::Response(r) = f else {
            panic!("resp2 expected")
        };
        assert_eq!(r.id, 6);
        assert!(r.error.unwrap().msg.contains("malformed"));

        // 3. Well-formed request before Hello → handshake error.
        write_message(&mut c, &req(7, Method::EngineStatus)).unwrap();
        let f: Frame = read_message(&mut c).unwrap().unwrap();
        let Frame::Response(r) = f else {
            panic!("resp3 expected")
        };
        assert_eq!(r.error.unwrap().code, E_HANDSHAKE);

        // 4. A client-side `event` frame is dropped without a reply; the
        //    next real response (hello ack, id 8) must arrive with nothing
        //    in between.
        c.send_line(r#"{"event":"EngineStateChanged","payload":{}}"#)
            .unwrap();
        write_message(
            &mut c,
            &req(
                8,
                Method::Hello {
                    version: crate::agent::PROTOCOL_VERSION.into(),
                },
            ),
        )
        .unwrap();
        let f: Frame = read_message(&mut c).unwrap().unwrap();
        let Frame::Response(r) = f else {
            panic!("resp4 expected")
        };
        assert_eq!(r.id, 8);
        assert!(r.error.is_none());

        drop(c);
        t.join().unwrap();
        assert_eq!(shared.bus.subscriber_count(), 0);
    }

    /// ConfigReload re-reads the on-disk file (the agent is the single config
    /// writer, but users edit the TOML too): a valid edit swaps into `Shared`
    /// and acks with a ConfigReloaded push; an invalid one errors and keeps
    /// the running config untouched.
    #[test]
    fn config_reload_picks_up_valid_edits_and_rejects_invalid() {
        let (shared, base) = test_shared("reload");

        // Valid on-disk change: bump the log level + pin a known-good binding
        // path through reload.
        let mut edited = base.clone();
        edited.logging.loglevel = "trace".into();
        crate::config::manager::save(&edited, &shared.config_path).unwrap();
        let frames = handle_request(&shared, &mut true, req(20, Method::ConfigReload), 1);
        let resp = first_response(frames.clone());
        assert!(resp.error.is_none(), "{:?}", resp.error);
        assert!(
            frames.iter().any(|f| matches!(
                f,
                Frame::Notification(n) if n.event == Event::ConfigReloaded
            )),
            "ConfigReloaded push expected"
        );
        assert_eq!(shared.lock_config().logging.loglevel, "trace");

        // Invalid on-disk state (bad combo passes TOML parsing but fails
        // binding validation): reload must refuse and not disturb memory.
        let mut broken = shared.lock_config().clone();
        broken.default.button_top_left = Some(crate::config::TargetEvent::Keyboard {
            binding: "Ctrl+Bogus".into(),
            label: "".into(),
        });
        crate::config::manager::save(&broken, &shared.config_path).unwrap();
        let resp = first_response(handle_request(
            &shared,
            &mut true,
            req(21, Method::ConfigReload),
            1,
        ));
        assert!(resp.error.unwrap().msg.contains("Bogus"));
        assert_eq!(shared.lock_config().logging.loglevel, "trace");
        assert!(shared.lock_config().default.button_top_left.is_some());
    }

    /// Peer-credential gate: the test environment connects as the agent's own
    /// euid, so the accept path passes; a foreign uid is rejected by the pure
    /// kernel (an in-process test cannot drop to another uid to produce a
    /// real foreign peer, so the reject path is asserted on the kernel).
    #[test]
    fn peer_credential_gate_admits_same_uid_and_rejects_foreign() {
        let (a, _b) = US::pair().unwrap();
        // Same-uid socket pair (the test env) is admitted.
        assert!(check_peer_credentials(&a).is_ok());
        let euid = unsafe { libc::geteuid() } as libc::uid_t;
        assert!(peer_uid_allowed(euid, euid));
        // Foreign uids — including root when we are not root — are rejected.
        assert!(!peer_uid_allowed(euid.wrapping_add(1), euid));
        if euid != 0 {
            assert!(!peer_uid_allowed(0, euid));
        }
    }

    /// The socket is created 0600 even before the explicit chmod: the bind
    /// runs under umask 0o077, so the mode check in bind_socket_with_identity
    /// passes and no world-accessible window exists.
    #[test]
    fn bind_socket_creates_socket_private_from_the_start() {
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join("override-hub-agent-rpc-umask");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sock = dir.join("agent.sock");
        let l = bind_socket(&sock).expect("bind ok");
        let mode = std::fs::symlink_metadata(&sock).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o600, "socket must be 0600 immediately after bind");
        drop(l);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Pipelined requests must queue behind a busy worker, not fail with a
    /// spurious "request worker busy": Hello, then a blocking EngineStart
    /// (the worker waits on the pipeline reply), then two EngineStatus
    /// requests sent back-to-back.
    #[test]
    fn pipelined_requests_queue_behind_a_busy_worker() {
        let (shared, _) = test_shared("busy-worker");
        let (client, server) = US::pair().unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(15)))
            .unwrap();
        let s2 = shared.clone();
        let t = thread::spawn(move || serve_conn(s2, server));
        let mut c = UnixLineTransport::new(client).unwrap();

        write_message(&mut c, &req(1, Method::Hello { version: "1.0".into() })).unwrap();
        write_message(&mut c, &req(2, Method::EngineStart)).unwrap();
        write_message(&mut c, &req(3, Method::EngineStatus)).unwrap();
        write_message(&mut c, &req(4, Method::EngineStatus)).unwrap();

        let mut responses: std::collections::HashMap<u64, Response> =
            std::collections::HashMap::new();
        for _ in 0..32 {
            if responses.len() == 4 {
                break;
            }
            match read_message::<Frame>(&mut c) {
                Ok(Some(Frame::Response(r))) => {
                    responses.insert(r.id, r);
                }
                Ok(Some(_)) => {} // notifications (LogLine pushes) — skip
                Ok(None) | Err(_) => break,
            }
        }
        let hello = responses.get(&1).expect("hello response");
        assert!(hello.error.is_none());
        // id 2 (EngineStart) errors after the pipeline timeout — that is the
        // daemon's business in this test, not a queue failure:
        assert!(responses.contains_key(&2));
        // The pipelined EngineStatus requests must get real results, never
        // the spurious E_INTERNAL "request worker busy".
        for id in [3u64, 4] {
            let r = responses.get(&id).expect("response expected");
            assert!(
                r.error.is_none(),
                "id {id} must not be a queue error: {:?}",
                r.error
            );
            assert_eq!(
                r.result.as_ref().unwrap()["state"],
                json!(shared.state())
            );
        }

        drop(c);
        t.join().unwrap();
        assert_eq!(shared.bus.subscriber_count(), 0);
    }
}
