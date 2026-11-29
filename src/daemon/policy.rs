//! Runtime `seize_set` policy validation.
//!
//! The daemon is compiled with a fixed allowlist of match tuples. An agent
//! (per-user process → potentially compromised) can only ever steer the
//! seize towards entries already on that list; anything else is rejected.
//! Without this gate, the set RPC would let a rogue agent seize arbitrary
//! HID devices system-wide (DoS / input-capture).
//!
//! Allowlist matrix (ratified): VID:PID ∈ {(0x05AC,0x029C), (0x0C76,0x1710)}
//! × usage (page,usage) ∈ {(1,6), (12,1)}. The third-party hub pair
//! additionally requires its exact USB product string "UC-1102AG" (mirrors
//! the defense-in-depth 5-key dictionary in `seize.rs`). Apple selectors do
//! not use the product field for this requirement.

use serde::Deserialize;
use std::collections::HashSet;

use crate::backend::macos::seize::{DiscoverySelector, PinnedSeizeMatch};

/// Canonical external-hub product string (the only one ever honored).
pub const HUB_PRODUCT: &str = "UC-1102AG";

/// Hard cap on one seize set — the hub needs ≤3 dicts; more is abuse.
pub const MAX_MATCHES: usize = 8;

/// Wire form of the `seize_set` RPC "config" payload.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeizeConfig {
    pub matches: Vec<MatchEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatchEntry {
    pub vid: u64,
    pub pid: u64,
    pub usage_page: u64,
    pub usage: u64,
    #[serde(default)]
    pub location: Option<u64>,
    #[serde(default)]
    pub product: Option<String>,
}

fn allowed_pair(vid: u64, pid: u64) -> bool {
    matches!((vid, pid), (0x05AC, 0x029C) | (0x0C76, 0x1710))
}

fn allowed_usage(page: u64, usage: u64) -> bool {
    matches!((page, usage), (1, 6) | (12, 1))
}

/// Validate an agent-supplied config against the compiled allowlist.
///
/// Returns the concrete `Vec<SeizeMatch>` to apply. An EMPTY match set is
/// rejected here (the only caller, the daemon's `seize_set` handler, treats
/// empty as ambiguous): the agent stops the seize via the dedicated `release`
/// RPC instead. Errors are self-contained strings safe to echo back over XPC.
pub fn validate_seize_config(json: &str) -> Result<Vec<PinnedSeizeMatch>, String> {
    let cfg: SeizeConfig =
        serde_json::from_str(json).map_err(|e| format!("config parse error: {e}"))?;
    if cfg.matches.is_empty() {
        return Err("empty match set — use release instead".to_string());
    }
    if cfg.matches.len() > MAX_MATCHES {
        return Err(format!("too many matches (max {MAX_MATCHES})"));
    }
    let mut out = Vec::with_capacity(cfg.matches.len());
    let mut seen = HashSet::with_capacity(cfg.matches.len());
    for (i, m) in cfg.matches.iter().enumerate() {
        let tag = format!("match[{i}]");
        if !allowed_pair(m.vid, m.pid) {
            return Err(format!("{tag}: vid/pid not in allowlist"));
        }
        if !allowed_usage(m.usage_page, m.usage) {
            return Err(format!("{tag}: usage not in allowlist"));
        }
        let narrow = |v: u64| -> Result<i32, String> {
            u16::try_from(v)
                .map(i32::from)
                .map_err(|_| format!("{tag}: field out of range"))
        };
        if (m.vid, m.pid) == (0x0C76, 0x1710) && m.product.as_deref() != Some(HUB_PRODUCT) {
            // Mirrors the hub dictionary in seize.rs: product key mandatory,
            // exact string only.
            return Err(format!("{tag}: product must be \"{HUB_PRODUCT}\""));
        }
        let location = m
            .location
            .ok_or_else(|| format!("{tag}: location is required"))?;
        if location == 0 || location > u32::MAX as u64 {
            return Err(format!("{tag}: location must be nonzero and fit u32"));
        }
        if !seen.insert((m.vid, m.pid, m.usage_page, m.usage, m.product.as_deref())) {
            return Err(format!("{tag}: duplicate match"));
        }
        out.push(PinnedSeizeMatch {
            vid: narrow(m.vid)?,
            pid: narrow(m.pid)?,
            usage_page: narrow(m.usage_page)?,
            usage: narrow(m.usage)?,
            location_id: location as u32,
            product: m.product.clone(),
        });
    }
    Ok(out)
}

/// Validate the one coarse discovery selector against the daemon allowlist.
pub fn validate_discovery_selector(selector: &DiscoverySelector) -> Result<(), String> {
    if selector.vid <= 0 || selector.pid <= 0 || selector.usage_page <= 0 || selector.usage <= 0 {
        return Err("selector fields must be nonzero".into());
    }
    if !allowed_pair(selector.vid as u64, selector.pid as u64) {
        return Err("selector vid/pid not in allowlist".into());
    }
    if !allowed_usage(selector.usage_page as u64, selector.usage as u64) {
        return Err("selector usage not in allowlist".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(s: &str) -> String {
        format!("{{\"matches\":{s}}}")
    }

    #[test]
    fn accepts_full_default_set() {
        let json = cfg(&format!(
            "[{{\"vid\":1452,\"pid\":668,\"usage_page\":1,\"usage\":6,\"location\":1}},\
             {{\"vid\":1452,\"pid\":668,\"usage_page\":12,\"usage\":1,\"location\":2}},\
             {{\"vid\":3190,\"pid\":5904,\"usage_page\":12,\"usage\":1,\"location\":3,\"product\":\"UC-1102AG\"}}]"
        ));
        let ok = validate_seize_config(&json).unwrap();
        assert_eq!(ok.len(), 3);
        assert_eq!(ok[2].product.as_deref(), Some(HUB_PRODUCT));
    }

    #[test]
    fn empty_set_is_rejected_use_release_instead() {
        // Aligned with the daemon's seize_set handler: stopping the seize is
        // the dedicated `release` RPC, an empty set is ambiguous and refused.
        let e = validate_seize_config(&cfg("[]")).unwrap_err();
        assert!(e.contains("empty"), "{e}");
    }

    #[test]
    fn rejects_foreign_vid_pid() {
        let e = validate_seize_config(&cfg(
            "[{\"vid\":1133,\"pid\":49934,\"usage_page\":1,\"usage\":6}]",
        ))
        .unwrap_err();
        assert!(e.contains("vid/pid"), "{e}");
    }

    #[test]
    fn rejects_foreign_usage() {
        // Allowlisted pair, non-allowlisted usage tuple.
        let e = validate_seize_config(&cfg(
            "[{\"vid\":1452,\"pid\":668,\"usage_page\":13,\"usage\":2}]",
        ))
        .unwrap_err();
        assert!(e.contains("usage"), "{e}");
    }

    #[test]
    fn third_party_pair_requires_exact_product() {
        let e = validate_seize_config(&cfg(format!(
            "[{{\"vid\":3190,\"pid\":5904,\"usage_page\":12,\"usage\":1,\"location\":1}}]"
        )
        .as_str()))
        .unwrap_err();
        assert!(e.contains("product"), "{e}");
        let e = validate_seize_config(&cfg(format!(
            "[{{\"vid\":3190,\"pid\":5904,\"usage_page\":12,\"usage\":1,\"location\":1,\"product\":\"EvilHub\"}}]"
        )
        .as_str()))
        .unwrap_err();
        assert!(e.contains("product"), "{e}");
        assert!(validate_seize_config(&cfg(format!(
            "[{{\"vid\":3190,\"pid\":5904,\"usage_page\":12,\"usage\":1,\"location\":1,\"product\":\"{HUB_PRODUCT}\"}}]"
        )
        .as_str()))
        .is_ok());
    }

    #[test]
    fn apple_pair_accepts_absent_or_arbitrary_product() {
        assert!(
            validate_seize_config(&cfg(
                "[{\"vid\":1452,\"pid\":668,\"usage_page\":1,\"usage\":6,\"location\":1}]",
            ))
            .is_ok()
        );
        assert!(validate_seize_config(&cfg(
            "[{\"vid\":1452,\"pid\":668,\"usage_page\":1,\"usage\":6,\"location\":1,\"product\":\"HackBoard\"}]",
        ))
        .is_ok());
    }

    #[test]
    fn apple_pair_still_requires_allowlisted_usage() {
        let e = validate_seize_config(&cfg(format!(
            "[{{\"vid\":1452,\"pid\":668,\"usage_page\":13,\"usage\":2,\"product\":\"{HUB_PRODUCT}\"}}]"
        )
        .as_str()))
        .unwrap_err();
        assert!(e.contains("usage"), "{e}");
    }

    #[test]
    fn rejects_duplicate_matches() {
        let e = validate_seize_config(&cfg(
            "[{\"vid\":1452,\"pid\":668,\"usage_page\":1,\"usage\":6,\"location\":1},{\"vid\":1452,\"pid\":668,\"usage_page\":1,\"usage\":6,\"location\":1}]",
        ))
        .unwrap_err();
        assert!(e.contains("duplicate"), "{e}");
    }

    #[test]
    fn rejects_oversized_set_and_out_of_range() {
        let many = cfg(&format!(
            "[{}]",
            vec!["{\"vid\":1452,\"pid\":668,\"usage_page\":1,\"usage\":6}"; MAX_MATCHES + 1]
                .join(",")
        ));
        let res = validate_seize_config(&many);
        assert!(
            matches!(&res, Err(e) if e.contains("too many")),
            "oversized set produced: {res:?}"
        );
        let big = cfg("[{\"vid\":70000,\"pid\":668,\"usage_page\":1,\"usage\":6}]");
        assert!(validate_seize_config(&big).unwrap_err().contains("vid/pid"));
    }

    #[test]
    fn rejects_unknown_fields_and_garbage() {
        let e = validate_seize_config("[{\"vid\":1452,\"pid\":668,\"usage_page\":1,\"usage\":6}]")
            .unwrap_err(); // top-level must be an object with "matches"
        assert!(e.contains("parse"), "{e}");
        let sneaky = "{\"matches\":[{\"vid\":1452,\"pid\":668,\"usage_page\":1,\"usage\":6,\"serialNumber\":\"x\"}]}";
        assert!(validate_seize_config(sneaky).unwrap_err().contains("parse"));
    }
}
