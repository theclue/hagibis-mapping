//! Device list for the `TrustList` / `EngineStatus` RPCs.
//!
//! Platform-neutral: rendered from the config's `[[device.seize]]` entries
//! plus the TOFU runtime observations. On Windows the pinned identity also
//! carries the SetupAPI container id and the RawInput interface path, which
//! are surfaced here so clients can show exactly what would be seized.

use serde_json::{Value, json};

use super::Shared;
use super::tofu::{self, DeviceKey};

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
        // macOS pins on the USB location id; Windows pins on the container
        // id + interface path. Either way an entry without a complete pin
        // has no stable device id and is skipped here.
        let loc = ident.location_id_u64().filter(|loc| *loc != 0);
        #[cfg(windows)]
        let has_win_pin = ident
            .container_id
            .as_deref()
            .is_some_and(|s| !s.is_empty())
            && ident
                .interface_id
                .as_deref()
                .is_some_and(|s| !s.is_empty());
        #[cfg(not(windows))]
        let has_win_pin = false;
        if loc.is_none() && !has_win_pin {
            continue;
        }
        let id = match loc {
            Some(loc) => DeviceKey { vid, pid, location: loc }.id_string(),
            None => format!(
                "win:{:04x}:{:04x}:{}:{}",
                vid,
                pid,
                ident.container_id.as_deref().unwrap_or(""),
                ident.interface_id.as_deref().unwrap_or("")
            ),
        };
        let name = ident
            .product
            .clone()
            .unwrap_or_else(|| format!("{:04X}:{:04X}", vid, pid));
        let mut entry = json!({
            "device_id": id.clone(),
            "name": name,
            "pinned": ident.trust == Trust::Pinned,
            "blocked": ident.trust == Trust::Blocked,
            "entry": i,
            "trust": format!("{:?}", ident.trust).to_lowercase(),
        });
        if let Some(loc) = loc {
            entry["location"] = json!(tofu::location_hex(loc));
        }
        if let Some(cid) = &ident.container_id {
            entry["container_id"] = json!(cid);
        }
        if let Some(iid) = &ident.interface_id {
            entry["interface_id"] = json!(iid);
        }
        out.push(entry);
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
