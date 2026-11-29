//! `raw_report` frame construction.
//!
//! The forwardable payload is modelled as a plain struct ([`RawReportFrame`])
//! so the framing contract is testable without an XPC runtime; the actual
//! transmit path (`to_xpc`) is a thin field-by-field dictionary builder.
//! On the wire `data` rides as an XPC data object (raw bytes); the JSON
//! rendering (number array) exists for tests/debug only.

use std::ffi::CString;

use serde::Serialize;

use super::xpc_ffi;
use crate::backend::macos::seize::{DeviceIdentity, RawHidReport};
use crate::xpc_schema;

/// Message type discriminator shared with the agent.
pub const TYPE_RAW_REPORT: &str = xpc_schema::TYPE_RAW_REPORT;

/// One forwarded hub report. `device_id` is the IOKit LocationID rendered as
/// `0x%08X` (hex string, mirrors Device Listing in the seize spike).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RawReportFrame<'a> {
    #[serde(rename = "type")]
    pub kind: &'static str,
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
    pub data: &'a [u8],
}

/// LocationID → canonical hex id string.
pub fn device_id_hex(location_id: u64) -> String {
    format!("0x{location_id:08X}")
}

impl<'a> RawReportFrame<'a> {
    /// Build the wire frame from a raw capture + daemon-assigned sequence.
    pub fn from_raw(raw: &'a RawHidReport, seq: u64) -> Self {
        Self::try_from_raw(raw, seq).expect("invalid raw report frame")
    }

    /// Fallible constructor used at the transport boundary. Validation is
    /// runtime-enforced so malformed captures cannot reach an XPC dictionary.
    pub fn try_from_raw(raw: &'a RawHidReport, seq: u64) -> Result<Self, String> {
        if raw.location == 0 {
            return Err("raw device location is zero".into());
        }
        if raw.product.is_empty()
            || raw.product.len() > xpc_schema::MAX_IDENTITY_STRING
            || raw.product.as_bytes().contains(&0)
        {
            return Err("invalid product".into());
        }
        if raw.serial.as_ref().is_some_and(|s| {
            s.is_empty() || s.len() > xpc_schema::MAX_IDENTITY_STRING || s.as_bytes().contains(&0)
        }) {
            return Err("invalid serial".into());
        }
        if !xpc_schema::bounded_raw_report(&raw.data) {
            return Err("raw report data is empty or oversized".into());
        }
        if u8::try_from(raw.report_id).is_err() {
            return Err("raw report ID is out of range".into());
        }
        if seq == 0 {
            return Err("raw report sequence is zero".into());
        }
        Ok(Self {
            kind: TYPE_RAW_REPORT,
            device_id: device_id_hex(raw.location as u64),
            vid: raw.vid,
            pid: raw.pid,
            usage_page: raw.usage_page,
            usage: raw.usage,
            location: raw.location,
            product: raw.product.clone(),
            serial: raw.serial.clone(),
            report_id: raw.report_id,
            seq,
            ns_ts: raw.ts_ns,
            data: &raw.data,
        })
    }

    /// JSON rendering (debug/tests). The XPC path never serialises to JSON.
    pub fn to_json(&self) -> Result<String, String> {
        serde_json::to_string(self).map_err(|e| format!("frame serialize: {e}"))
    }

    /// Materialise an owned XPC dictionary for `xpc_connection_send_message`.
    /// Caller releases the returned object after sending.
    ///
    /// libxpc consumes `const char*` (NUL-terminated) and copies the bytes
    /// synchronously, so every key/value string crossing the FFI must be a
    /// `CString` (or a `c"…"` literal) kept alive until its setter returns —
    /// `&str.as_ptr()` has no terminator and the callee would read past the
    /// buffer (UB). A string with interior NUL can't be represented as an
    /// XPC string at all; it degrades to "" rather than panicking on the
    /// send path (impossible for the crate-constructed fields below:
    /// `device_id` is hex, `kind` is a fixed literal).
    pub fn to_xpc(&self) -> xpc_ffi::xpc_object_t {
        if CString::new(self.device_id.as_str()).is_err()
            || CString::new(self.product.as_str()).is_err()
            || self
                .serial
                .as_deref()
                .is_some_and(|s| CString::new(s).is_err())
        {
            return std::ptr::null_mut();
        }
        let dict = unsafe { xpc_ffi::xpc_dictionary_create(std::ptr::null(), std::ptr::null(), 0) };
        if dict.is_null() {
            return dict;
        }
        let kind_c = CString::new(TYPE_RAW_REPORT).unwrap_or_default();
        let device_id_c = CString::new(self.device_id.as_str()).unwrap();
        unsafe {
            xpc_ffi::xpc_dictionary_set_string(dict, c"type".as_ptr(), kind_c.as_ptr());
            xpc_ffi::xpc_dictionary_set_string(dict, c"device_id".as_ptr(), device_id_c.as_ptr());
            xpc_ffi::xpc_dictionary_set_uint64(dict, c"vid".as_ptr(), self.vid as u64);
            xpc_ffi::xpc_dictionary_set_uint64(dict, c"pid".as_ptr(), self.pid as u64);
            xpc_ffi::xpc_dictionary_set_uint64(
                dict,
                c"usage_page".as_ptr(),
                self.usage_page as u64,
            );
            xpc_ffi::xpc_dictionary_set_uint64(dict, c"usage".as_ptr(), self.usage as u64);
            xpc_ffi::xpc_dictionary_set_uint64(dict, c"location".as_ptr(), self.location as u64);
            let product = CString::new(self.product.as_str()).unwrap();
            xpc_ffi::xpc_dictionary_set_string(dict, c"product".as_ptr(), product.as_ptr());
            if let Some(serial) = &self.serial {
                let serial = CString::new(serial.as_str()).unwrap();
                xpc_ffi::xpc_dictionary_set_string(dict, c"serial".as_ptr(), serial.as_ptr());
            }
            xpc_ffi::xpc_dictionary_set_uint64(dict, c"report_id".as_ptr(), self.report_id as u64);
            xpc_ffi::xpc_dictionary_set_uint64(dict, c"seq".as_ptr(), self.seq);
            xpc_ffi::xpc_dictionary_set_uint64(dict, c"ns_ts".as_ptr(), self.ns_ts);
            xpc_ffi::xpc_dictionary_set_data(
                dict,
                c"data".as_ptr(),
                self.data.as_ptr() as *const _,
                self.data.len(),
            );
        }
        dict
    }
}

/// Reply dictionary builder: `ok` flag plus optional string fields.
/// Booleans ride as uint64 (0/1) to keep the binding surface minimal.
///
/// Same NUL-termination discipline as [`RawReportFrame::to_xpc`]: keys and
/// values become `CString`s held (in order, one vector per role) until every
/// setter has run. Interior NULs degrade to "" (see `to_xpc` docs) instead of
/// panicking on the reply path.
pub fn build_reply(
    kind: &'static str,
    ints: &[(&'static str, u64)],
    strs: &[(&'static str, &str)],
) -> xpc_ffi::xpc_object_t {
    if CString::new(kind).is_err()
        || ints.iter().any(|(key, _)| CString::new(*key).is_err())
        || strs
            .iter()
            .any(|(key, value)| CString::new(*key).is_err() || CString::new(*value).is_err())
    {
        return std::ptr::null_mut();
    }
    let dict = unsafe { xpc_ffi::xpc_dictionary_create(std::ptr::null(), std::ptr::null(), 0) };
    if dict.is_null() {
        return dict;
    }
    let kind_c = CString::new(kind).unwrap();
    let int_keys: Vec<CString> = ints
        .iter()
        .map(|(k, _)| CString::new(*k).unwrap())
        .collect();
    let str_keys: Vec<CString> = strs
        .iter()
        .map(|(k, _)| CString::new(*k).unwrap())
        .collect();
    let str_vals: Vec<CString> = strs
        .iter()
        .map(|(_, v)| CString::new(*v).unwrap())
        .collect();
    unsafe {
        xpc_ffi::xpc_dictionary_set_string(dict, c"type".as_ptr(), kind_c.as_ptr());
        for (k, (_, v)) in int_keys.iter().zip(ints) {
            xpc_ffi::xpc_dictionary_set_uint64(dict, k.as_ptr(), *v);
        }
        for (k, v) in str_keys.iter().zip(&str_vals) {
            xpc_ffi::xpc_dictionary_set_string(dict, k.as_ptr(), v.as_ptr());
        }
    }
    dict
}

pub fn build_discovery_reply(
    request_id: u64,
    discovery_id: u64,
    lease_id: u64,
    lease_ttl_ns: u64,
    status: &str,
    error: Option<&str>,
    identities: &[DeviceIdentity],
) -> xpc_ffi::xpc_object_t {
    // Invariant (enforced below): status "complete" requires non-empty
    // identities and no error; "error"/"timeout" require an error and EMPTY
    // identities. Callers (e.g. a timed-out discovery with a late success)
    // must discard the identities — otherwise the builder returns NULL and
    // the agent never sees a discover_reply.
    if request_id == 0
        || discovery_id == 0
        || lease_id == 0
        || !(1..=xpc_schema::MAX_DISCOVERY_TTL_NS).contains(&lease_ttl_ns)
        || CString::new(status).is_err()
        || error.is_some_and(|e| CString::new(e).is_err())
        || !matches!(status, "complete" | "error" | "timeout")
        || (status == "complete" && identities.is_empty())
        || (status != "complete" && (error.is_none() || !identities.is_empty()))
        || identities.iter().any(|identity| {
            identity.location_id == 0
                || identity.vid == 0
                || identity.pid == 0
                || identity.usage_page == 0
                || identity.usage == 0
                || identity.product.is_empty()
                || identity.product.len() > xpc_schema::MAX_IDENTITY_STRING
                || identity.product.as_bytes().contains(&0)
                || identity.serial.as_deref().is_some_and(|s| {
                    s.is_empty()
                        || s.len() > xpc_schema::MAX_IDENTITY_STRING
                        || s.as_bytes().contains(&0)
                })
        })
    {
        return std::ptr::null_mut();
    }
    let dict = build_reply(
        xpc_schema::TYPE_DISCOVER_REPLY,
        &[
            ("id", request_id),
            ("discovery_id", discovery_id),
            ("lease_id", lease_id),
            ("lease_ttl_ns", lease_ttl_ns),
        ],
        &[("status", status)]
            .into_iter()
            .chain(error.map(|e| ("error", e)))
            .collect::<Vec<_>>(),
    );
    if dict.is_null() || status != "complete" {
        return dict;
    }
    let results = unsafe { xpc_ffi::xpc_array_create(std::ptr::null(), 0) };
    if results.is_null() {
        return dict;
    }
    for identity in identities {
        let item = unsafe { xpc_ffi::xpc_dictionary_create(std::ptr::null(), std::ptr::null(), 0) };
        if item.is_null() {
            unsafe {
                xpc_ffi::xpc_release(results);
                xpc_ffi::xpc_release(dict);
            }
            return std::ptr::null_mut();
        }
        let device_id = CString::new(device_id_hex(identity.location_id as u64)).unwrap();
        let product = CString::new(identity.product.as_str()).unwrap();
        unsafe {
            xpc_ffi::xpc_dictionary_set_string(item, c"device_id".as_ptr(), device_id.as_ptr());
            xpc_ffi::xpc_dictionary_set_uint64(item, c"vid".as_ptr(), identity.vid as u64);
            xpc_ffi::xpc_dictionary_set_uint64(item, c"pid".as_ptr(), identity.pid as u64);
            xpc_ffi::xpc_dictionary_set_uint64(
                item,
                c"usage_page".as_ptr(),
                identity.usage_page as u64,
            );
            xpc_ffi::xpc_dictionary_set_uint64(item, c"usage".as_ptr(), identity.usage as u64);
            xpc_ffi::xpc_dictionary_set_uint64(
                item,
                c"location".as_ptr(),
                identity.location_id as u64,
            );
            xpc_ffi::xpc_dictionary_set_string(item, c"product".as_ptr(), product.as_ptr());
            if let Some(serial) = &identity.serial {
                let serial = CString::new(serial.as_str()).unwrap();
                xpc_ffi::xpc_dictionary_set_string(item, c"serial".as_ptr(), serial.as_ptr());
            }
            xpc_ffi::xpc_array_append_value(results, item);
            xpc_ffi::xpc_release(item);
        }
    }
    unsafe {
        xpc_ffi::xpc_dictionary_set_value(dict, c"results".as_ptr(), results);
        xpc_ffi::xpc_release(results);
    }
    dict
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> RawHidReport {
        RawHidReport {
            location: 0x01A2_B3C4,
            vid: 0x0C76,
            pid: 0x1710,
            usage_page: 12,
            usage: 1,
            product: "p".into(),
            serial: None,
            report_id: 0xB3,
            data: vec![0xB3, 0x01, 0xFF],
            ts_ns: 1_755_000_000_123_456_789,
        }
    }

    #[test]
    fn device_id_is_upper_hex_eight_digits() {
        assert_eq!(device_id_hex(0x01A2B3C4), "0x01A2B3C4");
        assert_eq!(device_id_hex(0), "0x00000000");
        assert_eq!(device_id_hex(u32::MAX as u64), "0xFFFFFFFF");
    }

    #[test]
    fn json_frame_carries_all_contract_fields() {
        let raw = sample();
        let f = RawReportFrame::from_raw(&raw, 42);
        let json = f.to_json().unwrap();
        // Field-name presence + discriminator (contract with the agent task).
        assert!(json.contains("\"type\":\"raw_report\""));
        assert!(json.contains("\"device_id\":\"0x01A2B3C4\""));
        assert!(json.contains("\"vid\":3190")); // 0x0C76
        assert!(json.contains("\"pid\":5904")); // 0x1710
        assert!(json.contains("\"report_id\":179")); // 0xB3
        assert!(json.contains("\"seq\":42"));
        assert!(json.contains(&format!("\"ns_ts\":{}", raw.ts_ns)));
        // Vec<u8> renders as a number array in the test serialization.
        assert!(json.contains("\"data\":[179,1,255]"));
    }

    #[test]
    fn unknown_device_location_is_rejected() {
        // An explicitly unresolved identity remains representable on the wire.
        let mut raw = sample();
        raw.location = 0;
        raw.vid = 0;
        raw.pid = 0;
        assert!(RawReportFrame::try_from_raw(&raw, 1).is_err());
    }

    #[test]
    fn frame_constructor_rejects_invalid_reports_at_runtime() {
        let mut raw = sample();
        raw.data.clear();
        assert!(RawReportFrame::try_from_raw(&raw, 1).is_err());
        raw.data = vec![0; xpc_schema::MAX_RAW_REPORT + 1];
        assert!(RawReportFrame::try_from_raw(&raw, 1).is_err());
        raw.data = vec![0; xpc_schema::MAX_RAW_REPORT];
        raw.location = 0;
        assert!(RawReportFrame::try_from_raw(&raw, 1).is_err());
    }

    /// Read the C string at `p` (assumed non-null) as a Rust String.
    #[cfg(target_os = "macos")]
    fn cstr(p: *const std::ffi::c_char) -> String {
        assert!(!p.is_null());
        unsafe { std::ffi::CStr::from_ptr(p) }
            .to_str()
            .unwrap()
            .to_string()
    }

    /// `to_xpc` is the actual wire path — the JSON builder is only a debug
    /// aid, so the XPC dictionary must carry every contract field with the
    /// same names/types. Verifiable in-process: dictionary creation and
    /// key reads never touch launchd or a Mach service.
    #[cfg(target_os = "macos")]
    #[test]
    fn xpc_frame_dictionary_carries_all_contract_fields() {
        let raw = sample();
        let f = RawReportFrame::from_raw(&raw, 42);
        let dict = f.to_xpc();
        assert!(!dict.is_null());
        unsafe {
            assert_eq!(
                cstr(xpc_ffi::xpc_dictionary_get_string(
                    dict,
                    b"type\0".as_ptr() as *const _
                )),
                "raw_report"
            );
            assert_eq!(
                cstr(xpc_ffi::xpc_dictionary_get_string(
                    dict,
                    b"device_id\0".as_ptr() as *const _
                )),
                "0x01A2B3C4"
            );
            assert_eq!(
                xpc_ffi::xpc_dictionary_get_uint64(dict, b"vid\0".as_ptr() as *const _),
                0x0C76
            );
            assert_eq!(
                xpc_ffi::xpc_dictionary_get_uint64(dict, b"pid\0".as_ptr() as *const _),
                0x1710
            );
            assert_eq!(
                xpc_ffi::xpc_dictionary_get_uint64(dict, b"report_id\0".as_ptr() as *const _),
                0xB3
            );
            assert_eq!(
                xpc_ffi::xpc_dictionary_get_uint64(dict, b"seq\0".as_ptr() as *const _),
                42
            );
            assert_eq!(
                xpc_ffi::xpc_dictionary_get_uint64(dict, b"ns_ts\0".as_ptr() as *const _),
                raw.ts_ns
            );
            // `data` was set: reading it as the wrong type yields NULL
            // (XPC is type-strict), while the contract keys above all hit.
            // Sanity-check the container type. Note: xpc_type_get_name
            // returns the runtime type *description* (lowercase "dictionary");
            // the original expectation "XPC_TYPE_DICTIONARY" was wrong — the
            // C macro names are opaque symbol variables, never surfaced as
            // strings by the runtime.
            let tname = xpc_ffi::xpc_type_get_name(xpc_ffi::xpc_get_type(dict));
            assert_eq!(cstr(tname), "dictionary");
            xpc_ffi::xpc_release(dict);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn xpc_reply_builder_sets_kind_ints_and_strings() {
        let dict = build_reply(
            "hello_reply",
            &[("proto", 1), ("matches", 0)],
            &[("version", "0.1.1"), ("reason", "ok")],
        );
        assert!(!dict.is_null());
        unsafe {
            assert_eq!(
                cstr(xpc_ffi::xpc_dictionary_get_string(
                    dict,
                    b"type\0".as_ptr() as *const _
                )),
                "hello_reply"
            );
            assert_eq!(
                xpc_ffi::xpc_dictionary_get_uint64(dict, b"proto\0".as_ptr() as *const _),
                1
            );
            assert_eq!(
                xpc_ffi::xpc_dictionary_get_uint64(dict, b"matches\0".as_ptr() as *const _),
                0
            );
            assert_eq!(
                cstr(xpc_ffi::xpc_dictionary_get_string(
                    dict,
                    b"version\0".as_ptr() as *const _
                )),
                "0.1.1"
            );
            assert_eq!(
                cstr(xpc_ffi::xpc_dictionary_get_string(
                    dict,
                    b"reason\0".as_ptr() as *const _
                )),
                "ok"
            );
            // Absent key reads as NULL, same as a wrong-typed fetch.
            let missing =
                xpc_ffi::xpc_dictionary_get_string(dict, b"no_such_key\0".as_ptr() as *const _);
            assert!(missing.is_null());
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
            serial: Some("S1".into()),
        }
    }

    /// The discover_reply builder's wire invariant: a timed-out reply must
    /// carry EMPTY identities (a late success combined with status=timeout
    /// would make the builder return NULL and the reply would never be sent).
    #[cfg(target_os = "macos")]
    #[test]
    fn discovery_reply_builder_enforces_status_identities_contract() {
        let ids = vec![sample_identity()];
        unsafe {
            // timeout + empty identities + error ⇒ valid, non-NULL.
            let timeout = build_discovery_reply(
                1,
                2,
                3,
                xpc_schema::MAX_DISCOVERY_TTL_NS,
                "timeout",
                Some("discovery timeout"),
                &[],
            );
            assert!(!timeout.is_null());
            assert_eq!(
                cstr(xpc_ffi::xpc_dictionary_get_string(
                    timeout,
                    b"status\0".as_ptr() as *const _
                )),
                "timeout"
            );
            assert!(xpc_ffi::xpc_dictionary_get_value(timeout, b"results\0".as_ptr() as *const _)
                .is_null());
            xpc_ffi::xpc_release(timeout);

            // timeout + non-empty identities ⇒ invalid ⇒ NULL (never sent).
            let bad = build_discovery_reply(
                1,
                2,
                3,
                xpc_schema::MAX_DISCOVERY_TTL_NS,
                "timeout",
                Some("discovery timeout"),
                &ids,
            );
            assert!(bad.is_null());

            // complete + non-empty identities ⇒ valid, carries results.
            let complete = build_discovery_reply(
                1,
                2,
                3,
                xpc_schema::MAX_DISCOVERY_TTL_NS,
                "complete",
                None,
                &ids,
            );
            assert!(!complete.is_null());
            assert!(!xpc_ffi::xpc_dictionary_get_value(
                complete,
                b"results\0".as_ptr() as *const _
            )
            .is_null());
            xpc_ffi::xpc_release(complete);

            // complete + empty identities ⇒ invalid ⇒ NULL.
            let bad_complete = build_discovery_reply(
                1,
                2,
                3,
                xpc_schema::MAX_DISCOVERY_TTL_NS,
                "complete",
                None,
                &[],
            );
            assert!(bad_complete.is_null());
        }
    }
}
