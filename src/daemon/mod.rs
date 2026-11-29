//! Privileged hub-seizer daemon (launchd system domain, root).
//!
//! Architecture (ratified): the daemon owns the IOKit SEIZE of the hub and
//! forwards RAW input reports to a per-user agent over a Mach XPC service
//! (`com.gabrielebaldassarre.override-hub.daemon`, declared in the launchd
//! plist). The agent lives unprivileged; every device-touching decision is
//! gated here:
//!
//!  * admission: euid ≥ 500, at most one connection per uid via
//!    [`slots::SlotTable`] — a re-connect replaces (and cancels) the
//!    previous one;
//!  * routing: reports go ONLY to the connection whose uid is the current
//!    console user (polled via [`console`]); everything else is dropped and
//!    counted;
//!  * seize set: `seize_set` may only carry tuples on the compiled
//!    [`policy`] allowlist and is accepted only from the console-side agent;
//!  * lifecycle: NO seize before the agent sends its set (deliberate default:
//!    a root daemon must not hold the keyboard/consumer interfaces while the
//!    per-user agent is still absent). A disconnect releases an active seize
//!    on the next worker tick, while retaining the desired set for a restart;
//!    only a fresh accepted set makes the agent ready again.
//!
//! Threading model: `xpc_main` runs the main dispatch queue; accepted
//! connections are left on libxpc's default work queues, so handler
//! concurrency is governed by libxpc, not by us — every shared structure is
//! behind a Mutex. Use-after-free of a connection handle is impossible by
//! construction: the slot table OWNS one reference per stored connection
//! (dropped exactly once at removal), and any cross-thread consumer (the
//! worker's forward path) takes a temporary `xpc_retain` *while holding the
//! slots lock* and releases it after its last XPC call — so a concurrent
//! disconnect (cancel + ownership-drop) can never free a handle another
//! thread is using. A dedicated thread owns the seized `IOHIDManager` (seize
//! callbacks require run-loop affinity and the manager is confined to its
//! scheduling thread), pumps the run loop, drains the raw collector and
//! forwards to the console connection. A third thread polls the console user
//! into the control state.
//!
//! Linking: every `xpc_*` symbol resolves through libSystem's libxpc
//! re-export (verified against the SDK `libSystem.tbd`; no `#[link]` needed,
//! matching the existing CF/IOKit usage), plus one inline `#[link]` for
//! SystemConfiguration in `xpc_ffi`. Full runtime behaviour can only be
//! validated with a Developer-ID-signed binary under
//! `sudo launchctl bootstrap system` (deferred by the maintainer); the unit
//! tests here cover the pure kernels (decision, admission, policy, framing).

pub mod auth;
pub mod console;
pub mod frame;
pub mod policy;
pub mod slots;
pub mod xpc_ffi;
pub mod xpc_schema;

use std::ffi::{CStr, CString, c_char};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use block2::{Block, RcBlock};

use crate::backend::macos::seize::{
    DeviceIdentity, DiscoverySelector, IOKitManager, PinnedSeizeMatch, RawCollectorCtx,
};
use crate::backend::traits::seize::HIDBackend;
use crate::log_error;
use crate::log_info;
use crate::log_warn;
use crate::logging;

use frame::RawReportFrame;
use slots::{Admit, SlotTable, XpcConn};

// ── Policy constants (ratified by the reasoner) ───────────────────────────────

/// Mach service name == label in the launchd plist.
pub const MACH_SERVICE_NAME: &str = "com.gabrielebaldassarre.override-hub.daemon";
/// First real-user uid (nobody below this may connect).
pub const MIN_AGENT_UID: u32 = 500;
/// Slot-table capacity. Established (post-hello) slots are never evicted and
/// bound this table; pending (pre-hello) entries are recyclable, so pending
/// squatters can never lock out the real console agent (see [`slots::SlotTable`]).
const MAX_SLOTS: usize = 8;
/// Run-loop pump slice on the seize thread.
const PUMP_MS: u64 = 50;
/// Backoff after a FAILED (re)open (successful churn is not throttled).
const RETRY_BACKOFF: Duration = Duration::from_secs(5);

const HELLO_TIMEOUT_MS: u64 = 5_000;
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(3);

fn generation_is_current(current: u64, callback: u64) -> bool {
    current == callback
}

fn console_authorized(slot_uid: Option<u32>, console_uid: u32) -> bool {
    slot_uid == Some(console_uid)
}

fn discovery_reply_is_valid(
    status: &str,
    discovery_id: u64,
    lease_id: u64,
    identities: &[DeviceIdentity],
) -> bool {
    discovery_id != 0
        && lease_id != 0
        && matches!(status, "complete" | "error" | "timeout")
        && (status != "complete"
            || (!identities.is_empty() && identities.len() <= xpc_schema::MAX_DISCOVERY_RESULTS))
}

/// Pure kernel for the `discover_reply`: (result, timed_out) → (status, error,
/// identities). A timed-out operation ALWAYS replies `status="timeout"` with
/// EMPTY identities — a late success is discarded — so the reply builder's
/// invariant (non-complete ⇒ no identities) holds and the agent always gets a
/// well-formed `discover_reply` instead of a silently dropped one.
fn discovery_reply_state(
    result: &Result<Vec<DeviceIdentity>, String>,
    timed_out: bool,
) -> (&'static str, Option<&'static str>, Vec<DeviceIdentity>) {
    if timed_out {
        return ("timeout", Some("discovery timeout"), Vec::new());
    }
    match result {
        Ok(identities) => ("complete", None, identities.clone()),
        Err(e) if e == "discovery timeout" => ("timeout", Some("discovery timeout"), Vec::new()),
        Err(_) => ("error", Some("discovery failed"), Vec::new()),
    }
}

fn worker_open_is_current(
    current_generation: u64,
    current_desired: Option<&[PinnedSeizeMatch]>,
    generation: u64,
    desired: &[PinnedSeizeMatch],
) -> bool {
    current_generation == generation && current_desired == Some(desired)
}

fn transition_console_uid<Conn>(ctrl: &mut Control, slots: &SlotTable<Conn>, uid: u32) {
    if ctrl.console_uid == uid {
        return;
    }
    ctrl.console_uid = uid;
    ctrl.desired = None;
    ctrl.generation += 1;
    ctrl.agent_connected = uid != console::NO_CONSOLE && slots.is_connected(uid);
    ctrl.ready = false;
}

/// Select and retain the authoritative console connection. Callers must hold
/// the slots and control locks while invoking this function.
fn authoritative_console_connection<Conn: Copy>(
    slots: &SlotTable<Conn>,
    ctrl: &Control,
) -> Option<Conn> {
    if ctrl.console_uid == console::NO_CONSOLE {
        return None;
    }
    slots.conn_for_uid(ctrl.console_uid).copied()
}

fn exact_slot_connection<Conn: Copy + PartialEq>(
    slots: &SlotTable<Conn>,
    index: usize,
    generation: u64,
    current_generation: u64,
    callback_conn: Conn,
) -> Option<Conn> {
    if !generation_is_current(current_generation, generation) {
        return None;
    }
    let current = slots.conn_of(index).copied()?;
    (current == callback_conn).then_some(current)
}

// ──────────────────────────────────────────────────────────────────────────────
// Seize lifecycle — pure decision kernel (unit-tested)
// ──────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum SeizeOp {
    Nothing,
    /// (Re)open the seize with the currently desired match set. The worker
    /// releases any held manager first, so this doubles as "Refresh".
    Open,
    /// Release the seize now.
    Release,
}

/// Decide the lifecycle action for one tick.
///
/// * `configured` — the agent supplied a non-empty allowlisted set.
/// * `active` — a manager currently holds the seize.
/// * `stale` — desired ≠ what the worker applied (fresh `seize_set`/release).
/// * `ready` — the authenticated console agent has sent a fresh nonempty set.
pub fn seize_decision(configured: bool, active: bool, stale: bool, ready: bool) -> SeizeOp {
    if !configured {
        // clear via `release` RPC (or boot default): take effect immediately.
        return if active {
            SeizeOp::Release
        } else {
            SeizeOp::Nothing
        };
    }
    if !ready {
        return if active {
            SeizeOp::Release
        } else {
            SeizeOp::Nothing
        };
    }
    // Hold while fresh; reopen on a fresh set or changed set.
    if active && !stale {
        SeizeOp::Nothing
    } else {
        SeizeOp::Open
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// Server state
// ──────────────────────────────────────────────────────────────────────────────

struct Control {
    console_uid: u32,
    /// Last validated set from `seize_set` (None ⇒ default no-seize).
    desired: Option<Vec<PinnedSeizeMatch>>,
    /// Bumped by every seize_set / release so the worker reopens.
    generation: u64,
    /// Console-agent liveness (a connected slot whose uid == console uid).
    agent_connected: bool,
    /// Armed only by an accepted nonempty seize_set from the console agent.
    ready: bool,
}

struct DiscoveryOperation {
    slot: usize,
    requester_generation: u64,
    request_id: u64,
    discovery_id: u64,
    lease_id: u64,
    deadline: Instant,
    conn: usize,
    result: Receiver<Result<Vec<DeviceIdentity>, String>>,
}

struct DiscoveryRequest {
    selector: DiscoverySelector,
    result: mpsc::Sender<Result<Vec<DeviceIdentity>, String>>,
}

#[derive(Default)]
struct DiscoveryState {
    next_discovery_id: u64,
    next_lease_id: u64,
    operation: Option<DiscoveryOperation>,
    quarantined: bool,
}

impl Control {
    fn new() -> Self {
        Self {
            console_uid: console::NO_CONSOLE,
            desired: None,
            generation: 0,
            agent_connected: false,
            ready: false,
        }
    }
}

#[derive(Default)]
struct Counters {
    captured: AtomicU64,
    forwarded: AtomicU64,
    /// No connection for the current console user at forwarding time.
    dropped_no_console_agent: AtomicU64,
    rejected_low_uid: AtomicU64,
    /// New connection from an already-present uid (old cancelled).
    evictions: AtomicU64,
    /// seize_set / release refused to a non-console uid.
    policy_rejects: AtomicU64,
    send_errors: AtomicU64,
    dropped_malformed_reports: AtomicU64,
    seize_opens: AtomicU64,
    seize_failures: AtomicU64,
    next_seq: AtomicU64,
}

/// Mirror of the worker's seize state, published for the status RPC.
const SEIZE_OFF: u8 = 0;
const SEIZE_ACTIVE: u8 = 1;

#[allow(dead_code)]
struct SlotBlock {
    generation: u64,
    block: RcBlock<dyn Fn(xpc_ffi::xpc_object_t)>,
}
unsafe impl Send for SlotBlock {}
unsafe impl Sync for SlotBlock {}

pub fn parse_daemon_args<I>(args: I) -> Result<bool, String>
where
    I: IntoIterator<Item = String>,
{
    let mut enabled = false;
    for arg in args {
        if arg != "--allow-unsigned-development-agent" {
            return Err(format!("unknown argument: {arg}"));
        }
        if enabled {
            return Err("duplicate --allow-unsigned-development-agent".into());
        }
        enabled = true;
    }
    Ok(enabled)
}

pub struct Server {
    slots: Mutex<SlotTable<XpcConn>>,
    control: Mutex<Control>,
    counters: Counters,
    collector: Arc<RawCollectorCtx>,
    seize_state: Arc<AtomicU8>,
    /// The currently installed handler for each slot. Each block captures an
    /// immutable slot generation, so delayed callbacks cannot address a reuse.
    slot_blocks: Mutex<Vec<Option<SlotBlock>>>,
    slot_generations: Vec<AtomicU64>,
    discovery: Mutex<DiscoveryState>,
    discovery_tx: SyncSender<DiscoveryRequest>,
    discovery_worker_available: Arc<AtomicBool>,
}

static SERVER: OnceLock<Server> = OnceLock::new();
static ALLOW_UNSIGNED_DEVELOPMENT_AGENT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// Block address → slot index, built in `Server::new` before xpc_main starts
/// handing out connections.
impl Server {
    fn expire_pending(&self) {
        let expired = self
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .expire_pending(monotonic_millis());
        for expired in expired {
            self.clear_slot_block(expired.index, expired.generation);
            unsafe {
                xpc_ffi::xpc_connection_cancel(expired.conn.0);
                xpc_ffi::xpc_release(expired.conn.0);
            }
        }
    }

    fn maintenance_loop(&self) {
        loop {
            thread::sleep(Duration::from_millis(250));
            self.expire_pending();
            self.maintain_discovery();
        }
    }

    fn maintain_discovery(&self) {
        let mut state = self.discovery.lock().unwrap_or_else(|e| e.into_inner());
        let Some(op) = state.operation.as_ref() else {
            if state.quarantined && self.discovery_worker_available.load(Ordering::Acquire) {
                state.quarantined = false;
            }
            return;
        };
        let result = match op.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) if Instant::now() < op.deadline => None,
            Err(TryRecvError::Empty) => Some(Err("discovery timeout".into())),
            Err(TryRecvError::Disconnected) => Some(Err("discovery worker failed".into())),
        };
        let Some(result) = result else { return };
        let op = state.operation.take().unwrap();
        let timed_out = Instant::now() >= op.deadline;
        if timed_out {
            state.quarantined = true;
        }
        drop(state);
        // Timed-out ⇒ status "timeout" with empty identities (late success
        // discarded), so the builder never returns NULL and the agent always
        // receives a discover_reply.
        let (status, error, identities) = discovery_reply_state(&result, timed_out);
        let reply = frame::build_discovery_reply(
            op.request_id,
            op.discovery_id,
            op.lease_id,
            xpc_schema::MAX_DISCOVERY_TTL_NS,
            status,
            error,
            &identities,
        );
        self.discovery_worker_available
            .store(true, Ordering::Release);
        let valid = {
            let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            let ctrl = self.control.lock().unwrap_or_else(|e| e.into_inner());
            slots.established(op.slot)
                && slots.uid_of(op.slot) == Some(ctrl.console_uid)
                && slots.generation_of(op.slot) == Some(op.requester_generation)
                && slots
                    .established_conn_of(op.slot)
                    .is_some_and(|c| c.0 == op.conn as _)
                && console_authorized(slots.uid_of(op.slot), ctrl.console_uid)
        };
        let wire_valid =
            discovery_reply_is_valid(status, op.discovery_id, op.lease_id, &identities);
        if valid && wire_valid {
            unsafe { send_and_release(op.conn as _, reply) };
        } else {
            unsafe {
                xpc_ffi::xpc_release(op.conn as _);
                xpc_ffi::xpc_release(reply);
            }
        }
    }
    fn new() -> Self {
        let (discovery_tx, discovery_rx) = mpsc::sync_channel::<DiscoveryRequest>(1);
        let worker_available = Arc::new(AtomicBool::new(true));
        let worker_available_for_thread = Arc::clone(&worker_available);
        thread::spawn(move || {
            for request in discovery_rx {
                let result = crate::backend::macos::seize::discover(&request.selector)
                    .map_err(|e| e.to_string());
                let _ = request.result.send(result);
                worker_available_for_thread.store(true, Ordering::Release);
            }
        });
        Self {
            slots: Mutex::new(SlotTable::new(MAX_SLOTS, MIN_AGENT_UID)),
            control: Mutex::new(Control::new()),
            counters: Counters::default(),
            collector: Arc::new(RawCollectorCtx::new()),
            seize_state: Arc::new(AtomicU8::new(SEIZE_OFF)),
            slot_blocks: Mutex::new((0..MAX_SLOTS).map(|_| None).collect()),
            slot_generations: (0..MAX_SLOTS).map(|_| AtomicU64::new(0)).collect(),
            discovery: Mutex::new(DiscoveryState::default()),
            discovery_tx,
            discovery_worker_available: worker_available,
        }
    }

    fn console_uid(&self) -> u32 {
        self.control
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .console_uid
    }

    fn update_console_uid(&self, uid: u32) {
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let mut ctrl = self.control.lock().unwrap_or_else(|e| e.into_inner());
        let changed = ctrl.console_uid != uid;
        transition_console_uid(&mut ctrl, &slots, uid);
        drop(ctrl);
        drop(slots);
        if changed {
            self.collector.drain();
        }
    }

    // ── admission ────────────────────────────────────────────────────────────

    /// SAFETY: only ever invoked from the `main_event` trampoline. Slot
    /// mutations run under the slots mutex (libxpc may deliver events on
    /// arbitrary work queues — no queue-serialization is assumed; see the
    /// module docs). The connection reference xpc hands us is the slot's own:
    /// rejected/evicted paths drop it, accepted paths store it in the table
    /// (released later exactly once by disconnect/eviction).
    unsafe fn handle_new_connection(&self, conn: xpc_ffi::xpc_connection_t, allow_dev: bool) {
        if conn.is_null() {
            return;
        }
        // The listener delivers a borrowed handle; admission owns this retain.
        let euid = unsafe { xpc_ffi::xpc_connection_get_euid(conn) };
        let pid = unsafe { xpc_ffi::xpc_connection_get_pid(conn) };
        let mut audit = [0u32; 8];
        unsafe { xpc_ffi::xpc_connection_get_audit_token(conn, &mut audit) };
        // audit_token_t layout: effective uid is word 1 and pid is word 5.
        let audit_uid = audit[1];
        let audit_pid = audit[5] as i32;
        let path = peer_executable_path(pid);
        let admission_identity = path.as_deref().and_then(|p| {
            (euid >= MIN_AGENT_UID)
                .then(|| {
                    auth::validate_peer_admission(pid, euid, audit_pid, audit_uid, p, allow_dev)
                })
                .and_then(Result::ok)
        });
        let admitted = admission_identity.is_some();
        if !admitted {
            self.counters
                .rejected_low_uid
                .fetch_add((euid < MIN_AGENT_UID) as u64, Ordering::Relaxed);
            log_warn!(
                "daemon",
                "reject uid={euid} pid={pid}: peer identity/path not authorized"
            );
            unsafe { xpc_ffi::xpc_connection_cancel(conn) };
            return;
        }
        unsafe { xpc_ffi::xpc_retain(conn) };
        let (admit, generation) = {
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            let result = slots.admit_pending_identity_until(
                euid,
                XpcConn(conn),
                Some(monotonic_millis().saturating_add(HELLO_TIMEOUT_MS)),
                admission_identity,
            );
            match result {
                Ok(a) => {
                    self.slot_generations[a.index].store(a.generation, Ordering::Release);
                    let generation = a.generation;
                    (Ok(a), generation)
                }
                Err(e) => (Err(e), 0),
            }
        };
        match admit {
            Err(Admit::RejectedLowUid) => {
                self.counters
                    .rejected_low_uid
                    .fetch_add(1, Ordering::Relaxed);
                log_warn!("daemon", "reject uid={euid}: below {MIN_AGENT_UID}");
                unsafe {
                    xpc_ffi::xpc_connection_cancel(conn);
                    xpc_ffi::xpc_release(conn);
                }
            }
            Err(Admit::Full) => {
                log_warn!("daemon", "reject uid={euid}: slot table full (never evict)");
                unsafe {
                    xpc_ffi::xpc_connection_cancel(conn);
                    xpc_ffi::xpc_release(conn);
                }
            }
            Err(Admit::Accepted { .. }) => {
                // Impossible by construction (admit returns Ok on accept);
                // log-and-skip instead of panicking in a root daemon.
                log_warn!("daemon", "internal: admit returned Err(Accepted); rejecting");
                unsafe {
                    xpc_ffi::xpc_connection_cancel(conn);
                    xpc_ffi::xpc_release(conn);
                }
            }
            Ok(admission) => {
                let index = admission.index;
                if let Some(old) = admission.replaced_pending {
                    unsafe {
                        xpc_ffi::xpc_connection_cancel(old.0);
                        xpc_ffi::xpc_release(old.0);
                    }
                }
                let block = RcBlock::new(move |object: xpc_ffi::xpc_object_t| {
                    slot_event(index, generation, conn, object)
                });
                let block_ptr = RcBlock::as_ptr(&block)
                    as *const Block<dyn Fn(xpc_ffi::xpc_object_t)>
                    as *const _;
                self.slot_blocks.lock().unwrap_or_else(|e| e.into_inner())[index] =
                    Some(SlotBlock { generation, block });
                let pid = unsafe {
                    xpc_ffi::xpc_connection_set_event_handler(conn, block_ptr);
                    let pid = xpc_ffi::xpc_connection_get_pid(conn);
                    xpc_ffi::xpc_connection_resume(conn);
                    pid
                };
                log_info!(
                    "daemon",
                    "agent pending uid={euid} pid={pid} slot={index} generation={generation}"
                );
            }
        }
    }

    // ── per-slot events ──────────────────────────────────────────────────────

    unsafe fn handle_slot_event(
        &self,
        index: usize,
        generation: u64,
        conn: xpc_ffi::xpc_connection_t,
        object: xpc_ffi::xpc_object_t,
    ) {
        self.expire_pending();
        if !generation_is_current(
            self.slot_generations[index].load(Ordering::Acquire),
            generation,
        ) {
            return;
        }
        if object.is_null() {
            return;
        }
        let ty = unsafe { xpc_ffi::xpc_get_type(object) };
        if ty == unsafe { xpc_ffi::_xpc_type_error } {
            self.handle_disconnect(index, generation, conn);
            return;
        }
        if ty != unsafe { xpc_ffi::_xpc_type_dictionary } {
            return;
        }
        let message = match decode_message(object) {
            Ok(message) => message,
            Err(error) => {
                if let Some(id) = error.id {
                    self.reject_message(index, generation, conn, id, &error.message);
                }
                return;
            }
        };
        let kind = message.kind;
        match kind.as_str() {
            "hello" => self.on_hello(index, generation, conn, object, message.id),
            "status" => self.on_status(index, generation, conn, message.id),
            "seize_set" => self.on_seize_set(index, generation, conn, object, message.id),
            "release" => self.on_release(index, generation, conn, object, message.id),
            "discover" => self.on_discover(index, generation, conn, object, message.id),
            other => self.reject_message(
                index,
                generation,
                conn,
                message.id,
                &format!("unknown RPC type {other:?}"),
            ),
        }
    }

    fn on_discover(
        &self,
        index: usize,
        generation: u64,
        conn: xpc_ffi::xpc_connection_t,
        msg: xpc_ffi::xpc_object_t,
        id: u64,
    ) {
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let established =
            slots.established(index) && slots.conn_of(index).is_some_and(|c| c.0 == conn);
        let uid = slots.uid_of(index);
        let requester_generation = slots.generation_of(index);
        let ctrl = self.control.lock().unwrap_or_else(|e| e.into_inner());
        if !established || requester_generation != Some(generation) {
            drop(ctrl);
            drop(slots);
            return self.reject_message(index, generation, conn, id, "Hello required first");
        }
        if !console_authorized(uid, ctrl.console_uid) {
            drop(ctrl);
            drop(slots);
            return self.reject_message(index, generation, conn, id, "not console agent");
        }
        if self.seize_state.load(Ordering::Acquire) == SEIZE_ACTIVE || ctrl.ready {
            drop(ctrl);
            drop(slots);
            return self.reject_message(index, generation, conn, id, "stop engine first");
        }
        drop(ctrl);
        drop(slots);
        // Privileged RPC: re-validate the peer's executable identity (the
        // process could have exec'd another binary since hello).
        if let Err(e) = self.revalidate_peer_identity(index, generation, conn) {
            self.revoke_slot(index, generation, conn, Some(id), &e);
            return;
        }
        let selector = DiscoverySelector {
            vid: read_object_u64(msg, b"selector", b"vid").unwrap_or(0) as i32,
            pid: read_object_u64(msg, b"selector", b"pid").unwrap_or(0) as i32,
            usage_page: read_object_u64(msg, b"selector", b"usage_page").unwrap_or(0) as i32,
            usage: read_object_u64(msg, b"selector", b"usage").unwrap_or(0) as i32,
        };
        if let Err(e) = policy::validate_discovery_selector(&selector) {
            return self.reject_message(index, generation, conn, id, &e);
        }
        let mut state = self.discovery.lock().unwrap_or_else(|e| e.into_inner());
        if state.operation.is_some()
            || state.quarantined
            || !self
                .discovery_worker_available
                .compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            drop(state);
            return self.reject_message(
                index,
                generation,
                conn,
                id,
                "discovery busy or unavailable",
            );
        }
        // Log-and-skip instead of expect(): an exhausted id space must reject
        // the RPC, never panic the root daemon.
        let (Some(discovery_id), Some(lease_id)) = (
            state.next_discovery_id.checked_add(1),
            state.next_lease_id.checked_add(1),
        ) else {
            drop(state);
            return self.reject_message(index, generation, conn, id, "id space exhausted");
        };
        state.next_discovery_id = discovery_id;
        state.next_lease_id = lease_id;
        let (tx, rx) = mpsc::channel();
        if self
            .discovery_tx
            .try_send(DiscoveryRequest {
                selector,
                result: tx,
            })
            .is_err()
        {
            self.discovery_worker_available
                .store(true, Ordering::Release);
            drop(state);
            return self.reject_message(
                index,
                generation,
                conn,
                id,
                "discovery worker unavailable",
            );
        }
        unsafe { xpc_ffi::xpc_retain(conn) };
        state.operation = Some(DiscoveryOperation {
            slot: index,
            requester_generation: generation,
            request_id: id,
            discovery_id,
            lease_id,
            deadline: Instant::now() + DISCOVERY_TIMEOUT,
            conn: conn as usize,
            result: rx,
        });
    }

    /// Re-validate the peer's executable identity before a privileged RPC
    /// (seize_set / release / discover). Runs per RPC — not per report — so it
    /// stays cheap: one `proc_pidpath` plus the no-follow openat walk in
    /// [`auth`]. The expected identity is the one captured at admission/hello
    /// and stored in the slot; a peer that exec'd another binary fails here.
    fn revalidate_peer_identity(
        &self,
        index: usize,
        generation: u64,
        conn: xpc_ffi::xpc_connection_t,
    ) -> Result<(), String> {
        let expected = {
            let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            let live = slots.established(index)
                && slots.established_conn_of(index).is_some_and(|c| c.0 == conn)
                && generation_is_current(
                    self.slot_generations[index].load(Ordering::Acquire),
                    generation,
                );
            if !live {
                return Err("slot is not the established owner of this callback".into());
            }
            slots.established_identity_of(index).copied()
        };
        let Some(expected) = expected else {
            return Err("slot carries no admission identity".into());
        };
        let pid = unsafe { xpc_ffi::xpc_connection_get_pid(conn) };
        let euid = unsafe { xpc_ffi::xpc_connection_get_euid(conn) };
        let mut audit = [0u32; 8];
        unsafe { xpc_ffi::xpc_connection_get_audit_token(conn, &mut audit) };
        let path = peer_executable_path(pid)
            .ok_or_else(|| "cannot resolve peer executable path".to_string())?;
        auth::revalidate_peer_admission(
            expected,
            pid,
            euid,
            audit[5] as i32,
            audit[1],
            &path,
            ALLOW_UNSIGNED_DEVELOPMENT_AGENT.load(Ordering::Acquire),
        )
        .map(|_| ())
    }

    /// Reject the in-flight message and drop the slot: used when per-RPC
    /// identity re-validation fails (the peer exec'd another binary). The
    /// error reply goes out first (the slot still owns the connection), then
    /// the slot is removed exactly and its connection cancelled/released.
    fn revoke_slot(
        &self,
        index: usize,
        generation: u64,
        conn: xpc_ffi::xpc_connection_t,
        id: Option<u64>,
        error: &str,
    ) {
        if let Some(id) = id {
            self.reject_message(index, generation, conn, id, error);
        }
        let removed = {
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            let uid = slots.uid_of(index).unwrap_or(0);
            slots
                .remove_exact(index, uid, generation, &XpcConn(conn))
                .ok()
        };
        if let Some(stale) = removed {
            self.clear_slot_block(index, generation);
            log_warn!(
                "daemon",
                "slot {index} revoked, peer identity changed since admission: {error}"
            );
            unsafe {
                xpc_ffi::xpc_connection_cancel(stale.0);
                xpc_ffi::xpc_release(stale.0);
            }
            self.collector.drain();
            self.recompute_console_agent();
        }
    }

    fn reject_message(
        &self,
        index: usize,
        generation: u64,
        conn: xpc_ffi::xpc_connection_t,
        id: u64,
        error: &str,
    ) {
        let Some((conn, _)) = self.sender(index, generation, conn) else {
            return;
        };
        let reply = frame::build_reply("error", &[("id", id), ("ok", 0)], &[("error", error)]);
        unsafe { send_and_release(conn.0, reply) };
    }

    fn handle_disconnect(
        &self,
        index: usize,
        generation: u64,
        callback_conn: xpc_ffi::xpc_connection_t,
    ) {
        let gone = {
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            if !generation_is_current(
                self.slot_generations[index].load(Ordering::Acquire),
                generation,
            ) {
                return;
            }
            let Some(uid) = slots.uid_of(index) else {
                return;
            };
            let gone = slots
                .remove_exact(index, uid, generation, &XpcConn(callback_conn))
                .ok();
            if gone.is_none() {
                return;
            }
            self.clear_slot_block(index, generation);
            gone
        };
        if let Some(conn) = gone {
            log_info!("daemon", "slot {index} disconnected");
            unsafe {
                xpc_ffi::xpc_connection_cancel(conn.0);
                xpc_ffi::xpc_release(conn.0);
            }
        }
        self.collector.drain();
        self.recompute_console_agent();
    }

    fn clear_slot_block(&self, index: usize, generation: u64) {
        let mut blocks = self.slot_blocks.lock().unwrap_or_else(|e| e.into_inner());
        if blocks[index]
            .as_ref()
            .is_some_and(|block| block.generation == generation)
        {
            blocks[index] = None;
        }
    }

    /// Recompute console-agent liveness after any slot/console change.
    /// Lock order everywhere in this module is slots → control, never the
    /// reverse (the worker snapshots with control-only locks).
    fn recompute_console_agent(&self) {
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let mut ctrl = self.control.lock().unwrap_or_else(|e| e.into_inner());
        let connected =
            ctrl.console_uid != console::NO_CONSOLE && slots.is_connected(ctrl.console_uid);
        if ctrl.agent_connected != connected {
            ctrl.agent_connected = connected;
            if !connected {
                ctrl.ready = false;
            }
            log_info!(
                "daemon",
                "console agent {}",
                if connected { "connected" } else { "gone" }
            );
        }
    }

    // ── RPC handlers (event delivery; all state under mutexes) ──────────────

    /// Copy of the slot's connection + uid, with a temporary strong ref for
    /// exactly one reply (`send_and_release` consumes it). Without the
    /// refcount, a disconnect on another thread could free the handle between
    /// unlocking and sending.
    fn sender(
        &self,
        index: usize,
        generation: u64,
        callback_conn: xpc_ffi::xpc_connection_t,
    ) -> Option<(XpcConn, u32)> {
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let conn = exact_slot_connection(
            &slots,
            index,
            generation,
            self.slot_generations[index].load(Ordering::Acquire),
            XpcConn(callback_conn),
        )?;
        let uid = slots.uid_of(index)?;
        unsafe { xpc_ffi::xpc_retain(conn.0) };
        Some((conn, uid))
    }

    fn on_hello(
        &self,
        index: usize,
        generation: u64,
        conn: xpc_ffi::xpc_connection_t,
        _msg: xpc_ffi::xpc_object_t,
        id: u64,
    ) {
        let version = read_typed_str(_msg, b"proto", xpc_schema::MAX_PROTO).unwrap_or_default();
        if version != xpc_schema::PROTOCOL {
            self.reject_message(index, generation, conn, id, "invalid hello");
            return;
        }
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let uid = slots.uid_of(index).unwrap_or(0);
        let callback = XpcConn(conn);
        if slots.established_conn_of(index) == Some(&callback) {
            if generation_is_current(
                self.slot_generations[index].load(Ordering::Acquire),
                generation,
            ) {
                drop(slots);
                self.reject_message(index, generation, conn, id, "duplicate hello");
            }
            return;
        }
        if !slots.pending_owner_matches(index, uid, generation, &callback) {
            return;
        }
        let expected_identity = slots.pending_identity_of(index).copied();
        let actual_identity =
            peer_executable_path(unsafe { xpc_ffi::xpc_connection_get_pid(conn) }).and_then(
                |path| {
                    let pid = unsafe { xpc_ffi::xpc_connection_get_pid(conn) };
                    let euid = unsafe { xpc_ffi::xpc_connection_get_euid(conn) };
                    let mut audit = [0u32; 8];
                    unsafe { xpc_ffi::xpc_connection_get_audit_token(conn, &mut audit) };
                    auth::validate_peer_admission(
                        pid,
                        euid,
                        audit[5] as i32,
                        audit[1],
                        &path,
                        ALLOW_UNSIGNED_DEVELOPMENT_AGENT.load(Ordering::Acquire),
                    )
                    .ok()
                },
            );
        if expected_identity != actual_identity {
            if let Ok(stale) = slots.remove_exact(index, uid, generation, &callback) {
                drop(slots);
                unsafe {
                    xpc_ffi::xpc_connection_cancel(stale.0);
                    xpc_ffi::xpc_release(stale.0);
                }
            }
            return;
        }
        let old = match slots.promote_with_identity(
            index,
            uid,
            generation,
            &callback,
            actual_identity.as_ref(),
        ) {
            Ok(old) => old,
            Err(_) => return,
        };
        drop(slots);
        if let Some(old) = old {
            unsafe {
                xpc_ffi::xpc_connection_cancel(old.0);
                xpc_ffi::xpc_release(old.0);
            }
        }
        self.recompute_console_agent();
        let Some((conn, uid)) = self.sender(index, generation, conn) else {
            return;
        };
        let reply = frame::build_reply(
            "hello_reply",
            &[
                ("id", id),
                ("ok", 1),
                ("euid", uid as u64),
                ("console_uid", self.console_uid() as u64),
                (
                    "seize_active",
                    self.seize_state.load(Ordering::Relaxed) as u64,
                ),
            ],
            &[
                ("proto", xpc_schema::PROTOCOL),
                ("version", env!("APP_VERSION")),
            ],
        );
        unsafe { send_and_release(conn.0, reply) };
    }

    fn on_status(&self, index: usize, generation: u64, conn: xpc_ffi::xpc_connection_t, id: u64) {
        if !self
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .established(index)
        {
            return self.reject_message(index, generation, conn, id, "Hello required first");
        }
        let Some((conn, _)) = self.sender(index, generation, conn) else {
            return;
        };
        let c = &self.counters;
        let ctrl = self.control.lock().unwrap_or_else(|e| e.into_inner());
        let reply = frame::build_reply(
            "status_reply",
            &[
                ("id", id),
                ("ok", 1),
                ("console_uid", ctrl.console_uid as u64),
                ("agent_connected", ctrl.agent_connected as u64),
                (
                    "seize_state",
                    self.seize_state.load(Ordering::Relaxed) as u64,
                ),
                ("captured", c.captured.load(Ordering::Relaxed)),
                ("forwarded", c.forwarded.load(Ordering::Relaxed)),
                (
                    "dropped_no_console_agent",
                    c.dropped_no_console_agent.load(Ordering::Relaxed),
                ),
                ("raw_queue_lost", self.collector.lost_count()),
                (
                    "rejected_low_uid",
                    c.rejected_low_uid.load(Ordering::Relaxed),
                ),
                ("evictions", c.evictions.load(Ordering::Relaxed)),
                ("policy_rejects", c.policy_rejects.load(Ordering::Relaxed)),
                ("send_errors", c.send_errors.load(Ordering::Relaxed)),
                ("seize_opens", c.seize_opens.load(Ordering::Relaxed)),
                ("seize_failures", c.seize_failures.load(Ordering::Relaxed)),
                // Deprecated wire field retained for compatibility; grace is gone.
                ("grace_left_s", 0),
            ],
            &[],
        );
        drop(ctrl);
        unsafe { send_and_release(conn.0, reply) };
    }

    fn on_seize_set(
        &self,
        index: usize,
        generation: u64,
        conn: xpc_ffi::xpc_connection_t,
        _msg: xpc_ffi::xpc_object_t,
        id: u64,
    ) {
        if !self
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .established(index)
        {
            return self.reject_message(index, generation, conn, id, "Hello required first");
        }
        // Privileged RPC: re-validate the peer's executable identity first.
        if let Err(e) = self.revalidate_peer_identity(index, generation, conn) {
            self.revoke_slot(index, generation, conn, Some(id), &e);
            return;
        }
        // Bounded at the FFI boundary: the config string is length-checked via
        // xpc_string_get_length BEFORE it is copied into a Rust String.
        let outcome = match read_typed_str(_msg, b"config", xpc_schema::MAX_SEIZE_CONFIG) {
            None => Err("missing, mistyped, or oversized 'config' string".to_string()),
            // Empty sets are rejected by policy; the agent stops the seize via
            // the dedicated `release` RPC to keep intents unambiguous.
            Some(cfg) => policy::validate_seize_config(&cfg),
        };
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let Some(current) = slots.conn_of(index).copied() else {
            return;
        };
        if current.0 != conn {
            return;
        }
        unsafe { xpc_ffi::xpc_retain(conn) };
        let mut ctrl = self.control.lock().unwrap_or_else(|e| e.into_inner());
        let reply = if !generation_is_current(
            self.slot_generations[index].load(Ordering::Acquire),
            generation,
        ) {
            frame::build_reply(
                "seize_set_reply",
                &[("id", id), ("ok", 0)],
                &[("error", "stale generation")],
            )
        } else if !console_authorized(slots.uid_of(index), ctrl.console_uid) {
            self.counters.policy_rejects.fetch_add(1, Ordering::Relaxed);
            frame::build_reply(
                "seize_set_reply",
                &[("id", id), ("ok", 0)],
                &[("error", "not console agent")],
            )
        } else {
            match outcome {
                Ok(ms) => {
                    let count = ms.len() as u64;
                    ctrl.desired = Some(ms);
                    ctrl.ready = true;
                    ctrl.generation += 1;
                    log_info!("daemon", "seize set accepted ({count} matches)");
                    frame::build_reply(
                        "seize_set_reply",
                        &[("id", id), ("ok", 1), ("matches", count)],
                        &[],
                    )
                }
                Err(e) => frame::build_reply(
                    "seize_set_reply",
                    &[("id", id), ("ok", 0)],
                    &[("error", &e)],
                ),
            }
        };
        drop(ctrl);
        drop(slots);
        unsafe { send_and_release(current.0, reply) };
    }

    fn on_release(
        &self,
        index: usize,
        generation: u64,
        conn: xpc_ffi::xpc_connection_t,
        _msg: xpc_ffi::xpc_object_t,
        id: u64,
    ) {
        if !self
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .established(index)
        {
            return self.reject_message(index, generation, conn, id, "Hello required first");
        }
        // Privileged RPC: re-validate the peer's executable identity first.
        if let Err(e) = self.revalidate_peer_identity(index, generation, conn) {
            self.revoke_slot(index, generation, conn, Some(id), &e);
            return;
        }
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let Some(current) = slots.conn_of(index).copied() else {
            return;
        };
        if current.0 != conn {
            return;
        }
        unsafe { xpc_ffi::xpc_retain(conn) };
        if !generation_is_current(
            self.slot_generations[index].load(Ordering::Acquire),
            generation,
        ) {
            let reply = frame::build_reply(
                "release_reply",
                &[("id", id), ("ok", 0)],
                &[("error", "stale generation")],
            );
            drop(slots);
            unsafe { send_and_release(current.0, reply) };
            return;
        }
        let mut ctrl = self.control.lock().unwrap_or_else(|e| e.into_inner());
        let reply = if !console_authorized(slots.uid_of(index), ctrl.console_uid) {
            self.counters.policy_rejects.fetch_add(1, Ordering::Relaxed);
            frame::build_reply(
                "release_reply",
                &[("id", id), ("ok", 0)],
                &[("error", "not console agent")],
            )
        } else {
            ctrl.desired = None;
            ctrl.ready = false;
            ctrl.generation += 1;
            self.collector.drain();
            log_info!("daemon", "release requested — seize cleared");
            frame::build_reply("release_reply", &[("id", id), ("ok", 1)], &[])
        };
        drop(ctrl);
        drop(slots);
        unsafe { send_and_release(current.0, reply) };
    }

    // ── seize / forwarding worker ───────────────────────────────────────────

    fn seize_loop(&self) {
        // The IOKitManager is confined to this thread: seize() schedules on
        // this run loop and release() unschedules from it (seize.rs contract).
        let mut mgr = IOKitManager::new();
        // u64::MAX ⇒ nothing applied yet (generation restarts at 1 per set).
        let mut applied_generation = u64::MAX;
        let mut last_failure: Option<Instant> = None;
        loop {
            // The console uid can change under us (fast user switching);
            // fold that edge in here too — recompute is idempotent.
            self.recompute_console_agent();

            let (desired_opt, generation, ready) = {
                let ctrl = self.control.lock().unwrap_or_else(|e| e.into_inner());
                (ctrl.desired.clone(), ctrl.generation, ctrl.ready)
            };
            let configured = desired_opt.is_some();
            let active = self.seize_state.load(Ordering::Relaxed) == SEIZE_ACTIVE;
            let stale = applied_generation != generation;
            let op = seize_decision(configured, active, stale, ready);

            let throttled = last_failure
                .map(|t| t.elapsed() < RETRY_BACKOFF)
                .unwrap_or(false);
            if op != SeizeOp::Nothing && !throttled {
                match op {
                    SeizeOp::Open => {
                        // Idempotent close-first: doubles as Refresh and
                        // guarantees no zombie manager on a failed reopen.
                        mgr.release();
                        let ms = desired_opt.clone().unwrap_or_default();
                        match mgr.seize_pinned_with_raw(&ms, self.collector.clone()) {
                            Ok(()) => {
                                let current = {
                                    let ctrl =
                                        self.control.lock().unwrap_or_else(|e| e.into_inner());
                                    worker_open_is_current(
                                        ctrl.generation,
                                        ctrl.desired.as_deref(),
                                        generation,
                                        &ms,
                                    )
                                };
                                if current {
                                    self.seize_state.store(SEIZE_ACTIVE, Ordering::Relaxed);
                                    self.counters.seize_opens.fetch_add(1, Ordering::Relaxed);
                                    applied_generation = generation;
                                    log_info!(
                                        "daemon",
                                        "seize OPENED ({} match dicts, gen {generation})",
                                        ms.len()
                                    );
                                } else {
                                    mgr.release();
                                    self.seize_state.store(SEIZE_OFF, Ordering::Relaxed);
                                }
                            }
                            Err(e) => {
                                self.seize_state.store(SEIZE_OFF, Ordering::Relaxed);
                                self.counters.seize_failures.fetch_add(1, Ordering::Relaxed);
                                last_failure = Some(Instant::now());
                                log_error!("daemon", "seize OPEN failed: {e}");
                            }
                        }
                    }
                    SeizeOp::Release => {
                        mgr.release();
                        self.seize_state.store(SEIZE_OFF, Ordering::Relaxed);
                    }
                    SeizeOp::Nothing => {
                        // The outer guard already filtered Nothing; skip
                        // defensively instead of panicking in the root daemon.
                    }
                }
            }

            if self.seize_state.load(Ordering::Relaxed) == SEIZE_ACTIVE {
                // Pump the run loop the manager is scheduled on so the HID
                // callbacks fire, then forward whatever was collected.
                let _ = mgr.run_once(PUMP_MS as u32);
            } else {
                thread::sleep(Duration::from_millis(PUMP_MS));
            }
            self.drain_and_forward();
        }
    }

    /// Send every queued report to the console user's connection (else drop
    /// and count). Reports are forwarded even when no seize is active — a
    /// just-released manager may still have delivered callbacks during the
    /// close; the queue is the single choke point. Each send takes the
    /// temporary connection ref under the slots lock and hands it to
    /// `send_and_release` (see the ownership note in `sender()`).
    fn drain_and_forward(&self) {
        if self.seize_state.load(Ordering::Acquire) != SEIZE_ACTIVE {
            self.collector.drain();
            return;
        }
        let batch = self.collector.drain();
        for raw in batch {
            self.counters.captured.fetch_add(1, Ordering::Relaxed);
            let conn = {
                // Keep both locks through the authoritative UID lookup and
                // retain. This makes a console switch and routing decision a
                // single serialized operation.
                let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
                let ctrl = self.control.lock().unwrap_or_else(|e| e.into_inner());
                let conn = authoritative_console_connection(&slots, &ctrl);
                if let Some(conn) = conn {
                    unsafe { xpc_ffi::xpc_retain(conn.0) };
                }
                conn
            };
            let Some(conn) = conn else {
                self.counters
                    .dropped_no_console_agent
                    .fetch_add(1, Ordering::Relaxed);
                continue;
            };
            let seq = self.counters.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
            let frame = match RawReportFrame::try_from_raw(&raw, seq) {
                Ok(frame) => frame,
                Err(error) => {
                    self.counters
                        .dropped_malformed_reports
                        .fetch_add(1, Ordering::Relaxed);
                    log_warn!("daemon", "dropping malformed raw report: {error}");
                    unsafe { xpc_ffi::xpc_release(conn.0) };
                    continue;
                }
            };
            let dict = frame.to_xpc();
            if dict.is_null() {
                self.counters.send_errors.fetch_add(1, Ordering::Relaxed);
                unsafe { xpc_ffi::xpc_release(conn.0) };
                continue;
            }
            unsafe { send_and_release(conn.0, dict) };
            self.counters.forwarded.fetch_add(1, Ordering::Relaxed);
        }
    }
}

// ── dictionary/type helpers ──────────────────────────────────────────────────

struct DecodedMessage {
    kind: String,
    id: u64,
}

fn read_object_u64(dict: xpc_ffi::xpc_object_t, outer: &[u8], key: &[u8]) -> Option<u64> {
    let outer = CString::new(outer).ok()?;
    let object = unsafe { xpc_ffi::xpc_dictionary_get_value(dict, outer.as_ptr()) };
    if object.is_null()
        || unsafe { xpc_ffi::xpc_get_type(object) } != unsafe { xpc_ffi::_xpc_type_dictionary }
    {
        return None;
    }
    read_required_u64(object, key)
}

struct DecodeError {
    id: Option<u64>,
    message: String,
}

#[cfg(test)]
fn type_is_error(object_type: xpc_ffi::xpc_type_t) -> bool {
    object_type == unsafe { xpc_ffi::_xpc_type_error }
}

fn decode_message(object: xpc_ffi::xpc_object_t) -> Result<DecodedMessage, DecodeError> {
    let kind = read_typed_str(object, b"type", xpc_schema::MAX_TYPE).ok_or_else(|| DecodeError {
        id: None,
        message: "missing or invalid type".into(),
    })?;
    let id = read_required_u64(object, b"id")
        .filter(|id| *id != 0)
        .ok_or_else(|| DecodeError {
            id: None,
            message: "id must be a nonzero uint64".into(),
        })?;
    if !dictionary_keys_allowed(object, kind.as_str()) {
        return Err(DecodeError {
            id: Some(id),
            message: "unknown or extra request field".into(),
        });
    }
    if !matches!(
        kind.as_str(),
        xpc_schema::TYPE_HELLO
            | xpc_schema::TYPE_STATUS
            | xpc_schema::TYPE_SEIZE_SET
            | xpc_schema::TYPE_RELEASE
            | xpc_schema::TYPE_DISCOVER
    ) {
        return Err(DecodeError {
            id: Some(id),
            message: "unknown RPC type".into(),
        });
    }
    let value = match kind.as_str() {
        xpc_schema::TYPE_HELLO => serde_json::json!({
            "type": kind,
            "id": id,
            "proto": read_typed_str(object, b"proto", xpc_schema::MAX_PROTO).ok_or_else(|| DecodeError {
                id: Some(id),
                message: "invalid proto".into(),
            })?,
        }),
        xpc_schema::TYPE_SEIZE_SET => serde_json::json!({
            "type": kind,
            "id": id,
            // Bounded before allocation at the FFI boundary (see read_typed_str).
            "config": read_typed_str(object, b"config", xpc_schema::MAX_SEIZE_CONFIG)
                .ok_or_else(|| DecodeError {
                    id: Some(id),
                    message: "invalid or oversized config".into(),
                })?,
        }),
        xpc_schema::TYPE_DISCOVER => serde_json::json!({
            "type": kind,
            "id": id,
            "selector": {
                "vid": read_object_u64(object, b"selector", b"vid").ok_or_else(|| DecodeError { id: Some(id), message: "invalid selector".into() })?,
                "pid": read_object_u64(object, b"selector", b"pid").ok_or_else(|| DecodeError { id: Some(id), message: "invalid selector".into() })?,
                "usage_page": read_object_u64(object, b"selector", b"usage_page").ok_or_else(|| DecodeError { id: Some(id), message: "invalid selector".into() })?,
                "usage": read_object_u64(object, b"selector", b"usage").ok_or_else(|| DecodeError { id: Some(id), message: "invalid selector".into() })?,
            }
        }),
        _ => serde_json::json!({"type": kind, "id": id}),
    };
    xpc_schema::validate(&value).map_err(|e| DecodeError {
        id: Some(id),
        message: format!("malformed request: {e:?}"),
    })?;
    Ok(DecodedMessage { kind, id })
}

fn dictionary_keys_allowed(dict: xpc_ffi::xpc_object_t, kind: &str) -> bool {
    let allowed: &[&[u8]] = match kind {
        xpc_schema::TYPE_HELLO => &[b"type", b"id", b"proto"],
        xpc_schema::TYPE_SEIZE_SET => &[b"type", b"id", b"config"],
        xpc_schema::TYPE_STATUS | xpc_schema::TYPE_RELEASE => &[b"type", b"id"],
        xpc_schema::TYPE_DISCOVER => &[b"type", b"id", b"selector"],
        _ => &[b"type", b"id"],
    };
    let keys = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let captured = Arc::clone(&keys);
    let callback: RcBlock<dyn Fn(*const i8, xpc_ffi::xpc_object_t) -> u8> =
        RcBlock::new(move |key: *const i8, _value: xpc_ffi::xpc_object_t| -> u8 {
            if !key.is_null() {
                captured.lock().unwrap_or_else(|e| e.into_inner()).push(
                    unsafe { CStr::from_ptr(key as *const c_char) }
                        .to_bytes()
                        .to_vec(),
                );
            }
            1
        });
    let applied =
        unsafe { xpc_ffi::xpc_dictionary_apply(dict, RcBlock::as_ptr(&callback) as *const _) };
    applied
        && keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .all(|key| allowed.iter().any(|candidate| *candidate == key.as_slice()))
}

fn read_str(dict: xpc_ffi::xpc_object_t, key: &[u8]) -> Option<String> {
    let k = CString::new(key).ok()?;
    let value = unsafe { xpc_ffi::xpc_dictionary_get_value(dict, k.as_ptr()) };
    if value.is_null()
        || unsafe { xpc_ffi::xpc_get_type(value) } != unsafe { xpc_ffi::_xpc_type_string }
    {
        return None;
    }
    let p = unsafe { xpc_ffi::xpc_dictionary_get_string(dict, k.as_ptr()) };
    if p.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(p) }
        .to_str()
        .ok()
        .map(|s| s.to_string())
}

fn read_required_u64(dict: xpc_ffi::xpc_object_t, key: &[u8]) -> Option<u64> {
    let Ok(k) = CString::new(key) else {
        return None;
    };
    let value = unsafe { xpc_ffi::xpc_dictionary_get_value(dict, k.as_ptr()) };
    if value.is_null()
        || unsafe { xpc_ffi::xpc_get_type(value) } != unsafe { xpc_ffi::_xpc_type_uint64 }
    {
        return None;
    }
    Some(unsafe { xpc_ffi::xpc_dictionary_get_uint64(dict, k.as_ptr()) })
}

/// Pure bound check, in the same unit as `xpc_string_get_length` (bytes, NUL
/// excluded): a string longer than `max_len` is rejected before allocation.
fn string_len_within_bound(len: usize, max_len: usize) -> bool {
    len <= max_len
}

/// Type-strict string read with the length bound applied at the FFI boundary:
/// `xpc_string_get_length` is checked BEFORE the bytes are copied into a Rust
/// String, so an oversized value never reaches an allocation (it reads as
/// `None`, i.e. "invalid").
fn read_typed_str(dict: xpc_ffi::xpc_object_t, key: &[u8], max_len: usize) -> Option<String> {
    let k = CString::new(key).ok()?;
    let value = unsafe { xpc_ffi::xpc_dictionary_get_value(dict, k.as_ptr()) };
    if value.is_null()
        || unsafe { xpc_ffi::xpc_get_type(value) } != unsafe { xpc_ffi::_xpc_type_string }
    {
        return None;
    }
    let len = unsafe { xpc_ffi::xpc_string_get_length(value) };
    if !string_len_within_bound(len, max_len) {
        return None;
    }
    read_str(dict, key)
}

fn monotonic_millis() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

#[cfg(target_os = "macos")]
fn peer_executable_path(pid: i32) -> Option<std::path::PathBuf> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let len = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr() as *mut _, buf.len() as u32) };
    (len > 0).then(|| {
        buf.truncate(len as usize);
        std::path::PathBuf::from(String::from_utf8_lossy(&buf).into_owned())
    })
}

#[cfg(not(target_os = "macos"))]
fn peer_executable_path(_: i32) -> Option<std::path::PathBuf> {
    None
}

/// Send `reply` then drop the caller's temporary refs on BOTH objects
/// (connection — retained by `sender()`/the worker — and reply dict).
unsafe fn send_and_release(conn: xpc_ffi::xpc_connection_t, reply: xpc_ffi::xpc_object_t) {
    unsafe {
        if !reply.is_null() {
            xpc_ffi::xpc_connection_send_message(conn, reply);
            xpc_ffi::xpc_release(reply);
        }
        xpc_ffi::xpc_release(conn);
    }
}

// ── block trampolines ────────────────────────────────────────────────────────

fn main_event(object: xpc_ffi::xpc_object_t) {
    // xpc_main hands every inbound Mach connection to this handler.
    let Some(s) = SERVER.get() else { return };
    unsafe {
        s.handle_new_connection(
            object,
            ALLOW_UNSIGNED_DEVELOPMENT_AGENT.load(Ordering::Acquire),
        )
    };
}

unsafe extern "C" fn main_event_ffi(object: xpc_ffi::xpc_connection_t) {
    main_event(object);
}

fn slot_event(
    index: usize,
    generation: u64,
    conn: xpc_ffi::xpc_connection_t,
    object: xpc_ffi::xpc_object_t,
) {
    let Some(s) = SERVER.get() else { return };
    unsafe { s.handle_slot_event(index, generation, conn, object) };
}

// ──────────────────────────────────────────────────────────────────────────────
// Entry point
// ──────────────────────────────────────────────────────────────────────────────

fn init_logging() {
    let level = if std::env::var("OVERRIDE_HUB_DAEMON_DEBUG").is_ok() {
        logging::LogLevel::Debug
    } else {
        logging::LogLevel::Info
    };
    // Root-owned log dir; the launchd plist points stdout/stderr there too.
    if let Err(e) = logging::init(level, std::path::PathBuf::from("/var/log/override-hub")) {
        eprintln!("[daemon] logging init failed: {e}");
    }
}

/// Run the daemon: start the console poller + seize/forward worker, then hand
/// control to `xpc_main` (which never returns).
pub fn run(allow_unsigned_development_agent: bool) {
    init_logging();
    ALLOW_UNSIGNED_DEVELOPMENT_AGENT.store(allow_unsigned_development_agent, Ordering::Release);
    SERVER.get_or_init(Server::new);

    // Console poller for the whole process lifetime — the returned handle is
    // intentionally not joined.
    thread::spawn({
        move || {
            let handle = console::spawn_console_poller(move |uid| {
                if let Some(server) = SERVER.get() {
                    server.update_console_uid(uid);
                }
            });
            // Detached on purpose: run until process exit.
            let _ = handle;
        }
    });
    thread::spawn(|| {
        if let Some(s) = SERVER.get() {
            s.seize_loop();
        }
    });
    thread::spawn(|| {
        if let Some(s) = SERVER.get() {
            s.maintenance_loop();
        }
    });

    let euid = unsafe { libc::geteuid() };
    log_info!(
        "daemon",
        "startup pid={} euid={euid} service={MACH_SERVICE_NAME} (default: no seize until agent seize_set)",
        std::process::id()
    );

    // xpc_main resolves the Mach service name from the launchd plist
    // (MachServices); with the handler it never returns.
    unsafe { xpc_ffi::xpc_main(main_event_ffi) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_slots(entries: &[(u32, u32)]) -> SlotTable<u32> {
        let mut slots = SlotTable::new(entries.len().max(2), MIN_AGENT_UID);
        for &(uid, conn) in entries {
            assert!(matches!(slots.admit(uid, conn), Admit::Accepted { .. }));
        }
        slots
    }

    fn test_control(uid: u32, desired: Option<Vec<PinnedSeizeMatch>>) -> Control {
        Control {
            console_uid: uid,
            desired,
            generation: 7,
            agent_connected: true,
            ready: true,
        }
    }

    #[test]
    fn boot_without_agent_never_seizes() {
        // Default config (nothing sent yet), even with a connected agent:
        // no seize until seize_set.
        assert_eq!(seize_decision(false, false, false, true), SeizeOp::Nothing);
        assert_eq!(seize_decision(false, false, false, false), SeizeOp::Nothing);
    }

    #[test]
    fn opens_on_agent_connected_with_config_and_reopens_when_stale() {
        assert_eq!(seize_decision(true, false, true, true), SeizeOp::Open);
        assert_eq!(
            seize_decision(true, true, true, true),
            SeizeOp::Open // fresh seize_set while active → release+reopen
        );
    }

    #[test]
    fn steady_state_holds_without_churn() {
        assert_eq!(seize_decision(true, true, false, true), SeizeOp::Nothing);
    }

    #[test]
    fn disconnect_while_active_releases_immediately_and_retains_desired() {
        assert_eq!(seize_decision(true, true, false, false), SeizeOp::Release);
        assert_eq!(seize_decision(true, false, false, false), SeizeOp::Nothing);
    }

    #[test]
    fn release_rpc_takes_effect_immediately() {
        assert_eq!(seize_decision(false, true, false, false), SeizeOp::Release);
    }

    #[test]
    fn hello_only_reconnect_cannot_reopen_but_fresh_set_can() {
        assert_eq!(seize_decision(true, false, false, false), SeizeOp::Nothing);
        assert_eq!(seize_decision(true, false, true, true), SeizeOp::Open);
    }

    #[test]
    fn configured_but_agent_never_connected_does_not_seize() {
        assert_eq!(seize_decision(true, false, false, false), SeizeOp::Nothing);
    }

    #[test]
    fn mach_service_name_and_constants_follow_ratified_values() {
        assert_eq!(
            MACH_SERVICE_NAME,
            "com.gabrielebaldassarre.override-hub.daemon"
        );
        assert_eq!(MIN_AGENT_UID, 500);
    }

    #[test]
    fn daemon_flag_is_exact_default_off_and_not_repeatable() {
        assert_eq!(parse_daemon_args(Vec::<String>::new()), Ok(false));
        assert_eq!(
            parse_daemon_args(vec!["--allow-unsigned-development-agent".into()]),
            Ok(true)
        );
        assert!(parse_daemon_args(vec!["--allow-unsigned-development-agent".into(); 2]).is_err());
        assert!(parse_daemon_args(vec!["--allow-unsigned-development-agent=1".into()]).is_err());
        assert!(parse_daemon_args(vec!["--debug".into()]).is_err());
    }

    #[test]
    fn stale_events_and_disconnects_do_not_match_replaced_generation() {
        assert!(!generation_is_current(2, 1));
        assert!(generation_is_current(2, 2));
        assert!(!generation_is_current(3, 2));
    }

    #[test]
    fn status_from_replaced_or_disconnected_generation_has_no_send_target() {
        let mut slots = test_slots(&[(501, 20)]);

        assert_eq!(
            exact_slot_connection(&slots, 0, 1, 2, 10),
            None,
            "replaced generation must not retain the stale callback connection"
        );

        assert_eq!(slots.remove(0), Some(20));
        assert_eq!(
            exact_slot_connection(&slots, 0, 2, 2, 20),
            None,
            "disconnected slot must not send a status reply"
        );

        assert!(matches!(
            slots.admit(501, 30),
            Admit::Accepted {
                index: 0,
                replaced: None
            }
        ));
        assert_eq!(exact_slot_connection(&slots, 0, 3, 3, 30), Some(30));
    }

    #[test]
    fn console_authorization_requires_the_current_console_uid() {
        assert!(console_authorized(Some(501), 501));
        assert!(!console_authorized(Some(500), 501));
        assert!(!console_authorized(None, 501));
        assert!(!console_authorized(Some(501), console::NO_CONSOLE));
    }

    #[test]
    fn console_transition_clears_desired_and_increments_generation() {
        let slots = test_slots(&[(501, 1)]);
        let mut ctrl = test_control(501, Some(Vec::new()));
        transition_console_uid(&mut ctrl, &slots, 502);
        assert_eq!(ctrl.console_uid, 502);
        assert_eq!(ctrl.desired, None);
        assert_eq!(ctrl.generation, 8);
        assert!(!ctrl.agent_connected);
    }

    #[test]
    fn old_user_is_rejected_and_new_user_is_accepted_after_switch() {
        let slots = test_slots(&[(501, 1), (502, 2)]);
        let mut ctrl = test_control(501, None);
        assert!(console_authorized(slots.uid_of(0), ctrl.console_uid));
        transition_console_uid(&mut ctrl, &slots, 502);
        assert!(!console_authorized(slots.uid_of(0), ctrl.console_uid));
        assert!(console_authorized(slots.uid_of(1), ctrl.console_uid));
    }

    #[test]
    fn transition_to_no_console_clears_desired() {
        let slots = test_slots(&[(501, 1)]);
        let mut ctrl = test_control(501, Some(Vec::new()));
        transition_console_uid(&mut ctrl, &slots, console::NO_CONSOLE);
        assert_eq!(ctrl.desired, None);
        assert!(!ctrl.agent_connected);
        assert_eq!(ctrl.generation, 8);
    }

    #[test]
    fn connected_to_connected_switch_clears_desired() {
        let slots = test_slots(&[(501, 1), (502, 2)]);
        let mut ctrl = test_control(501, Some(Vec::new()));
        transition_console_uid(&mut ctrl, &slots, 502);
        assert_eq!(ctrl.desired, None);
        assert!(ctrl.agent_connected);
        assert_eq!(ctrl.generation, 8);
    }

    #[test]
    fn release_interleavings_across_switch_leave_only_current_intent() {
        let slots = test_slots(&[(501, 1), (502, 2)]);
        let mut ctrl = test_control(501, Some(Vec::new()));
        transition_console_uid(&mut ctrl, &slots, 502);
        assert!(!console_authorized(Some(501), ctrl.console_uid));
        assert!(console_authorized(Some(502), ctrl.console_uid));
        ctrl.desired = Some(Vec::new());
        ctrl.generation += 1;
        transition_console_uid(&mut ctrl, &slots, 501);
        assert_eq!(ctrl.desired, None);
        assert!(console_authorized(Some(501), ctrl.console_uid));
    }

    #[test]
    fn stale_worker_open_post_validation_demands_rollback() {
        let desired = Vec::new();
        assert!(!worker_open_is_current(8, None, 7, &desired));
        assert!(!worker_open_is_current(8, Some(&[]), 7, &desired));
        assert!(worker_open_is_current(7, Some(&[]), 7, &desired));
    }

    #[test]
    fn forwarding_selection_is_authoritative_and_changes_atomically() {
        let slots = test_slots(&[(501, 11), (502, 22)]);
        let mut ctrl = test_control(501, None);
        assert_eq!(authoritative_console_connection(&slots, &ctrl), Some(11));
        transition_console_uid(&mut ctrl, &slots, 502);
        assert_eq!(authoritative_console_connection(&slots, &ctrl), Some(22));
        transition_console_uid(&mut ctrl, &slots, console::NO_CONSOLE);
        assert_eq!(authoritative_console_connection(&slots, &ctrl), None);
    }

    /// The inbound-message readers run against plain in-process dictionaries
    /// (no connection needed): string-or-none semantics of `read_str` and the
    /// error-type sniff of `type_is_error` guard every RPC handler. The dict is
    /// built here with proper NUL-terminated CString keys — as do the daemon's
    /// reply builders (`frame::build_reply` / `RawReportFrame::to_xpc`), which
    /// fixed the earlier raw-&str-pointer contract violation.
    #[cfg(target_os = "macos")]
    #[test]
    fn dictionary_helpers_read_strings_and_detect_types() {
        let dict = unsafe { xpc_ffi::xpc_dictionary_create(std::ptr::null(), std::ptr::null(), 0) };
        assert!(!dict.is_null());
        unsafe {
            let vk = CString::new("version").unwrap();
            let vv = CString::new("9.9.9").unwrap();
            let pk = CString::new("proto").unwrap();
            xpc_ffi::xpc_dictionary_set_string(dict, vk.as_ptr(), vv.as_ptr());
            xpc_ffi::xpc_dictionary_set_uint64(dict, pk.as_ptr(), 1);
            assert_eq!(read_str(dict, b"version").as_deref(), Some("9.9.9"));
            // Missing key → None (get_string returns NULL).
            assert_eq!(read_str(dict, b"absent"), None);
            // Wrong type (uint64 read as string) → NULL → None: type-strict
            // reads never return garbage.
            assert_eq!(read_str(dict, b"proto"), None);
            // A dictionary is not the XPC error type; this is what every
            // slot event handler checks first.
            assert!(!type_is_error(xpc_ffi::xpc_get_type(dict)));
            xpc_ffi::xpc_release(dict);
        }
    }

    #[test]
    fn string_bound_is_inclusive_of_the_max() {
        assert!(string_len_within_bound(0, xpc_schema::MAX_SEIZE_CONFIG));
        assert!(string_len_within_bound(
            xpc_schema::MAX_SEIZE_CONFIG,
            xpc_schema::MAX_SEIZE_CONFIG
        ));
        assert!(!string_len_within_bound(
            xpc_schema::MAX_SEIZE_CONFIG + 1,
            xpc_schema::MAX_SEIZE_CONFIG
        ));
    }

    /// Oversized inbound strings are rejected at the FFI boundary — before the
    /// copy into a Rust String — by checking xpc_string_get_length first.
    #[cfg(target_os = "macos")]
    #[test]
    fn read_typed_str_bounds_the_string_before_copying() {
        let dict = unsafe { xpc_ffi::xpc_dictionary_create(std::ptr::null(), std::ptr::null(), 0) };
        assert!(!dict.is_null());
        unsafe {
            let key = CString::new("config").unwrap();
            let at_max = "x".repeat(xpc_schema::MAX_SEIZE_CONFIG);
            let over_max = "x".repeat(xpc_schema::MAX_SEIZE_CONFIG + 1);
            let at_max_c = CString::new(at_max).unwrap();
            let over_max_c = CString::new(over_max).unwrap();
            let s_ok = xpc_ffi::xpc_string_create(at_max_c.as_ptr());
            let s_big = xpc_ffi::xpc_string_create(over_max_c.as_ptr());
            assert!(!s_ok.is_null() && !s_big.is_null());
            // xpc_string_get_length: bytes without the NUL.
            assert_eq!(xpc_ffi::xpc_string_get_length(s_ok), xpc_schema::MAX_SEIZE_CONFIG);
            assert_eq!(
                xpc_ffi::xpc_string_get_length(s_big),
                xpc_schema::MAX_SEIZE_CONFIG + 1
            );
            xpc_ffi::xpc_dictionary_set_value(dict, key.as_ptr(), s_ok);
            assert_eq!(
                read_typed_str(dict, b"config", xpc_schema::MAX_SEIZE_CONFIG)
                    .as_ref()
                    .map(String::len),
                Some(xpc_schema::MAX_SEIZE_CONFIG)
            );
            xpc_ffi::xpc_dictionary_set_value(dict, key.as_ptr(), s_big);
            assert_eq!(
                read_typed_str(dict, b"config", xpc_schema::MAX_SEIZE_CONFIG),
                None,
                "oversized config must be rejected before allocation"
            );
            xpc_ffi::xpc_release(s_ok);
            xpc_ffi::xpc_release(s_big);
            xpc_ffi::xpc_release(dict);
        }
    }

    fn sample_identity() -> DeviceIdentity {
        DeviceIdentity {
            location_id: 0x01A2B3C4,
            vid: 0x0C76,
            pid: 0x1710,
            usage_page: 12,
            usage: 1,
            product: "Hub".into(),
            serial: None,
        }
    }

    #[test]
    fn discovery_timeout_with_late_success_replies_timeout_with_empty_identities() {
        // The old bug: status=timeout combined with the late (non-empty)
        // result made the reply builder return NULL and the reply was never
        // sent. Now the late success is discarded.
        let late = Ok(vec![sample_identity()]);
        let (status, error, identities) = discovery_reply_state(&late, true);
        assert_eq!(status, "timeout");
        assert_eq!(error, Some("discovery timeout"));
        assert!(identities.is_empty());
        assert!(discovery_reply_is_valid(status, 1, 1, &identities));
    }

    #[test]
    fn discovery_reply_state_maps_results_consistently() {
        let ok = Ok(vec![sample_identity(), sample_identity()]);
        let (status, error, identities) = discovery_reply_state(&ok, false);
        assert_eq!(status, "complete");
        assert_eq!(error, None);
        assert_eq!(identities.len(), 2);
        assert!(discovery_reply_is_valid(status, 1, 1, &identities));

        let timeout = Err("discovery timeout".to_string());
        let (status, error, identities) = discovery_reply_state(&timeout, false);
        assert_eq!((status, error), ("timeout", Some("discovery timeout")));
        assert!(identities.is_empty());
        assert!(discovery_reply_is_valid(status, 1, 1, &identities));

        let failed = Err("boom".to_string());
        let (status, error, identities) = discovery_reply_state(&failed, false);
        assert_eq!((status, error), ("error", Some("discovery failed")));
        assert!(identities.is_empty());
        assert!(discovery_reply_is_valid(status, 1, 1, &identities));
    }
}
