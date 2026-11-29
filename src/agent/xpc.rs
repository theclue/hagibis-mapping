//! XPC client side of the daemon channel.
//!
//! Reuses the `xpc_*` bindings in [`crate::daemon::xpc_ffi`] (already public:
//! nothing was moved or renamed — the daemon module owns them). A handful of
//! client-only symbols (Mach-service lookup + `data` accessors) are
//! declared locally below, mirroring the established pattern of adding
//! narrow extern blocks where needed (cf. `examples/seize_probe.rs`) —
//! this keeps `src/daemon/**` byte-identical.
//!
//! Threading contract (per the architecture note in `daemon/mod.rs`):
//! the connection is owned by exactly one thread (the engine/pipeline
//! thread). The libxpc event handler runs on libxpc's work queues and only
//! copies *owned* data ([`DaemonEvent`]) into a process-global
//! `UnboundedSender` — the same non-capturing global-block trick the daemon
//! uses, so no `unsafe Send` wrapper is needed for the block state.
//!
//! Refcounting follows the daemon's discipline verbatim: every send takes a
//! temporary `xpc_retain` on the connection and releases it after
//! `xpc_connection_send_message`, and every locally created reply/request
//! dictionary is released right after the send.

#![allow(non_snake_case)]

use std::ffi::{CStr, CString};
use std::os::raw::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use block2::RcBlock;
use serde::Deserialize;

use crate::daemon::xpc_ffi;
use crate::hid::Report;
use crate::hid::parser::parse;

use super::link::LinkStatus;
use super::tofu::{DeviceKey, Usage};

// ── Client-only libxpc bindings (resolved through libSystem's re-export) ─────

unsafe extern "C" {
    /// `flags = 0` ⇒ plain client to a Mach service. A NULL target queue
    /// leaves the connection on libxpc's default concurrency queue — exact
    /// analogue of the daemon's "handler runs on libxpc queues" model.
    fn xpc_connection_create_mach_service(
        name: *const std::ffi::c_char,
        target_queue: *mut c_void,
        flags: u64,
    ) -> xpc_ffi::xpc_connection_t;
    fn xpc_dictionary_get_value(
        dict: xpc_ffi::xpc_object_t,
        key: *const std::ffi::c_char,
    ) -> xpc_ffi::xpc_object_t;
    fn xpc_data_get_bytes_ptr(x: xpc_ffi::xpc_object_t) -> *const c_void;
    fn xpc_data_get_length(x: xpc_ffi::xpc_object_t) -> usize;
    static _xpc_type_data: xpc_ffi::xpc_type_t;
    static _xpc_type_array: xpc_ffi::xpc_type_t;
    fn xpc_array_get_count(array: xpc_ffi::xpc_object_t) -> usize;
    fn xpc_array_get_value(array: xpc_ffi::xpc_object_t, index: usize) -> xpc_ffi::xpc_object_t;
}

// ── Wire vocabulary (must stay in sync with daemon/frame.rs + mod.rs) ────────

/// `raw_report` — forwarded hub input report ([`AgentFrame`]).
const T_RAW_REPORT: &str = "raw_report";
const T_HELLO_REPLY: &str = "hello_reply";
const T_SEIZE_SET_REPLY: &str = "seize_set_reply";
const T_RELEASE_REPLY: &str = "release_reply";
const T_STATUS_REPLY: &str = "status_reply";
/// Error-object name delivered after we ourselves cancel a connection — the
/// only error we swallow (everything else ends the session for the client).
const ERR_CANCELLED: &str = "XPCConnectionCancelled";

/// One forwarded hub report, materialised from the XPC dictionary. Owned
/// types only: crosses the event-handler thread boundary through a channel.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AgentFrame {
    /// Discriminator (the daemon always sets `"raw_report"`).
    #[serde(rename = "type")]
    pub kind: String,
    /// LocationID as `0x%08X` (see `daemon::frame::device_id_hex`).
    pub device_id: String,
    pub vid: u16,
    pub pid: u16,
    pub usage_page: u16,
    pub usage: u16,
    pub location: u32,
    pub product: String,
    pub serial: Option<String>,
    pub report_id: u8,
    pub seq: u64,
    pub ns_ts: u64,
    pub data: Vec<u8>,
}

impl AgentFrame {
    /// Parse the daemon's JSON rendering (contract test fixture; the live
    /// path reads the XPC dictionary field by field).
    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        let value: serde_json::Value = serde_json::from_str(s)?;
        crate::xpc_schema::validate(&value).map_err(|error| {
            serde_json::Error::io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("invalid agent frame: {error:?}"),
            ))
        })?;
        serde_json::from_value(value)
    }

    /// `(vid, pid, location)` identity used as the TOFU key.
    pub fn key(&self) -> DeviceKey {
        DeviceKey {
            vid: self.vid as u32,
            pid: self.pid as u32,
            location: self.location as u64,
        }
    }

    /// Typed HID report for the dispatcher.
    pub fn to_report(&self) -> Report {
        parse(&self.data, self.report_id as u32, self.data.len())
    }
}

/// Everything the event handler can learn from the daemon.
#[derive(Debug, Clone)]
pub enum DaemonEvent {
    /// Event tagged with the connection generation that produced it.
    Generated {
        generation: u64,
        event: Box<DaemonEvent>,
    },
    Hello {
        id: u64,
        ok: bool,
        proto: String,
        version: String,
        console_uid: u64,
        seize_active: bool,
    },
    Status {
        id: u64,
        ok: bool,
        status: LinkStatus,
        error: Option<String>,
    },
    SeizeSetReply {
        id: u64,
        ok: bool,
        matches: u64,
        error: Option<String>,
    },
    ReleaseReply {
        id: u64,
        ok: bool,
        error: Option<String>,
    },
    DiscoveryReply {
        id: u64,
        discovery_id: u64,
        lease_id: u64,
        lease_ttl_ns: u64,
        status: String,
        identities: Vec<crate::protocol::DeviceIdentity>,
        error: Option<String>,
    },
    Frame(AgentFrame),
    /// Connection error/invalidation — the supervisor reconnects.
    Terminal,
    /// Unknown dictionary type (debug log only, keeps audit trail).
    Other(String),
}

// ── event-handler plumbing ───────────────────────────────────────────────────

/// Single-channel fan-in. Installed once by the pipeline thread before the
/// first connect; every (re)created connection shares it. The global
/// `Option` (rather than a captured context) exists because libxpc blocks
/// cannot capture state.
static INBOUND: Mutex<Option<Sender<DaemonEvent>>> = Mutex::new(None);
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(0);
static ACTIVE_GENERATION: AtomicU64 = AtomicU64::new(0);

fn publish(ev: DaemonEvent) {
    let tx = INBOUND.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(tx) = tx {
        let _ = tx.send(ev);
    }
}

fn publish_if_current(generation: u64, ev: DaemonEvent) {
    if ACTIVE_GENERATION.load(Ordering::Acquire) == generation {
        publish(DaemonEvent::Generated {
            generation,
            event: Box::new(ev),
        });
    }
}

pub fn install_inbound(tx: Sender<DaemonEvent>) {
    *INBOUND.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
}

fn get_str(dict: xpc_ffi::xpc_object_t, key: &str) -> Option<String> {
    let k = CString::new(key).ok()?;
    let p = unsafe { xpc_ffi::xpc_dictionary_get_string(dict, k.as_ptr()) };
    if p.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(p) }
        .to_str()
        .ok()
        .map(|s| s.to_string())
}

fn get_u64(dict: xpc_ffi::xpc_object_t, key: &str) -> u64 {
    let Ok(k) = CString::new(key) else { return 0 };
    unsafe { xpc_ffi::xpc_dictionary_get_uint64(dict, k.as_ptr()) }
}

fn present(dict: xpc_ffi::xpc_object_t, key: &str) -> Option<xpc_ffi::xpc_object_t> {
    let k = CString::new(key).ok()?;
    let value = unsafe { xpc_dictionary_get_value(dict, k.as_ptr()) };
    (!value.is_null()).then_some(value)
}

fn native_valid(dict: xpc_ffi::xpc_object_t, kind: &str) -> bool {
    let Some(schema) = crate::xpc_schema::SCHEMAS.iter().find(|s| s.name == kind) else {
        return false;
    };
    let allowed: std::collections::BTreeSet<&str> = schema.fields.iter().map(|f| f.name).collect();
    let keys = std::sync::Arc::new(Mutex::new(Vec::<String>::new()));
    let captured = keys.clone();
    let callback: RcBlock<dyn Fn(*const i8, xpc_ffi::xpc_object_t) -> u8> =
        RcBlock::new(move |key: *const i8, _value: xpc_ffi::xpc_object_t| {
            if !key.is_null() {
                if let Ok(key) = unsafe { CStr::from_ptr(key) }.to_str() {
                    captured
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(key.to_owned());
                }
            }
            1
        });
    if unsafe { xpc_ffi::xpc_dictionary_apply(dict, RcBlock::as_ptr(&callback) as *const _) }
        == false
        || keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|k| !allowed.contains(k.as_str()))
    {
        return false;
    }
    for field in schema.fields {
        let Some(value) = present(dict, field.name) else {
            if field.required {
                return false;
            }
            continue;
        };
        let ty = unsafe { xpc_ffi::xpc_get_type(value) };
        let expected = match field.kind {
            crate::xpc_schema::ValueKind::String => unsafe { xpc_ffi::_xpc_type_string },
            crate::xpc_schema::ValueKind::Bytes => unsafe { _xpc_type_data },
            crate::xpc_schema::ValueKind::Object => unsafe { xpc_ffi::_xpc_type_dictionary },
            crate::xpc_schema::ValueKind::Array => unsafe { _xpc_type_array },
            _ => unsafe { xpc_ffi::_xpc_type_uint64 },
        };
        if ty != expected {
            return false;
        }
        match field.kind {
            crate::xpc_schema::ValueKind::String => {
                let Some(s) = get_str(dict, field.name) else {
                    return false;
                };
                let max = match field.name {
                    "type" => crate::xpc_schema::MAX_TYPE,
                    "proto" => crate::xpc_schema::MAX_PROTO,
                    "version" => crate::xpc_schema::MAX_VERSION,
                    "error" => crate::xpc_schema::MAX_ERROR,
                    "device_id" => 10,
                    "product" | "serial" => crate::xpc_schema::MAX_IDENTITY_STRING,
                    "config" => crate::xpc_schema::MAX_SEIZE_CONFIG,
                    _ => crate::xpc_schema::MAX_VERSION,
                };
                if s.is_empty()
                    || s.len() > max
                    || (field.name == "device_id" && !crate::xpc_schema::canonical_device_id(&s))
                {
                    return false;
                }
            }
            crate::xpc_schema::ValueKind::UInt16 => {
                let n = get_u64(dict, field.name);
                if n > u16::MAX as u64
                    || (matches!(field.name, "vid" | "pid" | "usage_page" | "usage") && n == 0)
                {
                    return false;
                }
            }
            crate::xpc_schema::ValueKind::UInt32 => {
                let n = get_u64(dict, field.name);
                if n > u32::MAX as u64 || (field.name == "location" && n == 0) {
                    return false;
                }
            }
            crate::xpc_schema::ValueKind::UInt8 => {
                if get_u64(dict, field.name) > u8::MAX as u64 {
                    return false;
                }
            }
            crate::xpc_schema::ValueKind::BoolInt => {
                if get_u64(dict, field.name) > 1 {
                    return false;
                }
            }
            crate::xpc_schema::ValueKind::Bytes => {
                let len = unsafe { xpc_data_get_length(value) };
                if len == 0 || len > crate::xpc_schema::MAX_RAW_REPORT {
                    return false;
                }
            }
            _ => {}
        }
    }
    if kind == T_RAW_REPORT
        && !crate::xpc_schema::raw_report_device_id_matches(
            &get_str(dict, "device_id").unwrap(),
            get_u64(dict, "location") as u32,
        )
    {
        return false;
    }
    if kind == T_RAW_REPORT && get_u64(dict, "seq") == 0 {
        return false;
    }
    if matches!(
        kind,
        T_HELLO_REPLY | T_STATUS_REPLY | T_SEIZE_SET_REPLY | T_RELEASE_REPLY | "error"
    ) {
        let ok = get_u64(dict, "ok");
        if ok == 1 && present(dict, "error").is_some()
            || ok == 0 && present(dict, "error").is_none()
        {
            return false;
        }
    }
    if matches!(
        kind,
        crate::xpc_schema::TYPE_DISCOVER_REPLY | crate::xpc_schema::TYPE_DISCOVER_EVENT
    ) {
        let status_value = get_str(dict, "status");
        let status = status_value.as_deref().unwrap_or("");
        if !matches!(status, "complete" | "error" | "timeout")
            || get_u64(dict, "id") == 0
            || get_u64(dict, "discovery_id") == 0
            || get_u64(dict, "lease_id") == 0
            || !(1..=crate::xpc_schema::MAX_DISCOVERY_TTL_NS)
                .contains(&get_u64(dict, "lease_ttl_ns"))
        {
            return false;
        }
        let results = present(dict, "results");
        let error = present(dict, "error");
        if status == "complete" {
            let Some(array) = results else { return false };
            if unsafe { xpc_array_get_count(array) } == 0 {
                return false;
            }
            if error.is_some() {
                return false;
            }
        } else if results.is_some() || error.is_none() {
            return false;
        }
    }
    true
}

fn native_identity_valid(item: xpc_ffi::xpc_object_t) -> bool {
    let allowed = [
        "device_id",
        "vid",
        "pid",
        "usage_page",
        "usage",
        "location",
        "product",
        "serial",
    ];
    let keys = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured = keys.clone();
    let callback: RcBlock<dyn Fn(*const i8, xpc_ffi::xpc_object_t) -> u8> =
        RcBlock::new(move |key: *const i8, _| {
            if !key.is_null()
                && let Ok(key) = unsafe { CStr::from_ptr(key) }.to_str()
            {
                captured
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(key.to_owned());
            }
            1
        });
    if unsafe { xpc_ffi::xpc_dictionary_apply(item, RcBlock::as_ptr(&callback) as *const _) }
        == false
        || keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|k| !allowed.contains(&k.as_str()))
    {
        return false;
    }
    let required = [
        "device_id",
        "vid",
        "pid",
        "usage_page",
        "usage",
        "location",
        "product",
    ];
    if required.iter().any(|k| present(item, k).is_none()) {
        return false;
    }
    if get_str(item, "device_id").is_none_or(|s| !crate::xpc_schema::canonical_device_id(&s))
        || get_str(item, "product")
            .is_none_or(|s| s.is_empty() || s.len() > crate::xpc_schema::MAX_IDENTITY_STRING)
        || get_u64(item, "location") == 0
        || get_u64(item, "vid") == 0
        || get_u64(item, "pid") == 0
        || get_u64(item, "usage_page") == 0
        || get_u64(item, "usage") == 0
        || get_u64(item, "vid") > u16::MAX as u64
        || get_u64(item, "pid") > u16::MAX as u64
        || get_u64(item, "usage_page") > u16::MAX as u64
        || get_u64(item, "usage") > u16::MAX as u64
        || get_u64(item, "location") > u32::MAX as u64
        || !crate::xpc_schema::raw_report_device_id_matches(
            &get_str(item, "device_id").unwrap(),
            get_u64(item, "location") as u32,
        )
    {
        return false;
    }
    if let Some(serial) = get_str(item, "serial") {
        if serial.is_empty() || serial.len() > crate::xpc_schema::MAX_IDENTITY_STRING {
            return false;
        }
    } else if present(item, "serial").is_some() {
        return false;
    }
    true
}

fn get_data(dict: xpc_ffi::xpc_object_t, key: &str) -> Option<Vec<u8>> {
    let Ok(k) = CString::new(key) else {
        return None;
    };
    let obj = unsafe { xpc_dictionary_get_value(dict, k.as_ptr()) };
    if obj.is_null() {
        return None;
    }
    if unsafe { xpc_ffi::xpc_get_type(obj) } != unsafe { _xpc_type_data } {
        return None;
    }
    let len = unsafe { xpc_data_get_length(obj) };
    if len == 0 || len > crate::xpc_schema::MAX_RAW_REPORT {
        return None;
    }
    let p = unsafe { xpc_data_get_bytes_ptr(obj) };
    if len == 0 || p.is_null() {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts(p as *const u8, len) }.to_vec())
}

fn typed(dict: xpc_ffi::xpc_object_t, key: &str, ty: xpc_ffi::xpc_type_t) -> bool {
    let Ok(k) = CString::new(key) else {
        return false;
    };
    let value = unsafe { xpc_dictionary_get_value(dict, k.as_ptr()) };
    !value.is_null() && unsafe { xpc_ffi::xpc_get_type(value) } == ty
}

fn decode_dictionary(dict: xpc_ffi::xpc_object_t) -> DaemonEvent {
    if unsafe { xpc_ffi::xpc_get_type(dict) } != unsafe { xpc_ffi::_xpc_type_dictionary } {
        return DaemonEvent::Other("malformed dictionary".into());
    }
    let Some(kind) = get_str(dict, "type") else {
        return DaemonEvent::Other("missing type".into());
    };
    if !native_valid(dict, &kind) {
        return DaemonEvent::Other(format!("malformed or unknown message {kind}"));
    }
    let mut valid = |keys: &[(&str, xpc_ffi::xpc_type_t, bool)]| {
        keys.iter().all(|(key, ty, required)| {
            let present = typed(dict, key, *ty);
            present
                || (!*required
                    && unsafe {
                        let k = CString::new(*key).unwrap();
                        xpc_dictionary_get_value(dict, k.as_ptr()).is_null()
                    })
        })
    };
    let u = unsafe { xpc_ffi::_xpc_type_uint64 };
    let s = unsafe { xpc_ffi::_xpc_type_string };
    let b = unsafe { _xpc_type_data };
    let id = get_u64(dict, "id");
    match kind.as_str() {
        T_RAW_REPORT
            if valid(&[
                ("type", s, true),
                ("device_id", s, true),
                ("vid", u, true),
                ("pid", u, true),
                ("usage_page", u, true),
                ("usage", u, true),
                ("location", u, true),
                ("product", s, true),
                ("serial", s, false),
                ("report_id", u, true),
                ("seq", u, true),
                ("ns_ts", u, true),
                ("data", b, true),
            ]) =>
        {
            let Some(data) = get_data(dict, "data") else {
                return DaemonEvent::Other("malformed raw_report".into());
            };
            let f = AgentFrame {
                kind,
                device_id: get_str(dict, "device_id").unwrap(),
                vid: get_u64(dict, "vid") as u16,
                pid: get_u64(dict, "pid") as u16,
                usage_page: get_u64(dict, "usage_page") as u16,
                usage: get_u64(dict, "usage") as u16,
                location: get_u64(dict, "location") as u32,
                product: get_str(dict, "product").unwrap(),
                serial: get_str(dict, "serial"),
                report_id: get_u64(dict, "report_id") as u8,
                seq: get_u64(dict, "seq"),
                ns_ts: get_u64(dict, "ns_ts"),
                data,
            };
            DaemonEvent::Frame(f)
        }
        T_HELLO_REPLY
            if valid(&[
                ("type", s, true),
                ("id", u, true),
                ("ok", u, true),
                ("proto", s, false),
                ("version", s, false),
                ("console_uid", u, false),
                ("seize_active", u, false),
                ("error", s, false),
            ]) =>
        {
            DaemonEvent::Hello {
                id,
                ok: get_u64(dict, "ok") == 1,
                proto: get_str(dict, "proto").unwrap_or_default(),
                version: get_str(dict, "version").unwrap_or_default(),
                console_uid: get_u64(dict, "console_uid"),
                seize_active: get_u64(dict, "seize_active") == 1,
            }
        }
        T_STATUS_REPLY => decode_status(dict, kind, id, u, s),
        T_SEIZE_SET_REPLY
            if valid(&[
                ("type", s, true),
                ("id", u, true),
                ("ok", u, true),
                ("matches", u, false),
                ("error", s, false),
            ]) =>
        {
            DaemonEvent::SeizeSetReply {
                id,
                ok: get_u64(dict, "ok") == 1,
                matches: get_u64(dict, "matches"),
                error: get_str(dict, "error"),
            }
        }
        T_RELEASE_REPLY
            if valid(&[
                ("type", s, true),
                ("id", u, true),
                ("ok", u, true),
                ("error", s, false),
            ]) =>
        {
            DaemonEvent::ReleaseReply {
                id,
                ok: get_u64(dict, "ok") == 1,
                error: get_str(dict, "error"),
            }
        }
        crate::xpc_schema::TYPE_DISCOVER_REPLY | crate::xpc_schema::TYPE_DISCOVER_EVENT => {
            let status = get_str(dict, "status").unwrap_or_default();
            if status != "complete" && status != "error" && status != "timeout" {
                return DaemonEvent::Other("invalid discovery status".into());
            }
            if get_u64(dict, "discovery_id") == 0
                || get_u64(dict, "lease_id") == 0
                || !(1..=crate::xpc_schema::MAX_DISCOVERY_TTL_NS)
                    .contains(&get_u64(dict, "lease_ttl_ns"))
            {
                return DaemonEvent::Other("invalid discovery identifiers".into());
            }
            let mut identities = Vec::new();
            if status == "complete" {
                // Discovery results are intentionally decoded through the canonical JSON
                // schema; raw report payloads never enter this path.
                let Some(array) = present(dict, "results") else {
                    return DaemonEvent::Other("malformed discovery results".into());
                };
                if unsafe { xpc_ffi::xpc_get_type(array) } != unsafe { _xpc_type_array } {
                    return DaemonEvent::Other("malformed discovery results".into());
                }
                let count = unsafe { xpc_array_get_count(array) };
                if count > crate::xpc_schema::MAX_DISCOVERY_RESULTS {
                    return DaemonEvent::Other("too many discovery results".into());
                }
                for n in 0..count {
                    let item = unsafe { xpc_array_get_value(array, n) };
                    if unsafe { xpc_ffi::xpc_get_type(item) }
                        != unsafe { xpc_ffi::_xpc_type_dictionary }
                    {
                        return DaemonEvent::Other("malformed discovery identity".into());
                    }
                    if !native_identity_valid(item) {
                        return DaemonEvent::Other("malformed discovery identity".into());
                    }
                    let Some(device_id) = get_str(item, "device_id") else {
                        return DaemonEvent::Other("malformed discovery identity".into());
                    };
                    let Some(product) = get_str(item, "product") else {
                        return DaemonEvent::Other("malformed discovery identity".into());
                    };
                    let identity = crate::protocol::DeviceIdentity {
                        device_id,
                        vid: get_u64(item, "vid") as u16,
                        pid: get_u64(item, "pid") as u16,
                        usage_page: get_u64(item, "usage_page") as u16,
                        usage: get_u64(item, "usage") as u16,
                        location: get_u64(item, "location") as u32,
                        product,
                        serial: get_str(item, "serial"),
                        container_id: get_str(item, "container_id"),
                        interface_id: get_str(item, "interface_id"),
                    };
                    if identity.validate().is_err() {
                        return DaemonEvent::Other("malformed discovery identity".into());
                    }
                    identities.push(identity);
                }
            }
            DaemonEvent::DiscoveryReply {
                id,
                discovery_id: get_u64(dict, "discovery_id"),
                lease_id: get_u64(dict, "lease_id"),
                lease_ttl_ns: get_u64(dict, "lease_ttl_ns"),
                status,
                identities,
                error: get_str(dict, "error"),
            }
        }
        other => DaemonEvent::Other(format!("malformed or unknown message {other}")),
    }
}

fn decode_status(
    dict: xpc_ffi::xpc_object_t,
    kind: String,
    id: u64,
    u: xpc_ffi::xpc_type_t,
    s: xpc_ffi::xpc_type_t,
) -> DaemonEvent {
    let fields = [
        ("type", s, true),
        ("id", u, true),
        ("ok", u, true),
        ("error", s, false),
        ("console_uid", u, false),
        ("agent_connected", u, false),
        ("seize_state", u, false),
        ("captured", u, false),
        ("forwarded", u, false),
        ("dropped_no_console_agent", u, false),
        ("raw_queue_lost", u, false),
        ("rejected_low_uid", u, false),
        ("evictions", u, false),
        ("policy_rejects", u, false),
        ("send_errors", u, false),
        ("seize_opens", u, false),
        ("seize_failures", u, false),
        ("grace_left_s", u, false),
    ];
    if !fields.iter().all(|(k, t, r)| {
        typed(dict, k, *t)
            || (!*r
                && unsafe {
                    xpc_dictionary_get_value(dict, CString::new(*k).unwrap().as_ptr()).is_null()
                })
    }) {
        return DaemonEvent::Other("malformed status_reply".into());
    }
    DaemonEvent::Status {
        id,
        ok: get_u64(dict, "ok") == 1,
        status: LinkStatus {
            console_uid: get_u64(dict, "console_uid"),
            agent_connected: get_u64(dict, "agent_connected") == 1,
            seize_state: get_u64(dict, "seize_state"),
            captured: get_u64(dict, "captured"),
            forwarded: get_u64(dict, "forwarded"),
            dropped_no_console_agent: get_u64(dict, "dropped_no_console_agent"),
            raw_queue_lost: get_u64(dict, "raw_queue_lost"),
            rejected_low_uid: get_u64(dict, "rejected_low_uid"),
            evictions: get_u64(dict, "evictions"),
            policy_rejects: get_u64(dict, "policy_rejects"),
            send_errors: get_u64(dict, "send_errors"),
            seize_opens: get_u64(dict, "seize_opens"),
            seize_failures: get_u64(dict, "seize_failures"),
            grace_left_s: get_u64(dict, "grace_left_s"),
        },
        error: get_str(dict, "error"),
    }
}

/// Turn any inbound XPC object into a [`DaemonEvent`]. Called from libxpc
/// worker threads — must only touch owned copies of the borrowed object.
unsafe fn decode_inbound(obj: xpc_ffi::xpc_object_t) -> DaemonEvent {
    let ty = xpc_ffi::xpc_get_type(obj);
    if ty == xpc_ffi::_xpc_type_error {
        // Error objects behave like dictionaries for the error keys.
        let err_name = get_str(obj, "XPCErrorName").unwrap_or_default();
        if err_name == ERR_CANCELLED {
            // Our own cancel echo — the session was already closed.
            return DaemonEvent::Other(format!("cancelled echo from {err_name}"));
        }
        DaemonEvent::Terminal
    } else if ty == xpc_ffi::_xpc_type_dictionary {
        decode_dictionary(obj)
    } else {
        DaemonEvent::Other("unexpected xpc type".into())
    }
}

/// The daemon is a root LaunchDaemon (system domain; the dev fallback runs
/// it under `sudo`), so the peer of our Mach-service connection must be
/// root. A non-root peer holding the service name is an impersonator.
pub const EXPECTED_DAEMON_EUID: u32 = 0;

/// Pure peer-admission kernel for the agent-side channel: the XPC peer must
/// be root, and the audit token must agree with the connection's euid/pid
/// getters (audit_token_t: euid = word 1, pid = word 5 — the same offsets
/// the daemon checks in `daemon::mod`).
pub fn daemon_peer_is_root(euid: u32, pid: i32, audit: &[u32; 8]) -> bool {
    pid > 0
        && euid == EXPECTED_DAEMON_EUID
        && audit[1] == EXPECTED_DAEMON_EUID
        && audit[5] as i32 == pid
}

/// Read the peer identity off a live connection and apply
/// [`daemon_peer_is_root`].
fn peer_is_root_daemon(conn: xpc_ffi::xpc_connection_t) -> bool {
    let euid = unsafe { xpc_ffi::xpc_connection_get_euid(conn) };
    let pid = unsafe { xpc_ffi::xpc_connection_get_pid(conn) };
    let mut audit = [0u32; 8];
    unsafe { xpc_ffi::xpc_connection_get_audit_token(conn, &mut audit) };
    daemon_peer_is_root(euid, pid, &audit)
}

fn client_event(generation: u64, conn: xpc_ffi::xpc_connection_t, object: xpc_ffi::xpc_object_t) {
    if object.is_null() {
        return;
    }
    // Authenticate the peer before trusting any message: only the root
    // daemon may speak on this channel. A non-root peer means the Mach
    // service name was shadowed — treat the link as dead so the pipeline
    // tears down and reconnects with backoff.
    if unsafe { xpc_ffi::xpc_get_type(object) } == unsafe { xpc_ffi::_xpc_type_dictionary }
        && !peer_is_root_daemon(conn)
    {
        crate::logging::warn_log(
            "agent-xpc",
            "rejecting XPC message from non-root peer (Mach service impersonation?)",
        );
        publish_if_current(generation, DaemonEvent::Terminal);
        return;
    }
    publish_if_current(generation, unsafe { decode_inbound(object) });
}

// ── connection wrapper ───────────────────────────────────────────────────────

/// Request dictionary builder (owned; the caller releases after sending —
/// `Client::send` does that internally).
pub fn build_request(
    kind: &str,
    strs: &[(&str, &str)],
    ints: &[(&str, u64)],
) -> Option<xpc_ffi::xpc_object_t> {
    let dict = unsafe { xpc_ffi::xpc_dictionary_create(std::ptr::null(), std::ptr::null(), 0) };
    if dict.is_null() {
        return None;
    }
    let ty = match CString::new(kind) {
        Ok(v) => v,
        Err(_) => {
            unsafe { xpc_ffi::xpc_release(dict) };
            return None;
        }
    };
    unsafe {
        xpc_ffi::xpc_dictionary_set_string(dict, b"type\0".as_ptr() as *const _, ty.as_ptr())
    };
    for (k, v) in strs {
        let key = match CString::new(*k) {
            Ok(v) => v,
            Err(_) => {
                unsafe { xpc_ffi::xpc_release(dict) };
                return None;
            }
        };
        let val = match CString::new(*v) {
            Ok(v) => v,
            Err(_) => {
                unsafe { xpc_ffi::xpc_release(dict) };
                return None;
            }
        };
        unsafe { xpc_ffi::xpc_dictionary_set_string(dict, key.as_ptr(), val.as_ptr()) };
    }
    for (k, v) in ints {
        let key = match CString::new(*k) {
            Ok(v) => v,
            Err(_) => {
                unsafe { xpc_ffi::xpc_release(dict) };
                return None;
            }
        };
        unsafe { xpc_ffi::xpc_dictionary_set_uint64(dict, key.as_ptr(), *v) };
    }
    Some(dict)
}

pub struct Client {
    conn: xpc_ffi::xpc_connection_t,
    _block: RcBlock<dyn Fn(xpc_ffi::xpc_object_t)>,
    generation: u64,
}

impl Client {
    pub fn generation(&self) -> u64 {
        self.generation
    }
    /// Create + arm + resume a client connection to the daemon's Mach
    /// service. Returns `None` when the service is not registered; the
    /// event-handler error path handles later failures.
    pub fn connect(service: &str) -> Option<Client> {
        let generation = NEXT_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
        let name = CString::new(service).ok()?;
        let conn =
            unsafe { xpc_connection_create_mach_service(name.as_ptr(), std::ptr::null_mut(), 0) };
        if conn.is_null() {
            return None;
        }
        // The handler captures the connection so it can authenticate the
        // peer (euid/pid/audit token) before accepting any message — same
        // capture pattern the daemon uses for its slot handlers.
        let block = RcBlock::new(move |object: xpc_ffi::xpc_object_t| {
            client_event(generation, conn, object)
        });
        ACTIVE_GENERATION.store(generation, Ordering::Release);
        unsafe {
            xpc_ffi::xpc_connection_set_event_handler(conn, RcBlock::as_ptr(&block) as *const _);
            xpc_ffi::xpc_connection_resume(conn);
        }
        Some(Client {
            conn,
            _block: block,
            generation,
        })
    }

    /// retain → send → release(message) → release(connection-ref): the
    /// client-side twin of the daemon's `send_and_release` discipline.
    pub fn send(&self, dict: xpc_ffi::xpc_object_t) {
        if dict.is_null() {
            return;
        }
        unsafe {
            xpc_ffi::xpc_retain(self.conn);
            xpc_ffi::xpc_connection_send_message(self.conn, dict);
            xpc_ffi::xpc_release(dict);
            xpc_ffi::xpc_release(self.conn);
        }
    }

    /// Fire-and-forget `{"type": kind, ...}` request.
    pub fn send_simple(&self, kind: &str, strs: &[(&str, &str)]) {
        if let Some(dict) = build_request(kind, strs, &[]) {
            self.send(dict);
        }
    }

    pub fn send_request(&self, kind: &str, id: u64, strs: &[(&str, &str)]) {
        if let Some(dict) = build_request(kind, strs, &[("id", id)]) {
            self.send(dict);
        }
    }

    pub fn send_discover(&self, id: u64, selector: crate::protocol::DiscoverySelector) {
        let dict = unsafe { xpc_ffi::xpc_dictionary_create(std::ptr::null(), std::ptr::null(), 0) };
        if dict.is_null() {
            return;
        }
        unsafe {
            xpc_ffi::xpc_dictionary_set_string(dict, c"type".as_ptr(), c"discover".as_ptr());
            xpc_ffi::xpc_dictionary_set_uint64(dict, c"id".as_ptr(), id);
            let nested = xpc_ffi::xpc_dictionary_create(std::ptr::null(), std::ptr::null(), 0);
            if nested.is_null() {
                xpc_ffi::xpc_release(dict);
                return;
            }
            xpc_ffi::xpc_dictionary_set_uint64(nested, c"vid".as_ptr(), selector.vid as u64);
            xpc_ffi::xpc_dictionary_set_uint64(nested, c"pid".as_ptr(), selector.pid as u64);
            xpc_ffi::xpc_dictionary_set_uint64(
                nested,
                c"usage_page".as_ptr(),
                selector.usage_page as u64,
            );
            xpc_ffi::xpc_dictionary_set_uint64(nested, c"usage".as_ptr(), selector.usage as u64);
            xpc_ffi::xpc_dictionary_set_value(dict, c"selector".as_ptr(), nested);
            xpc_ffi::xpc_release(nested);
        }
        self.send(dict);
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // Cancel (async final error is filtered by name), then drop our
        // create-rule reference. Ordering is safe: the release only lands
        // after libxpc's own references are gone.
        unsafe {
            xpc_ffi::xpc_connection_cancel(self.conn);
            xpc_ffi::xpc_release(self.conn);
        }
        ACTIVE_GENERATION
            .compare_exchange(self.generation, 0, Ordering::AcqRel, Ordering::Acquire)
            .ok();
        self.conn = std::ptr::null_mut();
    }
}

// ── reconnect backoff (pure, unit-tested) ────────────────────────────────────

/// Exponential cap-style backoff: `base * 2^min(attempt,6)`, clamped to
/// `cap`. `attempt = 0` is the first retry.
pub fn backoff_delay(attempt: u32, base: Duration, cap: Duration) -> Duration {
    let shift = attempt.min(6);
    let scaled = base.saturating_mul(1u32 << shift);
    scaled.min(cap)
}

/// True when `last` (if any) is older than `every` — the poll scheduler.
pub fn due(last: Option<Instant>, every: Duration, now: Instant) -> bool {
    match last {
        None => true,
        Some(t) => now.saturating_duration_since(t) >= every,
    }
}

// ── frame classification: where the TOFU key and parser meet ────────────────

// classify_usage lives with the engine (dispatch side); the frame only
// exposes accessors here.
impl AgentFrame {
    pub fn usage(&self) -> Usage {
        classify_usage(self.report_id as u32, &self.data)
    }
}

/// Attribute a forwarded report to its HID usage tuple. The hub/audio
/// interfaces that ever reach us (daemon allowlist) are:
///
/// * interface 0 keyboard: report ID 0, ≥ 8-byte payload → `(1, 6)`;
/// * interface 1 consumer: report ID 0, 4-byte payload → `(12, 1)`;
/// * interface 2/3 composite consumer-control reports (`0x01`, `0x3F`,
///   `0x52`, anything else) ride on page 12 → `(12, 1)`.
pub fn classify_usage(report_id: u32, data: &[u8]) -> Usage {
    if report_id == 0 && data.len() >= 8 {
        (1, 6)
    } else {
        (12, 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_usage_golden() {
        // Interface 0 keyboard (8 bytes, no report id).
        assert_eq!(classify_usage(0, &[0, 0, 0x0F, 0, 0, 0, 0, 0]), (1, 6));
        // Interface 1 / audio-chip consumer (4 bytes).
        assert_eq!(classify_usage(0, &[0x01, 0, 0, 0]), (12, 1));
        // Short empty payloads stay consumer.
        assert_eq!(classify_usage(0, &[0x01]), (12, 1));
        // Interface 2 media-keys / composite / vendor.
        assert_eq!(classify_usage(0x52, &[0x52, 0x01]), (12, 1));
        assert_eq!(
            classify_usage(0x01, &[0x01, 0, 0, 0, 0, 0, 0, 0, 0]),
            (12, 1)
        );
        assert_eq!(classify_usage(0x3F, &[0x3F]), (12, 1));
    }

    #[test]
    fn frame_json_contract_matches_daemon_rendering() {
        // Golden rendering (field names per daemon/frame.rs to_json).
        let json = r#"{"type":"raw_report","device_id":"0x01A2B3C4","vid":3190,"pid":5904,"usage_page":12,"usage":1,"location":27440068,"product":"p","report_id":179,"seq":42,"ns_ts":1755000000123456789,"data":[179,1,255]}"#;
        let f = AgentFrame::from_json(json).unwrap();
        assert_eq!(f.kind, "raw_report");
        assert_eq!(
            f.key(),
            DeviceKey {
                vid: 3190,
                pid: 5904,
                location: 0x01A2B3C4
            }
        );
        assert_eq!(f.data, vec![179, 1, 255]);
        assert_eq!(f.usage(), (12, 1));
        // report_id 0xB3 is unknown to the parser — must not panic.
        assert_eq!(f.to_report(), Report::Unknown);
    }

    #[test]
    fn frame_to_report_golden() {
        // Consumer bits = 0x01 (knob CW) via interface 1.
        let f = AgentFrame {
            kind: "raw_report".into(),
            device_id: "0x00ABCDEF".into(),
            vid: 0x0C76,
            pid: 0x1710,
            report_id: 0,
            seq: 1,
            ns_ts: 0,
            data: vec![0x01, 0x00, 0x00, 0x00],
            usage_page: 12,
            usage: 1,
            location: 0x00ABCDEF,
            product: "p".into(),
            serial: None,
        };
        assert_eq!(
            f.to_report(),
            crate::hid::Report::Consumer(crate::hid::ConsumerReport {
                bits: crate::hid::keycode::ConsumerBits(0x01)
            })
        );
        // Interface 0 keyboard press of BTN_TOP_LEFT (0x0F at byte 2).
        let g = AgentFrame {
            data: vec![0x00, 0x00, 0x0F, 0x00, 0x00, 0x00, 0x00, 0x00],
            device_id: "0x00000001".into(),
            ..f.clone()
        };
        match g.to_report() {
            crate::hid::Report::Keyboard(kb) => {
                assert_eq!(kb.keycodes, vec![crate::hid::KeyCode(0x0F)]);
            }
            other => panic!("expected keyboard, got {other:?}"),
        }
    }

    #[test]
    fn raw_device_id_must_match_location_exactly() {
        assert!(crate::xpc_schema::raw_report_device_id_matches(
            "0x01A2B3C4",
            0x01A2B3C4
        ));
        assert!(!crate::xpc_schema::raw_report_device_id_matches(
            "0x01A2B3C5",
            0x01A2B3C4
        ));
        assert!(!crate::xpc_schema::raw_report_device_id_matches(
            "0x01a2b3c4",
            0x01A2B3C4
        ));
    }

    #[test]
    fn daemon_peer_must_be_root_with_consistent_audit_token() {
        let mut audit = [0u32; 8];
        audit[1] = 0; // euid word
        audit[5] = 4242; // pid word
        assert!(daemon_peer_is_root(0, 4242, &audit));
        // Same-user impersonator (console user 501):
        let mut audit501 = [0u32; 8];
        audit501[1] = 501;
        audit501[5] = 4242;
        assert!(!daemon_peer_is_root(501, 4242, &audit501));
        // Getter says root but the audit token disagrees (stale/pid reuse):
        let mut stale = [0u32; 8];
        stale[1] = 0;
        stale[5] = 9999;
        assert!(!daemon_peer_is_root(0, 4242, &stale));
        // Unset/garbage identity (connection not yet established):
        assert!(!daemon_peer_is_root(0, 0, &[0u32; 8]));
        assert!(!daemon_peer_is_root(u32::MAX, -1, &[0u32; 8]));
    }

    #[test]
    fn backoff_grows_and_caps() {
        let base = Duration::from_secs(2);
        let cap = Duration::from_secs(30);
        assert_eq!(backoff_delay(0, base, cap), Duration::from_secs(2));
        assert_eq!(backoff_delay(1, base, cap), Duration::from_secs(4));
        assert_eq!(backoff_delay(3, base, cap), Duration::from_secs(16));
        assert_eq!(backoff_delay(4, base, cap), cap); // 32 → capped
        assert_eq!(backoff_delay(60, base, cap), cap); // shift clamp
    }

    #[test]
    fn due_scheduler_flags_first_tick_and_interval() {
        let now = Instant::now();
        assert!(due(None, Duration::from_secs(5), now));
        assert!(!due(Some(now), Duration::from_secs(5), now));
    }
}
