//! TCC permission introspection + consent prompts (unprivileged-friendly).
//!
//! The agent must *not* be able to grant or fake permissions: `TccStatus`
//! only reports the system's verdict via the preflight APIs (non-blocking,
//! never trigger a prompt) and the seize state echoed by the daemon;
//! `TccTriggerPrompt` merely fires the standard first-party consent UI via
//! `AXIsProcessTrustedWithOptions(prompt)` / `IOHIDRequestAccess`, exactly
//! what any sandboxed app does. No `tccutil`, no TCC.db writes.
//!
//! Bindings follow the inline-`extern` pattern of `daemon/xpc_ffi.rs`:
//! CoreGraphics/IOKit symbols resolve through the framework link flags
//! already emitted by `build.rs`; ApplicationServices (HIServices umbrella,
//! where the AX preflight lives) is attached inline.

#![allow(non_snake_case)]

use crate::backend::macos::ffi as cg_ffi;

unsafe extern "C" {
    /// Accessibility (⇔ `CGEventPost` permission). Non-blocking.
    fn CGPreflightPostEventAccess() -> bool;
    /// Input Monitoring (⇔ listening event taps / IOHID listen). Non-blocking.
    fn CGPreflightListenEventAccess() -> bool;
    /// IOKit's own view (10.15+). IOHIDRequestType: PostEvent=0,
    /// ListenEvent=1; IOHIDAccessType: Granted=0, Denied=1, Unknown=2.
    fn IOHIDCheckAccess(request_type: u32) -> u32;
    /// Fire the Input Monitoring consent prompt (non-blocking — the TCC
    /// daemon shows the dialog).
    fn IOHIDRequestAccess(request_type: u32) -> u32;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrustedWithOptions(options: cg_ffi::CFDictionaryRef) -> bool;
    #[link_name = "kAXTrustedCheckOptionPrompt"]
    static AX_TRUSTED_CHECK_OPTION_PROMPT: *const std::ffi::c_void;
}

/// Snapshot for the `TccStatus` RPC (all queries non-blocking).
pub fn status_entries() -> Vec<serde_json::Value> {
    let accessibility = unsafe { CGPreflightPostEventAccess() };
    let input_monitoring = unsafe { CGPreflightListenEventAccess() };
    let hid_post = unsafe { IOHIDCheckAccess(0) } == 0;
    let hid_listen = unsafe { IOHIDCheckAccess(1) } == 0;
    vec![
        serde_json::json!({"name": "accessibility", "granted": accessibility,
                           "detail": "CGPreflightPostEventAccess (inject)"}),
        serde_json::json!({"name": "input_monitoring", "granted": input_monitoring,
                           "detail": "CGPreflightListenEventAccess (taps)"}),
        serde_json::json!({"name": "hid_post_event", "granted": hid_post,
                           "detail": "IOHIDCheckAccess(PostEvent)"}),
        serde_json::json!({"name": "hid_listen", "granted": hid_listen,
                           "detail": "IOHIDCheckAccess(ListenEvent)"}),
    ]
}

/// The one permission the agent's inject path genuinely needs.
pub fn can_inject() -> bool {
    unsafe { CGPreflightPostEventAccess() }
}

/// `which` ∈ {"accessibility", "input_monitoring"}. Both calls only *ask*:
/// the prompt lands in the user's TCC UI and the user decides.
pub fn trigger_prompt(which: &str) -> Result<(), String> {
    match which {
        "accessibility" => {
            // CFDictionary { kAXTrustedCheckOptionPrompt: kCFBooleanTrue }
            let key = unsafe { AX_TRUSTED_CHECK_OPTION_PROMPT };
            if key.is_null() {
                return Err("kAXTrustedCheckOptionPrompt unresolved".into());
            }
            let true_ref: *const std::ffi::c_void = k_cf_boolean_true();
            let ok = unsafe {
                AXIsProcessTrustedWithOptions(cg_ffi::CFDictionaryCreate(
                    std::ptr::null(),
                    &key as *const _ as *const *const std::ffi::c_void,
                    &true_ref as *const _ as *const *const std::ffi::c_void,
                    1,
                    cg_ffi::cf_dictionary_key_callbacks(),
                    cg_ffi::cf_dictionary_value_callbacks(),
                ))
            };
            // `ok` is the pre-prompt verdict; the prompt itself was queued.
            let _ = ok;
            Ok(())
        }
        "input_monitoring" => {
            unsafe { IOHIDRequestAccess(1) }; // kIOHIDRequestTypeListenEvent
            Ok(())
        }
        other => Err(format!(
            "unknown prompt target {other:?} (expected accessibility|input_monitoring)"
        )),
    }
}

/// `kCFBooleanTrue` — address binding like `kCFRunLoopDefaultMode` elsewhere.
fn k_cf_boolean_true() -> *const std::ffi::c_void {
    unsafe extern "C" {
        #[link_name = "kCFBooleanTrue"]
        static TRUE_VALUE: *const std::ffi::c_void;
    }
    // Edition 2024: extern-static reads need an explicit unsafe block even
    // inside the caller's unsafe context.
    unsafe { TRUE_VALUE }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_entries_has_stable_shape() {
        let e = status_entries();
        assert_eq!(e.len(), 4);
        let names: Vec<&str> = e.iter().map(|v| v["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            [
                "accessibility",
                "input_monitoring",
                "hid_post_event",
                "hid_listen"
            ]
        );
        for v in e {
            assert!(v["granted"].is_boolean());
        }
    }

    #[test]
    fn trigger_prompt_rejects_unknown_target() {
        // Unknown strings must be an error, never an AX call.
        assert!(trigger_prompt("sudo-me-please").is_err());
    }
}
