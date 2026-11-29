//! Transport-neutral contract for the daemon/agent XPC messages.
//!
//! This module deliberately validates JSON-shaped values only.  XPC adapters
//! can translate their native objects to `serde_json::Value` without making
//! the contract depend on libxpc.

use std::collections::BTreeSet;

use serde_json::Value;

pub const PROTOCOL: &str = "1.1";
pub const MAX_TYPE: usize = 32;
pub const MAX_PROTO: usize = 16;
pub const MAX_VERSION: usize = 64;
pub const MAX_ERROR: usize = 256;
pub const MAX_SEIZE_CONFIG: usize = 4096;
pub const MAX_RAW_REPORT: usize = 4096;
pub const MAX_IDENTITY_STRING: usize = 256;
// Single source of truth lives in protocol.rs; re-exported here because the
// daemon and agent reference it as `xpc_schema::MAX_DISCOVERY_RESULTS`.
pub use crate::protocol::MAX_DISCOVERY_RESULTS;
pub const MAX_DISCOVERY_TTL_NS: u64 = 30_000_000_000;

pub const TYPE_HELLO: &str = "hello";
pub const TYPE_STATUS: &str = "status";
pub const TYPE_SEIZE_SET: &str = "seize_set";
pub const TYPE_RELEASE: &str = "release";
pub const TYPE_HELLO_REPLY: &str = "hello_reply";
pub const TYPE_STATUS_REPLY: &str = "status_reply";
pub const TYPE_SEIZE_SET_REPLY: &str = "seize_set_reply";
pub const TYPE_RELEASE_REPLY: &str = "release_reply";
pub const TYPE_ERROR: &str = "error";
pub const TYPE_RAW_REPORT: &str = "raw_report";
pub const TYPE_DISCOVER: &str = "discover";
pub const TYPE_DISCOVER_REPLY: &str = "discover_reply";
pub const TYPE_DISCOVER_EVENT: &str = "discover_event";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueKind {
    String,
    UInt64,
    UInt32,
    UInt16,
    UInt8,
    BoolInt,
    Bytes,
    Object,
    Array,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    pub name: &'static str,
    pub kind: ValueKind,
    pub required: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageSchema {
    pub name: &'static str,
    pub fields: &'static [Field],
}

const REQUEST_COMMON: &[Field] = &[
    Field {
        name: "type",
        kind: ValueKind::String,
        required: true,
    },
    Field {
        name: "id",
        kind: ValueKind::UInt64,
        required: true,
    },
];
const HELLO: &[Field] = &[
    Field {
        name: "type",
        kind: ValueKind::String,
        required: true,
    },
    Field {
        name: "id",
        kind: ValueKind::UInt64,
        required: true,
    },
    Field {
        name: "proto",
        kind: ValueKind::String,
        required: true,
    },
];
const SEIZE_SET: &[Field] = &[
    Field {
        name: "type",
        kind: ValueKind::String,
        required: true,
    },
    Field {
        name: "id",
        kind: ValueKind::UInt64,
        required: true,
    },
    Field {
        name: "config",
        kind: ValueKind::String,
        required: true,
    },
];
const REPLY_COMMON: &[Field] = &[
    Field {
        name: "type",
        kind: ValueKind::String,
        required: true,
    },
    Field {
        name: "id",
        kind: ValueKind::UInt64,
        required: true,
    },
    Field {
        name: "ok",
        kind: ValueKind::BoolInt,
        required: true,
    },
];
const HELLO_REPLY: &[Field] = &[
    Field {
        name: "type",
        kind: ValueKind::String,
        required: true,
    },
    Field {
        name: "id",
        kind: ValueKind::UInt64,
        required: true,
    },
    Field {
        name: "ok",
        kind: ValueKind::BoolInt,
        required: true,
    },
    Field {
        name: "proto",
        kind: ValueKind::String,
        required: false,
    },
    Field {
        name: "version",
        kind: ValueKind::String,
        required: false,
    },
    Field {
        name: "euid",
        kind: ValueKind::UInt32,
        required: false,
    },
    Field {
        name: "console_uid",
        kind: ValueKind::UInt32,
        required: false,
    },
    Field {
        name: "seize_active",
        kind: ValueKind::BoolInt,
        required: false,
    },
    Field {
        name: "error",
        kind: ValueKind::String,
        required: false,
    },
];
const STATUS_REPLY: &[Field] = &[
    Field {
        name: "type",
        kind: ValueKind::String,
        required: true,
    },
    Field {
        name: "id",
        kind: ValueKind::UInt64,
        required: true,
    },
    Field {
        name: "ok",
        kind: ValueKind::BoolInt,
        required: true,
    },
    Field {
        name: "error",
        kind: ValueKind::String,
        required: false,
    },
    Field {
        name: "console_uid",
        kind: ValueKind::UInt32,
        required: false,
    },
    Field {
        name: "agent_connected",
        kind: ValueKind::BoolInt,
        required: false,
    },
    Field {
        name: "seize_state",
        kind: ValueKind::UInt8,
        required: false,
    },
    Field {
        name: "captured",
        kind: ValueKind::UInt64,
        required: false,
    },
    Field {
        name: "forwarded",
        kind: ValueKind::UInt64,
        required: false,
    },
    Field {
        name: "dropped_no_console_agent",
        kind: ValueKind::UInt64,
        required: false,
    },
    Field {
        name: "raw_queue_lost",
        kind: ValueKind::UInt64,
        required: false,
    },
    Field {
        name: "rejected_low_uid",
        kind: ValueKind::UInt64,
        required: false,
    },
    Field {
        name: "evictions",
        kind: ValueKind::UInt64,
        required: false,
    },
    Field {
        name: "policy_rejects",
        kind: ValueKind::UInt64,
        required: false,
    },
    Field {
        name: "send_errors",
        kind: ValueKind::UInt64,
        required: false,
    },
    Field {
        name: "seize_opens",
        kind: ValueKind::UInt64,
        required: false,
    },
    Field {
        name: "seize_failures",
        kind: ValueKind::UInt64,
        required: false,
    },
    Field {
        name: "grace_left_s",
        kind: ValueKind::UInt64,
        required: false,
    },
];
const SET_REPLY: &[Field] = &[
    Field {
        name: "type",
        kind: ValueKind::String,
        required: true,
    },
    Field {
        name: "id",
        kind: ValueKind::UInt64,
        required: true,
    },
    Field {
        name: "ok",
        kind: ValueKind::BoolInt,
        required: true,
    },
    Field {
        name: "matches",
        kind: ValueKind::UInt8,
        required: false,
    },
    Field {
        name: "error",
        kind: ValueKind::String,
        required: false,
    },
];
const RAW_REPORT: &[Field] = &[
    Field {
        name: "type",
        kind: ValueKind::String,
        required: true,
    },
    Field {
        name: "device_id",
        kind: ValueKind::String,
        required: true,
    },
    Field {
        name: "vid",
        kind: ValueKind::UInt16,
        required: true,
    },
    Field {
        name: "pid",
        kind: ValueKind::UInt16,
        required: true,
    },
    Field {
        name: "usage_page",
        kind: ValueKind::UInt16,
        required: true,
    },
    Field {
        name: "usage",
        kind: ValueKind::UInt16,
        required: true,
    },
    Field {
        name: "location",
        kind: ValueKind::UInt32,
        required: true,
    },
    Field {
        name: "product",
        kind: ValueKind::String,
        required: true,
    },
    Field {
        name: "serial",
        kind: ValueKind::String,
        required: false,
    },
    Field {
        name: "report_id",
        kind: ValueKind::UInt8,
        required: true,
    },
    Field {
        name: "seq",
        kind: ValueKind::UInt64,
        required: true,
    },
    Field {
        name: "ns_ts",
        kind: ValueKind::UInt64,
        required: true,
    },
    Field {
        name: "data",
        kind: ValueKind::Bytes,
        required: true,
    },
];

const DISCOVER: &[Field] = &[
    Field {
        name: "type",
        kind: ValueKind::String,
        required: true,
    },
    Field {
        name: "id",
        kind: ValueKind::UInt64,
        required: true,
    },
    Field {
        name: "selector",
        kind: ValueKind::Object,
        required: true,
    },
];
const DISCOVER_RESULT: &[Field] = &[
    Field {
        name: "type",
        kind: ValueKind::String,
        required: true,
    },
    Field {
        name: "id",
        kind: ValueKind::UInt64,
        required: true,
    },
    Field {
        name: "discovery_id",
        kind: ValueKind::UInt64,
        required: true,
    },
    Field {
        name: "lease_id",
        kind: ValueKind::UInt64,
        required: true,
    },
    Field {
        name: "lease_ttl_ns",
        kind: ValueKind::UInt64,
        required: true,
    },
    Field {
        name: "status",
        kind: ValueKind::String,
        required: true,
    },
    Field {
        name: "results",
        kind: ValueKind::Array,
        required: false,
    },
    Field {
        name: "error",
        kind: ValueKind::String,
        required: false,
    },
];

pub const SCHEMAS: &[MessageSchema] = &[
    MessageSchema {
        name: TYPE_HELLO,
        fields: HELLO,
    },
    MessageSchema {
        name: TYPE_STATUS,
        fields: REQUEST_COMMON,
    },
    MessageSchema {
        name: TYPE_SEIZE_SET,
        fields: SEIZE_SET,
    },
    MessageSchema {
        name: TYPE_RELEASE,
        fields: REQUEST_COMMON,
    },
    MessageSchema {
        name: TYPE_HELLO_REPLY,
        fields: HELLO_REPLY,
    },
    MessageSchema {
        name: TYPE_STATUS_REPLY,
        fields: STATUS_REPLY,
    },
    MessageSchema {
        name: TYPE_SEIZE_SET_REPLY,
        fields: SET_REPLY,
    },
    MessageSchema {
        name: TYPE_RELEASE_REPLY,
        fields: REPLY_COMMON,
    },
    MessageSchema {
        name: TYPE_ERROR,
        fields: REPLY_COMMON,
    },
    MessageSchema {
        name: TYPE_RAW_REPORT,
        fields: RAW_REPORT,
    },
    MessageSchema {
        name: TYPE_DISCOVER,
        fields: DISCOVER,
    },
    MessageSchema {
        name: TYPE_DISCOVER_REPLY,
        fields: DISCOVER_RESULT,
    },
    MessageSchema {
        name: TYPE_DISCOVER_EVENT,
        fields: DISCOVER_RESULT,
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidationError {
    NotObject,
    MissingKey(&'static str),
    ExtraKey(String),
    WrongKind { key: String, expected: ValueKind },
    Oversized { key: String, max: usize },
    InvalidValue(String),
    UnknownMessage(String),
}

fn schema(name: &str) -> Result<&'static MessageSchema, ValidationError> {
    SCHEMAS
        .iter()
        .find(|s| s.name == name)
        .ok_or_else(|| ValidationError::UnknownMessage(name.into()))
}
fn string<'a>(v: &'a Value, key: &str, max: usize) -> Result<&'a str, ValidationError> {
    let s = v.as_str().ok_or_else(|| ValidationError::WrongKind {
        key: key.into(),
        expected: ValueKind::String,
    })?;
    if s.is_empty() || s.len() > max {
        return Err(ValidationError::Oversized {
            key: key.into(),
            max,
        });
    }
    if s.as_bytes().contains(&0) {
        return Err(ValidationError::InvalidValue(format!(
            "{key} contains interior NUL"
        )));
    }
    Ok(s)
}
fn uint(v: &Value, key: &str, max: u64, kind: ValueKind) -> Result<u64, ValidationError> {
    let n = v.as_u64().ok_or_else(|| ValidationError::WrongKind {
        key: key.into(),
        expected: kind,
    })?;
    if n > max {
        return Err(ValidationError::InvalidValue(format!("{key} out of range")));
    }
    Ok(n)
}

fn selector(value: &Value) -> Result<(), ValidationError> {
    let object = value
        .as_object()
        .ok_or_else(|| ValidationError::WrongKind {
            key: "selector".into(),
            expected: ValueKind::Object,
        })?;
    let expected = ["vid", "pid", "usage_page", "usage"];
    if let Some(key) = object.keys().find(|key| !expected.contains(&key.as_str())) {
        return Err(ValidationError::ExtraKey(key.clone()));
    }
    for key in expected {
        let value = object.get(key).ok_or(ValidationError::MissingKey(key))?;
        let n = uint(value, key, u16::MAX as u64, ValueKind::UInt16)?;
        if n == 0 {
            return Err(ValidationError::InvalidValue(format!(
                "{key} must be nonzero"
            )));
        }
    }
    Ok(())
}

fn discovery_identity(value: &Value) -> Result<(), ValidationError> {
    let object = value
        .as_object()
        .ok_or_else(|| ValidationError::WrongKind {
            key: "results".into(),
            expected: ValueKind::Object,
        })?;
    let required = [
        "device_id",
        "vid",
        "pid",
        "usage_page",
        "usage",
        "location",
        "product",
    ];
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
    if let Some(key) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(ValidationError::ExtraKey(key.clone()));
    }
    for key in required {
        if !object.contains_key(key) {
            return Err(ValidationError::MissingKey(key));
        }
    }
    let device_id = string(
        object
            .get("device_id")
            .ok_or(ValidationError::MissingKey("device_id"))?,
        "device_id",
        10,
    )?;
    if !canonical_device_id(device_id) {
        return Err(ValidationError::InvalidValue(
            "device_id is not canonical".into(),
        ));
    }
    for key in ["vid", "pid", "usage_page", "usage"] {
        let v = object.get(key).ok_or(ValidationError::MissingKey(key))?;
        uint(v, key, u16::MAX as u64, ValueKind::UInt16)?;
    }
    let location = uint(
        object
            .get("location")
            .ok_or(ValidationError::MissingKey("location"))?,
        "location",
        u32::MAX as u64,
        ValueKind::UInt32,
    )?;
    if location == 0 {
        return Err(ValidationError::InvalidValue(
            "location must be nonzero".into(),
        ));
    }
    string(
        object
            .get("product")
            .ok_or(ValidationError::MissingKey("product"))?,
        "product",
        MAX_IDENTITY_STRING,
    )?;
    if let Some(serial) = object.get("serial") {
        string(serial, "serial", MAX_IDENTITY_STRING)?;
    }
    if !raw_report_device_id_matches(device_id, location as u32) {
        return Err(ValidationError::InvalidValue(
            "device_id does not match location".into(),
        ));
    }
    Ok(())
}

pub fn canonical_device_id(s: &str) -> bool {
    s.len() == 10
        && s.as_bytes()[0..2] == *b"0x"
        && s[2..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
}
pub fn raw_report_device_id_matches(device_id: &str, location: u32) -> bool {
    device_id == format!("0x{location:08X}")
}
pub fn bounded_config(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_SEIZE_CONFIG
}
pub fn bounded_raw_report(data: &[u8]) -> bool {
    !data.is_empty() && data.len() <= MAX_RAW_REPORT
}

pub fn validate(value: &Value) -> Result<&'static MessageSchema, ValidationError> {
    let object = value.as_object().ok_or(ValidationError::NotObject)?;
    let name = object
        .get("type")
        .and_then(Value::as_str)
        .ok_or(ValidationError::MissingKey("type"))?;
    let descriptor = schema(name)?;
    let allowed: BTreeSet<_> = descriptor.fields.iter().map(|f| f.name).collect();
    if let Some(key) = object.keys().find(|k| !allowed.contains(k.as_str())) {
        return Err(ValidationError::ExtraKey(key.clone()));
    }
    for field in descriptor.fields.iter().filter(|f| f.required) {
        if !object.contains_key(field.name) {
            return Err(ValidationError::MissingKey(field.name));
        }
    }
    for field in descriptor.fields {
        let Some(v) = object.get(field.name) else {
            continue;
        };
        match field.kind {
            ValueKind::String => {
                let max = match field.name {
                    "type" => MAX_TYPE,
                    "proto" => MAX_PROTO,
                    "version" => MAX_VERSION,
                    "error" => MAX_ERROR,
                    "device_id" => 10,
                    "config" => MAX_SEIZE_CONFIG,
                    "product" | "serial" => MAX_IDENTITY_STRING,
                    _ => MAX_VERSION,
                };
                let s = string(v, field.name, max)?;
                if field.name == "device_id" && !canonical_device_id(s) {
                    return Err(ValidationError::InvalidValue(
                        "device_id is not canonical".into(),
                    ));
                }
            }
            ValueKind::UInt64 => {
                let n = uint(v, field.name, u64::MAX, field.kind)?;
                if field.name == "id" && n == 0 {
                    return Err(ValidationError::InvalidValue("id must be nonzero".into()));
                }
            }
            ValueKind::UInt32 => {
                let n = uint(v, field.name, u32::MAX as u64, field.kind)?;
                if field.name == "location" && n == 0 {
                    return Err(ValidationError::InvalidValue(
                        "location must be nonzero".into(),
                    ));
                }
            }
            ValueKind::UInt16 => {
                let n = uint(v, field.name, u16::MAX as u64, field.kind)?;
                if matches!(field.name, "vid" | "pid" | "usage_page" | "usage") && n == 0 {
                    return Err(ValidationError::InvalidValue(format!(
                        "{} must be nonzero",
                        field.name
                    )));
                }
            }
            ValueKind::UInt8 => {
                uint(v, field.name, u8::MAX as u64, field.kind)?;
            }
            ValueKind::BoolInt => {
                // uint(.., max = 1) already rejects n > 1.
                uint(v, field.name, 1, field.kind)?;
            }
            ValueKind::Bytes => {
                let a = v.as_array().ok_or_else(|| ValidationError::WrongKind {
                    key: field.name.into(),
                    expected: field.kind,
                })?;
                if a.is_empty()
                    || a.len() > MAX_RAW_REPORT
                    || a.iter().any(|b| b.as_u64().is_none_or(|n| n > 255))
                {
                    return Err(ValidationError::InvalidValue(
                        "raw report bytes out of range".into(),
                    ));
                }
            }
            ValueKind::Object => {
                if field.name == "selector" {
                    selector(v)?;
                } else {
                    v.as_object().ok_or_else(|| ValidationError::WrongKind {
                        key: field.name.into(),
                        expected: field.kind,
                    })?;
                }
            }
            ValueKind::Array => {
                v.as_array().ok_or_else(|| ValidationError::WrongKind {
                    key: field.name.into(),
                    expected: field.kind,
                })?;
            }
        }
    }
    if name == TYPE_HELLO && object.get("proto").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err(ValidationError::InvalidValue(
            "proto must match protocol".into(),
        ));
    }
    if name == TYPE_RAW_REPORT {
        let location = object
            .get("location")
            .ok_or(ValidationError::MissingKey("location"))?
            .as_u64()
            .ok_or_else(|| ValidationError::WrongKind {
                key: "location".into(),
                expected: ValueKind::UInt32,
            })?;
        let device_id = object
            .get("device_id")
            .ok_or(ValidationError::MissingKey("device_id"))?
            .as_str()
            .ok_or_else(|| ValidationError::WrongKind {
                key: "device_id".into(),
                expected: ValueKind::String,
            })?;
        if !raw_report_device_id_matches(device_id, location as u32) {
            return Err(ValidationError::InvalidValue(
                "device_id does not match location".into(),
            ));
        }
        let seq = object
            .get("seq")
            .ok_or(ValidationError::MissingKey("seq"))?
            .as_u64()
            .ok_or_else(|| ValidationError::WrongKind {
                key: "seq".into(),
                expected: ValueKind::UInt64,
            })?;
        if seq == 0 {
            return Err(ValidationError::InvalidValue("seq must be nonzero".into()));
        }
    }
    if matches!(name, TYPE_DISCOVER_REPLY | TYPE_DISCOVER_EVENT) {
        let status = object
            .get("status")
            .ok_or(ValidationError::MissingKey("status"))?
            .as_str()
            .ok_or_else(|| ValidationError::WrongKind {
                key: "status".into(),
                expected: ValueKind::String,
            })?;
        if !matches!(status, "complete" | "error" | "timeout") {
            return Err(ValidationError::InvalidValue(
                "invalid discovery status".into(),
            ));
        }
        let ttl = object
            .get("lease_ttl_ns")
            .ok_or(ValidationError::MissingKey("lease_ttl_ns"))?
            .as_u64()
            .ok_or_else(|| ValidationError::WrongKind {
                key: "lease_ttl_ns".into(),
                expected: ValueKind::UInt64,
            })?;
        if !(1..=MAX_DISCOVERY_TTL_NS).contains(&ttl) {
            return Err(ValidationError::InvalidValue(
                "lease TTL out of range".into(),
            ));
        }
        let results = object.get("results").and_then(Value::as_array);
        if status == "complete" {
            let results = results.ok_or(ValidationError::MissingKey("results"))?;
            if results.is_empty() {
                return Err(ValidationError::InvalidValue(
                    "complete discovery requires results".into(),
                ));
            }
            if results.len() > MAX_DISCOVERY_RESULTS {
                return Err(ValidationError::Oversized {
                    key: "results".into(),
                    max: MAX_DISCOVERY_RESULTS,
                });
            }
            for result in results {
                discovery_identity(result)?;
            }
            if object.contains_key("error") {
                return Err(ValidationError::InvalidValue(
                    "complete discovery cannot contain error".into(),
                ));
            }
        } else {
            // The field loop above already rejected a non-array "results",
            // so `results.is_some()` is equivalent to the key being present.
            if results.is_some() {
                return Err(ValidationError::InvalidValue(
                    "failed discovery cannot contain results".into(),
                ));
            }
            if !object.contains_key("error") {
                return Err(ValidationError::MissingKey("error"));
            }
        }
    }
    if matches!(name, TYPE_DISCOVER_REPLY | TYPE_DISCOVER_EVENT) {
        for key in ["id", "discovery_id", "lease_id"] {
            let n = object
                .get(key)
                .ok_or(ValidationError::MissingKey(key))?
                .as_u64()
                .ok_or_else(|| ValidationError::WrongKind {
                    key: key.into(),
                    expected: ValueKind::UInt64,
                })?;
            if n == 0 {
                return Err(ValidationError::InvalidValue(
                    "discovery IDs must be nonzero".into(),
                ));
            }
        }
    }
    if matches!(
        name,
        TYPE_HELLO_REPLY
            | TYPE_STATUS_REPLY
            | TYPE_SEIZE_SET_REPLY
            | TYPE_RELEASE_REPLY
            | TYPE_ERROR
    ) {
        let ok = object.get("ok").and_then(Value::as_u64).unwrap_or(2);
        if ok == 1 && object.contains_key("error") {
            return Err(ValidationError::InvalidValue(
                "success reply cannot contain error".into(),
            ));
        }
        if ok == 0 && !object.contains_key("error") {
            return Err(ValidationError::MissingKey("error"));
        }
    }
    Ok(descriptor)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn valid(t: &str) -> Value {
        serde_json::from_str(t).unwrap()
    }
    #[test]
    fn table_names_and_limits_are_authoritative() {
        assert_eq!(SCHEMAS.len(), 13);
        // MAX_DISCOVERY_RESULTS is defined once in protocol.rs and re-exported.
        assert_eq!(MAX_DISCOVERY_RESULTS, 8);
        assert_eq!(MAX_DISCOVERY_RESULTS, crate::protocol::MAX_DISCOVERY_RESULTS);
        assert!(bounded_config(&"x".repeat(MAX_SEIZE_CONFIG)));
        assert!(!bounded_config(&"x".repeat(MAX_SEIZE_CONFIG + 1)));
        assert!(bounded_raw_report(&vec![0; MAX_RAW_REPORT]));
        assert!(!bounded_raw_report(&vec![0; MAX_RAW_REPORT + 1]));
    }
    #[test]
    fn requests_are_exact_and_typed() {
        assert!(validate(&valid(r#"{"type":"hello","id":1,"proto":"1.1"}"#)).is_ok());
        for s in [
            r#"{"type":"hello","id":0,"proto":"1.0"}"#,
            r#"{"type":"hello","id":1,"proto":"1"}"#,
            r#"{"type":"status","id":1,"extra":true}"#,
            r#"{"type":"status","id":1.5}"#,
        ] {
            assert!(validate(&valid(s)).is_err());
        }
    }
    #[test]
    fn replies_require_matching_error_shape() {
        assert!(validate(&valid(r#"{"type":"release_reply","id":1,"ok":1}"#)).is_ok());
        assert!(validate(&valid(r#"{"type":"release_reply","id":1,"ok":0}"#)).is_err());
        assert!(
            validate(&valid(
                r#"{"type":"release_reply","id":1,"ok":1,"error":"x"}"#
            ))
            .is_err()
        );
    }
    #[test]
    fn raw_report_boundaries_and_canonical_id() {
        let mut v = valid(
            r#"{"type":"raw_report","device_id":"0x00000001","vid":1,"pid":65535,"usage_page":1,"usage":1,"location":1,"product":"p","report_id":255,"seq":1,"ns_ts":1,"data":[0]}"#,
        );
        assert!(validate(&v).is_ok());
        v["device_id"] = Value::String("0x00000002".into());
        assert!(validate(&v).is_err());
        v["device_id"] = Value::String("0x00000001".into());
        v["device_id"] = Value::String("0X00000000".into());
        assert!(validate(&v).is_err());
        v["device_id"] = Value::String("0x00000001".into());
        v["data"] = Value::Array(vec![Value::from(0); MAX_RAW_REPORT]);
        assert!(validate(&v).is_ok());
        v["data"] = Value::Array(vec![Value::from(0); MAX_RAW_REPORT + 1]);
        assert!(validate(&v).is_err());
    }

    #[test]
    fn raw_report_device_id_requires_canonical_case_and_width() {
        assert!(raw_report_device_id_matches("0x00ABCDEF", 0x00ABCDEF));
        assert!(!raw_report_device_id_matches("0x00abcdef", 0x00ABCDEF));
        assert!(!raw_report_device_id_matches("0xABCDEF", 0x00ABCDEF));
        assert!(!raw_report_device_id_matches("0X00ABCDEF", 0x00ABCDEF));
    }

    #[test]
    fn discover_request_has_only_discovery_selector_fields() {
        assert!(validate(&valid(r#"{"type":"discover","id":1,"selector":{"vid":1,"pid":2,"usage_page":3,"usage":4}}"#)).is_ok());
        for extra in ["location", "product", "lease_ttl_ns"] {
            let value = format!(
                r#"{{"type":"discover","id":1,"selector":{{"vid":1,"pid":2,"usage_page":3,"usage":4,"{extra}":1}}}}"#
            );
            assert!(
                validate(&valid(&value)).is_err(),
                "{extra} must be forbidden"
            );
        }
    }

    #[test]
    fn discovery_result_requires_nonzero_location_and_matching_id() {
        let mut value = valid(
            r#"{"type":"discover_reply","id":1,"discovery_id":2,"lease_id":3,"lease_ttl_ns":4,"status":"complete","results":[{"device_id":"0x00000001","vid":1,"pid":2,"usage_page":3,"usage":4,"location":1,"product":"p"}]}"#,
        );
        assert!(validate(&value).is_ok());
        value["results"][0]["location"] = Value::from(0);
        assert!(validate(&value).is_err());
        value["results"][0]["location"] = Value::from(2);
        assert!(validate(&value).is_err());
        value["results"][0]["location"] = Value::from(1);
        value["results"][0]["device_id"] = Value::String("0x00000000".into());
        assert!(validate(&value).is_err());
        value["results"][0]["device_id"] = Value::String("0x00000001".into());
        value["lease_ttl_ns"] = Value::from(0);
        assert!(validate(&value).is_err());
        value["lease_ttl_ns"] = Value::from(4);
        value["discovery_id"] = Value::from(0);
        assert!(validate(&value).is_err());
    }

    #[test]
    fn discovery_results_are_capped_at_eight() {
        let identity = valid(
            r#"{"device_id":"0x00000001","vid":1,"pid":2,"usage_page":3,"usage":4,"location":1,"product":"p"}"#,
        );
        let mut results = vec![identity; MAX_DISCOVERY_RESULTS + 1];
        let value = serde_json::json!({"type":"discover_reply","id":1,"discovery_id":2,"lease_id":3,"lease_ttl_ns":4,"status":"complete","results":results});
        assert!(validate(&value).is_err());
    }

    #[test]
    fn discovery_identity_missing_required_key_errors_without_panicking() {
        let base = valid(
            r#"{"device_id":"0x00000001","vid":1,"pid":2,"usage_page":3,"usage":4,"location":1,"product":"p"}"#,
        );
        for key in [
            "device_id",
            "vid",
            "pid",
            "usage_page",
            "usage",
            "location",
            "product",
        ] {
            let mut v = base.clone();
            v.as_object_mut().unwrap().remove(key);
            assert!(
                discovery_identity(&v).is_err(),
                "missing {key} must produce an error, not a panic"
            );
        }
    }

    #[test]
    fn raw_report_missing_or_wrong_kind_keys_error_without_panicking() {
        let raw = valid(
            r#"{"type":"raw_report","device_id":"0x00000001","vid":1,"pid":65535,"usage_page":1,"usage":1,"location":1,"product":"p","report_id":255,"seq":1,"ns_ts":1,"data":[0]}"#,
        );
        assert!(validate(&raw).is_ok());
        for key in ["device_id", "location", "seq", "data"] {
            let mut v = raw.clone();
            v.as_object_mut().unwrap().remove(key);
            assert!(
                validate(&v).is_err(),
                "raw_report missing {key} must error, not panic"
            );
        }
        // Wrong-kind values must surface as validation errors, never panics.
        let mut v = raw.clone();
        v["location"] = Value::String("x".into());
        assert!(matches!(
            validate(&v),
            Err(ValidationError::WrongKind { .. })
        ));
        let mut v = raw.clone();
        v["seq"] = Value::Bool(true);
        assert!(validate(&v).is_err());
    }

    #[test]
    fn discover_reply_missing_keys_error_without_panicking() {
        let base = valid(
            r#"{"type":"discover_reply","id":1,"discovery_id":2,"lease_id":3,"lease_ttl_ns":4,"status":"complete","results":[{"device_id":"0x00000001","vid":1,"pid":2,"usage_page":3,"usage":4,"location":1,"product":"p"}]}"#,
        );
        assert!(validate(&base).is_ok());
        for key in [
            "type",
            "id",
            "discovery_id",
            "lease_id",
            "lease_ttl_ns",
            "status",
            "results",
        ] {
            let mut v = base.clone();
            v.as_object_mut().unwrap().remove(key);
            assert!(
                validate(&v).is_err(),
                "discover_reply missing {key} must error, not panic"
            );
        }
        // Failed status without results must require an error message.
        let mut v = base.clone();
        v["status"] = Value::String("error".into());
        v.as_object_mut().unwrap().remove("results");
        assert!(validate(&v).is_err(), "error status requires error field");
        v["error"] = Value::String("boom".into());
        assert!(validate(&v).is_ok());
    }
}
