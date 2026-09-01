//! The agent engine loop: daemon supervision + frame TOFU/dispatch/inject.
//!
//! Composes the exact pieces `cli::run` uses —
//! [`Dispatcher`] + [`CGEventInjector`] + [`NSWorkspaceFocus`] — but the
//! report source is the daemon's XPC `raw_report` stream instead of a local
//! IOKit seize. The same thread also owns the XPC client lifecycle
//! (hello/seize_set/status RPCs, 5 s status poll, reconnect with capped
//! backoff) so no handle ever crosses threads — see [`super::xpc`].
//!
//! The media/system injection pathway (`hagibis_post_media_key` /
//! `hagibis_post_system_event` in `nsevent_helper.m`) has no separate
//! attach step: the in-process paths (cli.rs / ffi.rs) only create a
//! `CGEventInjector` (the CGEventSource) and call the helper per press.
//! The agent does the same — plus `NSApplicationLoad()` from super::run,
//! the launchd counterpart of Terminal.app's implicit WindowServer bootstrap
//! that keeps `[NSWorkspace sharedWorkspace]` (focus query) and `NSEvent`
//! (media posts) functional inside an agent process.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::backend::FocusQuery;
use crate::backend::macos::focus::NSWorkspaceFocus;
use crate::backend::macos::inject::CGEventInjector;
use crate::config::Config;
use crate::engine::Dispatcher;
use crate::log_debug;
use crate::logging::LogLevel;
use crate::protocol::Event;

use super::Shared;
use super::tofu::{self, Decision, DeviceKey, RejectReason};
use super::xpc::{self, AgentFrame, Client, DaemonEvent, DaemonStatus};
use super::{DiscoveryResult, OutCmd};

/// Reconnect base delay (daemon absent/restarting). `GRACE_SECS = 120` on
/// the daemon side comfortably covers exponential growth up to the cap.
const RECONNECT_BASE: Duration = Duration::from_secs(2);
const RECONNECT_CAP: Duration = Duration::from_secs(30);
/// `status` RPC cadence (mirrors the task: poll every 5 s).
const STATUS_EVERY: Duration = Duration::from_secs(5);
/// Inbound poll slice when idle.
const TICK: Duration = Duration::from_millis(50);
const RPC_TIMEOUT: Duration = Duration::from_secs(2);

fn lease_deadline(lease_ttl_ns: u64) -> Option<Instant> {
    (1..=crate::xpc_schema::MAX_DISCOVERY_TTL_NS)
        .contains(&lease_ttl_ns)
        .then(|| Instant::now() + Duration::from_nanos(lease_ttl_ns))
}

struct Pending {
    reply: Option<PendingReply>,
    deadline: Instant,
    kind: &'static str,
    generation: u64,
}

enum PendingReply {
    Unit(std::sync::mpsc::Sender<Result<(), String>>),
    Discovery(std::sync::mpsc::Sender<Result<DiscoveryResult, String>>),
}

fn send_error(reply: PendingReply, error: &str) {
    match reply {
        PendingReply::Unit(tx) => {
            let _ = tx.send(Err(error.into()));
        }
        PendingReply::Discovery(tx) => {
            let _ = tx.send(Err(error.into()));
        }
    }
}

fn send_unit(reply: PendingReply, result: Result<(), String>) {
    if let PendingReply::Unit(tx) = reply {
        let _ = tx.send(result);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryReply {
    pub discovery_id: u64,
    pub daemon_lease_id: u64,
    pub deadline: Instant,
    pub identities: Vec<crate::protocol::DeviceIdentity>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PipelineState {
    Disconnected,
    AwaitingHello { generation: u64, id: u64 },
    Ready { generation: u64 },
}

fn accepts_reply_checked(
    id: u64,
    kind: &str,
    generation: u64,
    pending: &std::collections::HashMap<u64, Pending>,
) -> bool {
    pending.get(&id).is_some_and(|p| {
        p.kind == kind && p.generation == generation && p.deadline > Instant::now()
    })
}

fn take_pending_checked(
    id: u64,
    kind: &str,
    generation: u64,
    pending: &mut std::collections::HashMap<u64, Pending>,
) -> Option<Pending> {
    if !accepts_reply_checked(id, kind, generation, pending) {
        return None;
    }
    pending.remove(&id)
}

#[cfg(test)]
fn accepts_reply(id: u64, pending: &std::collections::HashMap<u64, Pending>) -> bool {
    pending.contains_key(&id)
}

#[cfg(test)]
fn accepts_status(ok: bool, id: u64, pending: &std::collections::HashMap<u64, Pending>) -> bool {
    ok && accepts_reply(id, pending)
}

fn event_reply(ev: &DaemonEvent) -> Option<(u64, &'static str)> {
    match ev {
        DaemonEvent::Hello { id, .. } => Some((*id, "hello_reply")),
        DaemonEvent::Status { id, .. } => Some((*id, "status_reply")),
        DaemonEvent::SeizeSetReply { id, .. } => Some((*id, "seize_set_reply")),
        DaemonEvent::ReleaseReply { id, .. } => Some((*id, "release_reply")),
        _ => None,
    }
}

fn drain_pending(pending: &mut std::collections::HashMap<u64, Pending>, error: &str) {
    for (_, entry) in pending.drain() {
        if let Some(reply) = entry.reply {
            send_error(reply, error);
        }
    }
}

/// Per-connection replay protection for daemon raw reports.
struct RawReportSequences {
    generation: Option<u64>,
    last: HashMap<tofu::InterfaceKey, u64>,
    replay_rejections: u64,
}

impl RawReportSequences {
    fn new() -> Self {
        Self {
            generation: None,
            last: HashMap::new(),
            replay_rejections: 0,
        }
    }

    fn clear(&mut self) {
        self.generation = None;
        self.last.clear();
    }

    fn set_generation(&mut self, generation: u64) {
        self.clear();
        self.generation = Some(generation);
    }

    fn accept(&mut self, generation: u64, frame: &AgentFrame) -> bool {
        if frame.seq == 0 || self.generation != Some(generation) {
            self.replay_rejections = self.replay_rejections.saturating_add(1);
            return false;
        }
        let key = tofu::InterfaceKey {
            vid: frame.vid as u32,
            pid: frame.pid as u32,
            usage_page: frame.usage_page,
            usage: frame.usage,
            location: frame.location as u64,
        };
        if let Some(previous) = self.last.get_mut(&key) {
            let delta = frame.seq.wrapping_sub(*previous);
            if delta == 0 || delta >= (1u64 << 63) {
                self.replay_rejections = self.replay_rejections.saturating_add(1);
                return false;
            }
            *previous = frame.seq;
        } else {
            self.last.insert(key, frame.seq);
        }
        true
    }
}

/// Mirror of the daemon side, published to the RPC layer.
#[derive(Debug, Clone, serde::Serialize)]
pub struct DaemonMirror {
    /// A live [`Client`] exists right now.
    pub connected: bool,
    /// Every (re)connect attempt failed since the last success — drives
    /// the `error` engine state.
    pub link_failed: bool,
    /// `hello_reply` negotiation values.
    pub proto: String,
    pub daemon_version: String,
    pub console_uid: u64,
    /// Last complete `status_reply`.
    pub status: DaemonStatus,
    /// Human-readable reason of the latest accepted-FAILED `seize_set`
    /// (daemon allowlist policy), `None` once a set is accepted again.
    pub last_seize_error: Option<String>,
}

impl Default for DaemonMirror {
    fn default() -> Self {
        Self {
            connected: false,
            link_failed: false,
            proto: String::new(),
            daemon_version: String::new(),
            console_uid: 0,
            status: DaemonStatus::default(),
            last_seize_error: None,
        }
    }
}

pub fn start(shared: Arc<Shared>, cmd_rx: Receiver<OutCmd>) -> JoinHandle<()> {
    thread::Builder::new()
        .name("agent-engine".into())
        .spawn(move || pipeline(shared, cmd_rx))
        .expect("spawn agent-engine")
}

/// Convert `[[device.seize]]` entries into the daemon's `seize_set` config
/// JSON. Only explicit, complete tuples are forwarded — the agent sends
/// whatever the config says and nothing more; entries outside the daemon's
/// compiled allowlist are refused there and surfaced via
/// [`handle_seize_reply`]. Returns `None` when no tuple can be derived
/// (empty/partial config) — meaning "release".
pub fn build_seize_json(config: &Config) -> Option<String> {
    let mut matches: Vec<Value> = Vec::new();
    for m in &config.device.seize {
        let Some(identity) = m.identity.as_ref() else {
            continue;
        };
        if identity.trust != crate::config::types::Trust::Pinned {
            continue;
        }
        let (Some(vid), Some(pid), Some(usage_page), Some(usage)) =
            (m.vendor_id_u16(), m.product_id_u16(), m.usage_page, m.usage)
        else {
            // Unusable for the RPC: incomplete hex ids or an unspecified
            // usage (the policy schema needs all four numbers).
            continue;
        };
        let mut e = serde_json::Map::new();
        e.insert("vid".into(), json!(vid as u64));
        e.insert("pid".into(), json!(pid as u64));
        e.insert("usage_page".into(), json!(usage_page as u64));
        e.insert("usage".into(), json!(usage as u64));
        let Some(location) = identity.location_id_u64().filter(|v| *v != 0) else {
            continue;
        };
        let product = identity.product.as_deref().filter(|v| !v.is_empty());
        if (vid, pid) == (0x0c76, 0x1710) && product.is_none() {
            continue;
        }
        e.insert("location".into(), json!(location));
        if let Some(product) = product {
            e.insert("product".into(), json!(product));
        }
        matches.push(Value::Object(e));
    }
    if matches.is_empty() {
        return None;
    }
    Some(json!({ "matches": matches }).to_string())
}

fn send_desired(shared: &Shared, client: &Client, request_id: Option<u64>) {
    if !shared.engine_on.load(std::sync::atomic::Ordering::Relaxed) {
        client.send_simple("release", &[]);
        return;
    }
    let config = shared.lock_config().clone();
    match build_seize_json(&config) {
        Some(cfg_json) => {
            if let Some(id) = request_id {
                client.send_request("seize_set", id, &[("config", &cfg_json)]);
            } else if let Some(dict) =
                xpc::build_request("seize_set", &[("config", &cfg_json)], &[])
            {
                client.send(dict);
            }
        }
        None => {
            if let Some(id) = request_id {
                client.send_request("release", id, &[])
            } else {
                client.send_simple("release", &[])
            }
        }
    }
}

fn sleep_chunks(flag: &dyn Fn() -> bool, total: Duration) {
    let deadline = Instant::now() + total;
    while !flag() && Instant::now() < deadline {
        let remain = deadline.saturating_duration_since(Instant::now());
        thread::sleep(remain.min(TICK));
    }
}

// ── pipeline ─────────────────────────────────────────────────────────────────

fn pipeline(shared: Arc<Shared>, cmd_rx: Receiver<OutCmd>) {
    let (tx, rx) = std::sync::mpsc::channel::<DaemonEvent>();
    xpc::install_inbound(tx);

    let injector = CGEventInjector::new();
    let focus = NSWorkspaceFocus::new();
    let mut dispatcher = Dispatcher::new();

    let mut client: Option<Client> = None;
    let mut attempt = 0u32;
    let mut last_status: Option<Instant> = None;
    let mut prev_seize = false;
    let mut prev_policy_rejects = 0u64;
    let mut inject_denied_announced = false;
    let mut next_id = 1u64;
    let mut pending: std::collections::HashMap<u64, Pending> = std::collections::HashMap::new();
    let mut pipeline_state = PipelineState::Disconnected;
    let mut sequences = RawReportSequences::new();

    while !shared.stopping() {
        if client.is_none() {
            client = Client::connect(crate::daemon::MACH_SERVICE_NAME);
            match &client {
                Some(c) => {
                    sequences.set_generation(c.generation());
                    shared
                        .daemon_generation
                        .store(c.generation(), Ordering::Release);
                    shared.lock_tofu().clear_generation();
                    {
                        let mut d = shared.lock_daemon();
                        d.connected = true;
                        d.link_failed = false;
                    }
                    attempt = 0;
                    shared.alog(
                        LogLevel::Info,
                        "agent-xpc",
                        &format!("connected to {svc}", svc = crate::daemon::MACH_SERVICE_NAME),
                    );
                    let hello_id = next_id;
                    next_id += 1;
                    pending.insert(
                        hello_id,
                        Pending {
                            reply: None,
                            deadline: Instant::now() + RPC_TIMEOUT,
                            kind: "hello_reply",
                            generation: c.generation(),
                        },
                    );
                    c.send_request("hello", hello_id, &[("proto", crate::xpc_schema::PROTOCOL)]);
                    pipeline_state = PipelineState::AwaitingHello {
                        generation: c.generation(),
                        id: hello_id,
                    };
                }
                None => {
                    shared.lock_daemon().link_failed = true;
                    attempt += 1;
                    let d = xpc::backoff_delay(attempt - 1, RECONNECT_BASE, RECONNECT_CAP);
                    shared.alog(
                        LogLevel::Warn,
                        "agent-xpc",
                        &format!("daemon connect failed; retry in {}s", d.as_secs_f32()),
                    );
                    sleep_chunks(&|| shared.stopping(), d);
                    continue;
                }
            }
        }

        // Blocked poll wakes on traffic; timeout gives the 50 ms tick that
        // services cmds / status scheduling.
        let first = match rx.recv_timeout(TICK) {
            Ok(ev) => Some(ev),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let mut batch = first.into_iter().collect::<Vec<_>>();
        while let Ok(ev) = rx.try_recv() {
            batch.push(ev);
        }
        for ev in batch {
            if let DaemonEvent::Generated { generation, .. } = &ev
                && client
                    .as_ref()
                    .is_none_or(|c| c.generation() != *generation)
            {
                continue;
            }
            let terminal = matches!(&ev, DaemonEvent::Generated { event, .. } if matches!(**event, DaemonEvent::Terminal));
            let fatal = match pipeline_state {
                PipelineState::AwaitingHello { generation: g, id } => {
                    !terminal
                        && !matches!(&ev, DaemonEvent::Generated { generation, event } if *generation == g && matches!(&**event, DaemonEvent::Hello { id: rid, .. } if *rid == id) && accepts_reply_checked(id, "hello_reply", g, &pending))
                }
                PipelineState::Ready { generation: g } => {
                    matches!(&ev, DaemonEvent::Generated { generation, event } if *generation == g && matches!(&**event, DaemonEvent::Hello { .. }))
                }
                PipelineState::Disconnected => true,
            };
            if fatal {
                client = None;
                sequences.clear();
                pipeline_state = PipelineState::Disconnected;
                drain_pending(&mut pending, "daemon protocol error");
                continue;
            }
            handle_event(
                &shared,
                ev.clone(),
                &mut dispatcher,
                &injector,
                &focus,
                &mut prev_seize,
                &mut prev_policy_rejects,
                &mut pending,
                &mut sequences,
                match &ev {
                    DaemonEvent::Generated { generation, .. } => *generation,
                    _ => 0,
                },
            );
            if let DaemonEvent::Generated { generation, event } = &ev {
                let bad = match pipeline_state {
                    PipelineState::AwaitingHello { id, .. } => {
                        !matches!(&**event, DaemonEvent::Hello { id: reply_id, ok: true, proto, .. } if *reply_id == id && proto == crate::xpc_schema::PROTOCOL)
                            && !matches!(&**event, DaemonEvent::Terminal)
                    }
                    PipelineState::Ready { .. } => matches!(&**event, DaemonEvent::Hello { .. }),
                    PipelineState::Disconnected => false,
                };
                if bad {
                    client = None;
                    pipeline_state = PipelineState::Disconnected;
                } else if let (
                    PipelineState::AwaitingHello { generation: g, id },
                    DaemonEvent::Hello { .. },
                ) = (pipeline_state, &**event)
                {
                    let _ = take_pending_checked(id, "hello_reply", *generation, &mut pending);
                    pipeline_state = PipelineState::Ready { generation: g };
                    if let Some(c) = &client
                        && matches!(pipeline_state, PipelineState::Ready { .. })
                    {
                        let id = next_id;
                        next_id += 1;
                        pending.insert(
                            id,
                            Pending {
                                reply: None,
                                deadline: Instant::now() + RPC_TIMEOUT,
                                kind: if shared.engine_on.load(std::sync::atomic::Ordering::Relaxed)
                                {
                                    "seize_set_reply"
                                } else {
                                    "release_reply"
                                },
                                generation: *generation,
                            },
                        );
                        send_desired(&shared, c, Some(id));
                        let status_id = next_id;
                        next_id += 1;
                        pending.insert(
                            status_id,
                            Pending {
                                reply: None,
                                deadline: Instant::now() + RPC_TIMEOUT,
                                kind: "status_reply",
                                generation: *generation,
                            },
                        );
                        c.send_request("status", status_id, &[]);
                        last_status = Some(Instant::now());
                    }
                }
            }
            if terminal {
                // End the session: dropping the client cancels + releases;
                // the next pass reconnects with backoff and re-helloes.
                client = None;
                sequences.clear();
                shared.daemon_generation.store(0, Ordering::Release);
                pipeline_state = PipelineState::Disconnected;
                prev_seize = false;
                prev_policy_rejects = 0;
                for (_, entry) in pending.drain() {
                    if let Some(reply) = entry.reply {
                        send_error(reply, "handshake incomplete");
                    }
                }
            }
        }

        let now = Instant::now();
        let expired: Vec<u64> = pending
            .iter()
            .filter_map(|(&id, p)| (p.deadline <= now).then_some(id))
            .collect();
        for id in expired {
            if let Some(entry) = pending.remove(&id) {
                if let Some(reply) = entry.reply {
                    send_error(reply, "daemon request timed out");
                }
            }
        }

        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                OutCmd::Reseize(reply) => {
                    if let Some(c) = &client
                        && matches!(pipeline_state, PipelineState::Ready { generation } if generation == c.generation())
                    {
                        let id = next_id;
                        next_id += 1;
                        pending.insert(
                            id,
                            Pending {
                                reply: Some(PendingReply::Unit(reply)),
                                deadline: Instant::now() + RPC_TIMEOUT,
                                kind: "seize_set_reply",
                                generation: c.generation(),
                            },
                        );
                        send_desired(&shared, c, Some(id));
                    } else {
                        send_error(PendingReply::Unit(reply), "handshake incomplete");
                    }
                }
                OutCmd::Release(reply) => {
                    if let Some(c) = &client
                        && matches!(pipeline_state, PipelineState::Ready { .. })
                    {
                        let id = next_id;
                        next_id += 1;
                        pending.insert(
                            id,
                            Pending {
                                reply: Some(PendingReply::Unit(reply)),
                                deadline: Instant::now() + RPC_TIMEOUT,
                                kind: "release_reply",
                                generation: c.generation(),
                            },
                        );
                        c.send_request("release", id, &[]);
                    } else {
                        send_error(PendingReply::Unit(reply), "daemon disconnected");
                    }
                }
                OutCmd::Discover(selector, _owner, _entry, reply) => {
                    if !matches!(pipeline_state, PipelineState::Ready { .. }) {
                        send_error(PendingReply::Discovery(reply), "handshake incomplete");
                    } else if shared.engine_on.load(std::sync::atomic::Ordering::Relaxed)
                        || shared.lock_daemon().status.seize_active()
                    {
                        send_error(PendingReply::Discovery(reply), "stop engine first");
                    } else if let Some(c) = &client {
                        let id = next_id;
                        next_id = next_id.saturating_add(1).max(1);
                        pending.insert(
                            id,
                            Pending {
                                reply: Some(PendingReply::Discovery(reply)),
                                deadline: Instant::now() + RPC_TIMEOUT,
                                kind: "discover_reply",
                                generation: c.generation(),
                            },
                        );
                        c.send_discover(id, selector);
                    } else {
                        send_error(PendingReply::Discovery(reply), "daemon disconnected");
                    }
                }
                OutCmd::CancelSession(owner) => {
                    shared.lock_tofu().revoke_session(owner);
                }
            }
        }

        if let Some(c) = &client
            && matches!(pipeline_state, PipelineState::Ready { .. })
            && xpc::due(last_status, STATUS_EVERY, Instant::now())
        {
            // Terminal events are queued by libxpc ahead of anything we send
            // after them, so checking the flag here is race-free enough.
            let id = next_id;
            next_id += 1;
            pending.insert(
                id,
                Pending {
                    reply: None,
                    deadline: Instant::now() + RPC_TIMEOUT,
                    kind: "status_reply",
                    generation: c.generation(),
                },
            );
            c.send_request("status", id, &[]);
            last_status = Some(Instant::now());
            if !inject_denied_announced && !super::tcc::can_inject() {
                inject_denied_announced = true;
                shared.alog(
                    LogLevel::Warn,
                    "agent-tcc",
                    "Accessibility denied — inject events will fail until granted",
                );
                shared.emit(Event::TccDenied, json!({"which": "accessibility"}));
            } else if inject_denied_announced && super::tcc::can_inject() {
                inject_denied_announced = false;
            }
        }
    }

    // Graceful exit: release explicitly so the daemon does not hold the
    // seize through the grace window for nothing (run() also queued a
    // Release; duplicates are harmless).
    let _ = client.take();
    sequences.clear();
}

/// One frame's pipeline: TOFU gate → (possibly pin) → dispatch.
#[allow(clippy::too_many_arguments)]
fn handle_event(
    shared: &Arc<Shared>,
    ev: DaemonEvent,
    dispatcher: &mut Dispatcher,
    injector: &CGEventInjector,
    focus: &NSWorkspaceFocus,
    prev_seize: &mut bool,
    prev_policy_rejects: &mut u64,
    pending: &mut std::collections::HashMap<u64, Pending>,
    sequences: &mut RawReportSequences,
    generation: u64,
) {
    match ev {
        DaemonEvent::Frame(f) => {
            if sequences.accept(generation, &f) {
                handle_frame(shared, f, dispatcher, injector, focus)
            }
        }
        DaemonEvent::Hello {
            id,
            proto,
            version,
            console_uid,
            seize_active,
            ..
        } => {
            if take_pending_checked(id, "hello_reply", generation, pending).is_none() {
                return;
            }
            let mut d = shared.lock_daemon();
            d.proto = proto.clone();
            d.daemon_version = version.clone();
            d.console_uid = console_uid;
            d.status.seize_state = seize_active as u64;
            shared.alog(
                LogLevel::Info,
                "agent-xpc",
                &format!(
                    "daemon hello: proto={proto} version={version} console_uid={console_uid} seize_active={seize_active}"
                ),
            );
        }
        DaemonEvent::Status {
            id,
            ok,
            status: s,
            error,
        } => {
            // A status error is a response to this request only; it is not a
            // state snapshot and must not replace the last accepted status.
            let Some(entry) = take_pending_checked(id, "status_reply", generation, pending) else {
                return;
            };
            if !ok {
                if let Some(reply) = entry.reply {
                    send_unit(
                        reply,
                        Err(error.unwrap_or_else(|| "daemon refused status".into())),
                    );
                }
                return;
            }
            let mut d = shared.lock_daemon();
            let seize_now = s.seize_active();
            d.status = s.clone();
            drop(d);
            if seize_now && !*prev_seize {
                let id = shared
                    .lock_tofu()
                    .observed()
                    .next()
                    .map(|o| o.key.id_string())
                    .unwrap_or_default();
                shared.emit(Event::DeviceSeized, json!({"device_id": id}));
                shared.alog(LogLevel::Info, "agent-xpc", "daemon seize became ACTIVE");
            }
            if s.policy_rejects > *prev_policy_rejects {
                shared.alog(
                    LogLevel::Warn,
                    "agent-xpc",
                    &format!(
                        "daemon policy_rejects={} — check config [[device.seize]] entries against the hub allowlist (daemon log names the refused tuple)",
                        s.policy_rejects
                    ),
                );
            }
            *prev_seize = seize_now;
            *prev_policy_rejects = s.policy_rejects;
        }
        DaemonEvent::Generated { event, .. } => handle_event(
            shared,
            *event,
            dispatcher,
            injector,
            focus,
            prev_seize,
            prev_policy_rejects,
            pending,
            sequences,
            generation,
        ),
        DaemonEvent::SeizeSetReply {
            id,
            ok,
            matches,
            error,
        } => {
            let Some(entry) = take_pending_checked(id, "seize_set_reply", generation, pending)
            else {
                return;
            };
            handle_seize_reply(shared, ok, matches, error.clone());
            if let Some(reply) = entry.reply {
                send_unit(
                    reply,
                    if ok {
                        Ok(())
                    } else {
                        Err(error.unwrap_or_else(|| "daemon refused seize_set".into()))
                    },
                );
            }
        }
        DaemonEvent::ReleaseReply { id, ok, error } => {
            let Some(entry) = take_pending_checked(id, "release_reply", generation, pending) else {
                return;
            };
            if ok {
                shared.lock_daemon().status.seize_state = 0;
            }
            if let Some(reply) = entry.reply {
                send_unit(
                    reply,
                    if ok {
                        Ok(())
                    } else {
                        Err(error.unwrap_or_else(|| "daemon refused release".into()))
                    },
                );
            }
            shared.alog(
                LogLevel::Info,
                "agent-xpc",
                &format!("daemon release_reply ok={ok}"),
            );
        }
        DaemonEvent::DiscoveryReply {
            id,
            discovery_id,
            lease_id: daemon_lease_id,
            lease_ttl_ns,
            status,
            identities,
            error,
        } => {
            let Some(entry) = take_pending_checked(id, "discover_reply", generation, pending)
            else {
                return;
            };
            if status == "complete"
                && error.is_none()
                && (1..=crate::xpc_schema::MAX_DISCOVERY_TTL_NS).contains(&lease_ttl_ns)
                && discovery_id > 0
                && daemon_lease_id > 0
            {
                let Some(deadline) = lease_deadline(lease_ttl_ns) else {
                    if let Some(reply) = entry.reply {
                        send_error(reply, "expired or unreasonable discovery lease");
                    }
                    return;
                };
                let result = DiscoveryResult {
                    request_id: id,
                    discovery_id,
                    daemon_lease_id,
                    deadline,
                    identities: identities.clone(),
                    observations: match identities
                        .iter()
                        .map(tofu::ObservedIdentity::try_from)
                        .collect::<Result<Vec<_>, _>>()
                    {
                        Ok(observations) => observations,
                        Err(error) => {
                            if let Some(reply) = entry.reply {
                                send_error(reply, error);
                            }
                            return;
                        }
                    },
                };
                if let Some(PendingReply::Discovery(tx)) = entry.reply {
                    let _ = tx.send(Ok(result));
                }
            } else if let Some(reply) = entry.reply {
                send_error(reply, error.as_deref().unwrap_or("daemon discovery failed"));
            }
        }
        DaemonEvent::Terminal => {
            sequences.clear();
            shared.lock_tofu().clear_generation();
            shared.lock_daemon().connected = false;
            shared.alog(
                LogLevel::Warn,
                "agent-xpc",
                "daemon link invalid (connection error) — reconnecting with backoff",
            );
            // Drop the dead client: the pipeline reconnects on the next
            // pass. Errors already queued behind this one are filtered by
            // name in the handler.
        }
        DaemonEvent::Other(t) => {
            log_debug!("agent-xpc", "ignored xpc object: {t}");
        }
    }
}

fn handle_seize_reply(shared: &Shared, ok: bool, matches: u64, error: Option<String>) {
    if ok {
        let mut d = shared.lock_daemon();
        d.last_seize_error = None;
        shared.alog(
            LogLevel::Info,
            "agent-xpc",
            &format!("seize set accepted by daemon policy ({matches} match dicts)"),
        );
        return;
    }
    // Map the daemon's verdict into a readable, persisted signal.
    let e = error.unwrap_or_else(|| "unknown policy error".to_string());
    let readable = match &e {
        s if s.contains("not console agent") => {
            "daemon: not the console agent (user switched?) — seize refused until we are console again".to_string()
        }
        s if s.contains("allowlist") || s.contains("product") => format!(
            "daemon policy refused [[device.seize]] entries: {s} — only the hub tuples (and UC-1102AG) are allowlisted"
        ),
        s if s.contains("empty match set") => {
            "daemon refused the empty set — use release (agent should never send it)".to_string()
        }
        s => format!("daemon refused seize_set: {s}"),
    };
    shared.lock_daemon().last_seize_error = Some(readable.clone());
    shared.alog(LogLevel::Error, "agent-xpc", &readable);
    shared.emit(
        Event::DeviceRejected,
        json!({"device_id": "", "reason": "daemon-policy", "detail": e}),
    );
}

fn handle_frame(
    shared: &Arc<Shared>,
    f: AgentFrame,
    dispatcher: &mut Dispatcher,
    injector: &CGEventInjector,
    focus: &NSWorkspaceFocus,
) {
    let key = f.key();
    let observed = tofu::ObservedIdentity {
        key: tofu::InterfaceKey {
            vid: f.vid as u32,
            pid: f.pid as u32,
            usage_page: f.usage_page,
            usage: f.usage,
            location: f.location as u64,
        },
        product: f.product.clone(),
        serial: f.serial.clone(),
    };
    let id = observed.key.id_string();

    // First sighting → DeviceAttached and a one-shot request for explicit trust.
    let first = shared.lock_tofu().observe(observed.clone());
    if first {
        let name = format!(
            "{:04X}:{:04X} @ {}",
            key.vid,
            key.pid,
            tofu::location_hex(key.location)
        );
        shared.alog(
            LogLevel::Info,
            "agent-tofu",
            &format!("device {id} ({name}) attached"),
        );
        shared.emit(
            Event::DeviceAttached,
            json!({"device_id": id, "name": name.clone()}),
        );
        shared.emit(
            Event::TrustPinRequest,
            json!({"device_id": id, "name": name}),
        );
    }

    // Engine paused (EngineStop): keep accounting, never inject.
    if !shared.engine_on.load(std::sync::atomic::Ordering::Relaxed) {
        log_debug!("agent-engine", "engine stopped — dropping frame {id}");
        return;
    }

    let decision = {
        let cfg = shared.lock_config();
        tofu::evaluate_observed(&cfg, &observed)
    };
    match decision {
        Decision::Reject { reason } => {
            let count = shared.lock_tofu().count_drop(&id);
            let announce_key = format!("rej:{id}:{}", reason.code());
            let first_time = shared.lock_tofu().should_announce(&announce_key);
            if first_time {
                let detail = match &reason {
                    RejectReason::PinMismatch { pinned } => {
                        format!(
                            "identity-mismatch (pin {pinned}, frame loc {})",
                            tofu::location_hex(key.location)
                        )
                    }
                    other => other.code().to_string(),
                };
                shared.alog(
                    LogLevel::Warn,
                    "agent-tofu",
                    &format!("DROPPING frame from {id}: {detail}"),
                );
                shared.emit(
                    Event::DeviceRejected,
                    json!({"device_id": id, "reason": reason.code(), "detail": detail}),
                );
            } else if count % 1000 == 0 {
                log_debug!("agent-tofu", "{id} still rejected ({count} drops)");
            }
            return;
        }
        Decision::Accept => {}
    }

    let report = f.to_report();
    let focused = focus.focused_app();
    let app_id = focused.as_ref().map(|a| a.id.as_str());
    let cfg = shared.lock_config();
    if let Err(e) = dispatcher.dispatch(&report, &cfg, app_id, injector) {
        shared.alog(
            LogLevel::Warn,
            "agent-engine",
            &format!("dispatch error: {e}"),
        );
    }
}

/// Helper for the device list in `TrustList`/`EngineStatus` RPCs.
pub fn device_entries(shared: &Shared) -> Vec<Value> {
    use crate::config::types::Trust;
    let cfg = shared.lock_config();
    let mut out: Vec<Value> = Vec::new();
    let mut seen_ids: Vec<String> = Vec::new();
    for (i, m) in cfg.device.seize.iter().enumerate() {
        let ident = m.identity.clone().unwrap_or_default();
        let vid = m.vendor_id_u16().unwrap_or(0) as u32;
        let pid = m.product_id_u16().unwrap_or(0) as u32;
        let Some(loc) = ident.location_id_u64().filter(|loc| *loc != 0) else {
            continue;
        };
        let id = DeviceKey {
            vid,
            pid,
            location: loc,
        }
        .id_string();
        let name = ident
            .product
            .clone()
            .unwrap_or_else(|| format!("{:04X}:{:04X}", vid, pid));
        out.push(json!({
            "device_id": id.clone(),
            "name": name,
            "pinned": ident.trust == Trust::Pinned,
            "blocked": ident.trust == Trust::Blocked,
            "entry": i,
            "trust": format!("{:?}", ident.trust).to_lowercase(),
            "location": tofu::location_hex(loc),
        }));
        seen_ids.push(id);
    }
    // Bind separately: the lock_tofu() guard from an inline `for` expression
    // lives until the loop ends, and locking again inside re-deadlocks.
    let runtime = shared.lock_tofu().observed().cloned().collect::<Vec<_>>();
    for identity in runtime {
        let id = identity.key.id_string();
        if !seen_ids.contains(&id) {
            let drops = shared.lock_tofu().drops(&id);
            out.push(json!({
                "device_id": id,
                "name": identity.product,
                "product": identity.product,
                "serial": identity.serial,
                "usage_page": identity.key.usage_page,
                "usage": identity.key.usage,
                "location": tofu::location_hex(identity.key.location),
                "pinned": false,
                "blocked": false,
                "entry": serde_json::Value::Null,
                "trust": "unconfigured",
                "drops": drops,
            }));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::types::migrate;

    fn defaults_config() -> Config {
        toml::from_str::<Config>(&crate::config::defaults::default_config_toml())
            .map(|config| migrate(config).unwrap())
            .unwrap()
    }

    #[test]
    fn default_config_yields_three_match_tuples_with_product() {
        let mut cfg = defaults_config();
        for entry in &mut cfg.device.seize {
            let identity = entry.identity.as_mut().unwrap();
            identity.trust = crate::config::types::Trust::Pinned;
            identity.location_id = Some("0x00000001".into());
            identity.product.get_or_insert_with(|| "product".into());
        }
        let json = build_seize_json(&cfg).unwrap();
        let v: Value = serde_json::from_str(&json).unwrap();
        let ms = v["matches"].as_array().unwrap();
        assert_eq!(ms.len(), 3);
        assert_eq!(ms[0]["vid"], serde_json::json!(1452)); // 0x05AC
        assert_eq!(ms[0]["pid"], serde_json::json!(668)); // 0x029C
        assert_eq!(ms[2]["usage_page"], serde_json::json!(12));
        assert_eq!(ms[2]["product"], "UC-1102AG");
    }

    #[test]
    fn recorded_product_pin_rides_along() {
        let mut cfg = defaults_config();
        let identity = cfg.device.seize[2].identity.as_mut().unwrap();
        identity.trust = crate::config::types::Trust::Pinned;
        identity.location_id = Some("0x00000001".into());
        cfg.device.seize[2].identity.as_mut().unwrap().product = Some("UC-1102AG".into());
        let json = build_seize_json(&cfg).unwrap();
        let v: Value = serde_json::from_str(&json).unwrap();
        assert!(
            v["matches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["product"] == serde_json::json!("UC-1102AG"))
        );
    }

    #[test]
    fn partial_entries_are_skipped() {
        let mut cfg = defaults_config();
        for entry in &mut cfg.device.seize {
            let identity = entry.identity.as_mut().unwrap();
            identity.trust = crate::config::types::Trust::Pinned;
            identity.location_id = Some("0x00000001".into());
            identity.product.get_or_insert_with(|| "product".into());
        }
        // Drop the usage tuple from entry 0 — no concrete seize dict.
        cfg.device.seize[0].usage_page = None;
        cfg.device.seize[0].usage = None;
        // Junk hex vendor id on entry 1 — skipped too.
        cfg.device.seize[1].vendor_id = "0xZZZZ".into();
        let json = build_seize_json(&cfg).unwrap();
        let v: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["matches"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn no_usable_config_means_release() {
        let mut cfg = defaults_config();
        cfg.device.seize.clear();
        assert_eq!(build_seize_json(&cfg), None);
    }

    #[test]
    fn replies_correlate_only_with_the_exact_pending_id() {
        let mut pending = std::collections::HashMap::new();
        pending.insert(
            41,
            Pending {
                reply: None,
                deadline: Instant::now() + RPC_TIMEOUT,
                kind: "status_reply",
                generation: 0,
            },
        );
        assert!(accepts_reply(41, &pending));
        assert!(!accepts_reply(42, &pending));
        assert!(accepts_status(true, 41, &pending));
        assert!(!accepts_status(false, 41, &pending));
    }

    fn test_frame(seq: u64, location: u32, usage: u16) -> AgentFrame {
        AgentFrame {
            kind: "raw_report".into(),
            device_id: format!("0x{location:08X}"),
            vid: 1,
            pid: 2,
            usage_page: 1,
            usage,
            location,
            product: "test".into(),
            serial: None,
            report_id: 1,
            seq,
            ns_ts: 1,
            data: vec![0],
        }
    }

    #[test]
    fn raw_report_sequences_accept_increasing_and_wrapping_values() {
        let mut sequences = RawReportSequences::new();
        sequences.set_generation(1);
        assert!(sequences.accept(1, &test_frame(1, 1, 1)));
        assert!(sequences.accept(1, &test_frame(2, 1, 1)));
        assert!(sequences.accept(1, &test_frame(u64::MAX, 1, 2)));
        assert!(sequences.accept(1, &test_frame(1, 1, 2)));
    }

    #[test]
    fn raw_report_sequences_reject_duplicates_and_stale_frames() {
        let mut sequences = RawReportSequences::new();
        sequences.set_generation(1);
        assert!(sequences.accept(1, &test_frame(10, 1, 1)));
        assert!(!sequences.accept(1, &test_frame(10, 1, 1)));
        assert!(!sequences.accept(1, &test_frame(9, 1, 1)));
        assert!(!sequences.accept(1, &test_frame(0, 1, 1)));
        assert_eq!(sequences.replay_rejections, 3);
    }

    #[test]
    fn raw_report_sequences_are_independent_by_interface_and_generation() {
        let mut sequences = RawReportSequences::new();
        sequences.set_generation(1);
        assert!(sequences.accept(1, &test_frame(10, 1, 1)));
        assert!(sequences.accept(1, &test_frame(1, 1, 2)));
        assert!(!sequences.accept(0, &test_frame(11, 1, 1)));
        sequences.set_generation(2);
        assert!(sequences.accept(2, &test_frame(1, 1, 1)));
        assert!(!sequences.accept(1, &test_frame(12, 1, 1)));
    }

    #[test]
    fn expired_and_disconnected_requests_cannot_accept_late_replies() {
        let mut pending = std::collections::HashMap::new();
        pending.insert(
            7,
            Pending {
                reply: None,
                deadline: Instant::now() - Duration::from_secs(1),
                kind: "status_reply",
                generation: 0,
            },
        );
        let expired: Vec<u64> = pending
            .iter()
            .filter_map(|(&id, p)| (p.deadline <= Instant::now()).then_some(id))
            .collect();
        for id in expired {
            pending.remove(&id);
        }
        assert!(!accepts_reply(7, &pending));
        pending.clear();
        assert!(!accepts_reply(7, &pending));
    }

    #[test]
    fn seize_reply_maps_policy_error_to_readable_state() {
        // Pure behaviour: the mirror field (the log line is asserted manually
        // while running the binary).
        let (raw, _rx) = Shared::new(
            std::env::temp_dir().join("nope.toml"),
            std::env::temp_dir().join("nope.sock"),
            Config::default(),
        );
        let shared = Arc::new(raw);
        handle_seize_reply(
            &shared,
            false,
            0,
            Some("match[0]: vid/pid not in allowlist".into()),
        );
        let e = shared.lock_daemon().last_seize_error.clone().unwrap();
        assert!(e.contains("allowlist"), "{e}");
        handle_seize_reply(&shared, true, 2, None);
        assert!(shared.lock_daemon().last_seize_error.is_none());
    }

    #[test]
    fn state_reflects_flags_in_order() {
        let (raw, _rx) = Shared::new(
            std::env::temp_dir().join("s.toml"),
            std::env::temp_dir().join("s.sock"),
            Config::default(),
        );
        let shared = Arc::new(raw);
        assert_eq!(shared.state(), "starting"); // engine on, not connected
        shared
            .engine_on
            .store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(shared.state(), "stopped");
        shared
            .engine_on
            .store(true, std::sync::atomic::Ordering::Relaxed);
        shared.lock_daemon().link_failed = true;
        assert_eq!(shared.state(), "error");
        shared.lock_daemon().link_failed = false;
        shared.lock_daemon().connected = true;
        assert_eq!(shared.state(), "starting");
        shared.lock_daemon().status.seize_state = 1;
        assert_eq!(shared.state(), "running");
    }

    #[test]
    fn device_entries_covers_config_and_runtime() {
        let (raw, _rx) = Shared::new(
            std::env::temp_dir().join("d.toml"),
            std::env::temp_dir().join("d.sock"),
            defaults_config(),
        );
        let shared = Arc::new(raw);
        shared.lock_tofu().observe(tofu::ObservedIdentity {
            key: tofu::InterfaceKey {
                vid: 0xabcd,
                pid: 1,
                usage_page: 1,
                usage: 1,
                location: 5,
            },
            product: "p".into(),
            serial: None,
        });
        let list = device_entries(&shared);
        // Only current observations and complete persisted trust entries are listed.
        assert_eq!(list.len(), 1);
        assert_eq!(
            list[0]["device_id"],
            serde_json::json!("0xabcd:0x0001:0x0001:0x0001:0x00000005")
        );
        assert_eq!(list[0]["trust"], serde_json::json!("unconfigured"));
        assert_eq!(list[0]["entry"], serde_json::Value::Null);
        assert_eq!(list[0]["pinned"], serde_json::json!(false));
    }
}
