//! Windows single-process agent runtime.
//!
//! Unlike macOS (root daemon + per-user agent over Mach XPC), Windows needs
//! no privilege split: RawInput with `RIDEV_INPUTSINK | RIDEV_EXCLUDE` plus
//! the `WH_KEYBOARD_LL` suppression hook work in an ordinary interactive
//! user process, so `hagibis-agent.exe` alone owns capture, parsing, TOFU
//! trust, dispatch, injection, config and the control plane (named pipe,
//! see [`super::win_pipe`]).
//!
//! Pipeline: config pinned entries → [`PinnedIdentity`] →
//! `WinHIDManager::seize_pinned` (validates the SetupAPI container id
//! against the pin before registering anything) → `run_once` yields parsed
//! [`Report`]s → [`Dispatcher`] → `SendInputInjector`; per-app profiles
//! resolve on the foreground exe stem ([`Win32Focus`]).
//!
//! TOFU flow mirrors macOS: `DeviceDiscover` enumerates the present hub's
//! RawInput interfaces (`identity::discover_hub_interfaces`), the RPC layer
//! mints a lease, and `TrustPin` persists container id + interface path +
//! product into `config.toml`. Only then does the engine seize.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::backend::windows::identity::{self, PinnedIdentity};
use crate::backend::windows::{SendInputInjector, Win32Focus, WinHIDManager};
use crate::backend::traits::HIDBackend;
use crate::config::manager;
use crate::config::types::Trust;
use crate::config::Config;
use crate::engine::Dispatcher;
use crate::hid::Report;
use crate::logging::LogLevel;
use crate::protocol::Event;
use crate::paths;

use super::tofu::{InterfaceKey, ObservedIdentity};
use super::{DiscoveryResult, OutCmd, Shared};

/// Poll tick for the capture loop.
const TICK: Duration = Duration::from_millis(100);
/// Discovery lease TTL (matches the daemon-side cap on macOS, 30 s).
const DISCOVERY_TTL: Duration = Duration::from_secs(30);
/// Fallback product string when SetupAPI does not expose one — the app
/// targets exactly one hub model.
const HUB_PRODUCT: &str = "Hagibis UC-1102AG";

/// Windows agent entry point (`hagibis-agent.exe`).
pub fn run() -> Result<(), String> {
    let dir = paths::agent_dir();
    super::fs_security::ensure_agent_dir(&dir).map_err(|e| format!("secure {}: {e}", dir.display()))?;
    let _instance_lock = super::fs_security::acquire_instance_lock(&dir)
        .map_err(|e| format!("agent instance lock: {e}"))?;
    let config_path = paths::config_path();

    let config = manager::load_or_default(&config_path);
    let level = parse_loglevel(&config.logging.loglevel);
    crate::logging::init(level, paths::log_dir()).map_err(|e| format!("logging init: {e}"))?;

    let (shared_raw, cmd_rx) = Shared::new(
        config_path.clone(),
        dir.join("agent.pipe"), // unused on Windows (named pipe instead)
        config,
    );
    let shared = Arc::new(shared_raw);

    shared.alog(
        LogLevel::Info,
        "agent",
        &format!(
            "hagibis-agent (Windows) starting pid={} version={} config={} pipe={}",
            std::process::id(),
            env!("APP_VERSION"),
            config_path.display(),
            paths::AGENT_PIPE_NAME,
        ),
    );

    let shutdown_flag = shared.shutdown.clone();
    if let Err(e) = ctrlc::set_handler(move || {
        shutdown_flag.store(true, Ordering::Relaxed);
    }) {
        shared.alog(
            LogLevel::Warn,
            "agent",
            &format!("could not install signal handler: {e} (kill works anyway)"),
        );
    }

    // Capture pipeline thread.
    let engine_handle = start(shared.clone(), cmd_rx);
    // Named-pipe control plane.
    let _pipe_handle = super::win_pipe::spawn_listener(shared.clone());

    while !shared.stopping() {
        thread::sleep(Duration::from_millis(100));
    }
    shared.alog(LogLevel::Info, "agent", "shutting down (releasing capture)");
    shared.shutdown.store(true, Ordering::Relaxed);
    // The pipeline thread's `Drop` on WinHIDManager releases the seize;
    // joining it here makes the release synchronous before exit.
    let _ = engine_handle.join();
    Ok(())
}

fn parse_loglevel(s: &str) -> LogLevel {
    match s {
        "debug" => LogLevel::Debug,
        "info" => LogLevel::Info,
        "warn" => LogLevel::Warn,
        "error" => LogLevel::Error,
        _ => LogLevel::Info,
    }
}

/// Spawn the capture pipeline thread.
pub fn start(shared: Arc<Shared>, cmd_rx: Receiver<OutCmd>) -> JoinHandle<()> {
    thread::Builder::new()
        .name("agent-engine".into())
        .spawn(move || pipeline(shared, cmd_rx))
        .expect("spawn agent-engine")
}

/// All complete Windows pins from the config (`trust = "pinned"` entries
/// carrying container id + interface path).
fn pinned_identities(config: &Config) -> Vec<PinnedIdentity> {
    let mut out = Vec::new();
    for m in &config.device.seize {
        let Some(ident) = m.identity.as_ref() else {
            continue;
        };
        if ident.trust != Trust::Pinned {
            continue;
        }
        let (Some(vid), Some(pid)) = (m.vendor_id_u16(), m.product_id_u16()) else {
            continue;
        };
        let (Some(usage_page), Some(usage)) = (m.usage_page, m.usage) else {
            continue;
        };
        let (Some(container_id), Some(interface_id)) =
            (ident.container_id.as_deref(), ident.interface_id.as_deref())
        else {
            continue;
        };
        let pinned = PinnedIdentity {
            vid,
            pid,
            usage_page,
            usage,
            container_id: container_id.to_string(),
            interface_id: interface_id.to_string(),
        };
        if pinned.validate() {
            out.push(pinned);
        }
    }
    out
}

/// FNV-1a 32-bit — stable, allocation-free stand-in for the macOS USB
/// location id in the wire `device_id` (Windows has no location id).
fn location_hash(interface_id: &str) -> u32 {
    let mut h: u32 = 0x811c9dc5;
    for b in interface_id.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    h | 1 // never zero: `location == 0` is invalid on the wire
}

/// Build the wire identities + TOFU observations for a discovery reply.
fn discovery_result(
    selector: crate::protocol::DiscoverySelector,
    pinned: &[PinnedIdentity],
) -> DiscoveryResult {
    let identities: Vec<crate::protocol::DeviceIdentity> = pinned
        .iter()
        .map(|p| {
            let loc = location_hash(&p.interface_id);
            crate::protocol::DeviceIdentity {
                device_id: format!("0x{loc:08X}"),
                vid: p.vid,
                pid: p.pid,
                usage_page: p.usage_page,
                usage: p.usage,
                location: loc,
                product: HUB_PRODUCT.to_string(),
                serial: None,
                container_id: Some(p.container_id.clone()),
                interface_id: Some(p.interface_id.clone()),
            }
        })
        .collect();
    let observations: Vec<ObservedIdentity> = pinned
        .iter()
        .map(|p| ObservedIdentity {
            key: InterfaceKey {
                vid: p.vid as u32,
                pid: p.pid as u32,
                usage_page: p.usage_page,
                usage: p.usage,
                location: location_hash(&p.interface_id) as u64,
            },
            product: HUB_PRODUCT.to_string(),
            serial: None,
            container_id: Some(p.container_id.clone()),
            interface_id: Some(p.interface_id.clone()),
        })
        .collect();
    let discovery_id = location_hash(&format!(
        "{selector:?}@{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    )) as u64;
    DiscoveryResult {
        request_id: 0,
        discovery_id,
        daemon_lease_id: 0, // no daemon on Windows
        deadline: Instant::now() + DISCOVERY_TTL,
        identities,
        observations,
    }
}

fn pipeline(shared: Arc<Shared>, cmd_rx: Receiver<OutCmd>) {
    let injector = SendInputInjector::new();
    let focus = Win32Focus::new();
    let mut dispatcher = Dispatcher::new();
    let mut manager = WinHIDManager::new();

    {
        let mut d = shared.lock_daemon();
        d.connected = true;
        d.status.agent_connected = true;
    }

    let mut seized: Option<PinnedIdentity> = None;
    let mut last_desired: Option<Vec<PinnedIdentity>> = None;
    let mut reported_seize_error: Option<String> = None;

    while !shared.stopping() {
        // ── service control commands (non-blocking) ──────────────────────
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                OutCmd::Reseize(reply) => {
                    let desired = if shared.engine_on.load(Ordering::Relaxed) {
                        pinned_identities(&shared.lock_config())
                    } else {
                        Vec::new()
                    };
                    let changed = last_desired.as_ref() != Some(&desired);
                    if changed {
                        apply_desired(&shared, &mut manager, &mut seized, &desired, &mut reported_seize_error);
                        last_desired = Some(desired);
                    }
                    let _ = reply.send(Ok(()));
                }
                OutCmd::Release(reply) => {
                    manager.release();
                    seized = None;
                    last_desired = None;
                    shared.lock_daemon().status.seize_state = 0;
                    let _ = reply.send(Ok(()));
                }
                OutCmd::Discover(selector, session, index, reply) => {
                    let _ = (session, index);
                    let found = identity::discover_hub_interfaces(
                        selector.vid,
                        selector.pid,
                        selector.usage_page,
                        selector.usage,
                    );
                    if found.is_empty() {
                        let _ = reply.send(Err(format!(
                            "no present hub interface matches selector vid=0x{:04X} pid=0x{:04X} usage_page={} usage={}",
                            selector.vid, selector.pid, selector.usage_page, selector.usage
                        )));
                    } else {
                        let _ = reply.send(Ok(discovery_result(selector, &found)));
                    }
                }
                OutCmd::CancelSession(session) => {
                    shared.lock_tofu().revoke_session(session);
                }
            }
        }

        // ── apply engine_on transitions even without an explicit command ──
        let desired = if shared.engine_on.load(Ordering::Relaxed) {
            pinned_identities(&shared.lock_config())
        } else {
            Vec::new()
        };
        if Some(&desired) != last_desired.as_ref() {
            apply_desired(&shared, &mut manager, &mut seized, &desired, &mut reported_seize_error);
            last_desired = Some(desired);
        }

        // ── pump reports ──────────────────────────────────────────────────
        if seized.is_some() {
            match manager.run_once(TICK.as_millis() as u32) {
                Ok(Some(report)) => {
                    dispatch_report(&shared, &mut dispatcher, &report, &focus, &injector);
                }
                Ok(None) => {}
                Err(e) => {
                    shared.alog(
                        LogLevel::Warn,
                        "agent-engine",
                        &format!("capture error: {e} — releasing"),
                    );
                    manager.release();
                    seized = None;
                    shared.lock_daemon().status.seize_state = 0;
                    shared.lock_daemon().last_seize_error = Some(e.to_string());
                }
            }
            if !manager.is_device_present() {
                shared.alog(
                    LogLevel::Info,
                    "agent-engine",
                    "hub unplugged — releasing seize",
                );
                shared.emit(Event::DeviceAttached, serde_json::json!({"present": false}));
                manager.release();
                seized = None;
                shared.lock_daemon().status.seize_state = 0;
            }
        } else {
            thread::sleep(TICK);
        }
    }

    manager.release();
}

/// Reconcile the capture state with the desired pin set.
fn apply_desired(
    shared: &Arc<Shared>,
    manager: &mut WinHIDManager,
    seized: &mut Option<PinnedIdentity>,
    desired: &[PinnedIdentity],
    reported_seize_error: &mut Option<String>,
) {
    if desired.is_empty() {
        if seized.is_some() {
            manager.release();
            *seized = None;
            shared.lock_daemon().status.seize_state = 0;
            shared.emit(Event::DeviceSeized, serde_json::json!({"active": false}));
        }
        return;
    }
    // RawInput registration is usage-wide (keyboard + consumer), so a single
    // pinned seize covers every interface of the pinned container; the first
    // complete pin is authoritative.
    let pinned = desired[0].clone();
    if seized.as_ref() == Some(&pinned) {
        return;
    }
    manager.release();
    match manager.seize_pinned(pinned.clone()) {
        Ok(()) => {
            *seized = Some(pinned);
            {
                let mut d = shared.lock_daemon();
                d.status.seize_state = 1;
                d.last_seize_error = None;
            }
            *reported_seize_error = None;
            shared.alog(
                LogLevel::Info,
                "agent-engine",
                "seize active (pinned container + interface)",
            );
            shared.emit(Event::DeviceSeized, serde_json::json!({"active": true}));
        }
        Err(e) => {
            *seized = None;
            {
                let mut d = shared.lock_daemon();
                d.status.seize_state = 0;
                d.last_seize_error = Some(e.to_string());
            }
            if reported_seize_error.as_deref() != Some(e.to_string().as_str()) {
                *reported_seize_error = Some(e.to_string());
                shared.alog(
                    LogLevel::Warn,
                    "agent-engine",
                    &format!("seize refused: {e}"),
                );
                shared.emit(
                    Event::DeviceRejected,
                    serde_json::json!({"error": e.to_string()}),
                );
            }
        }
    }
}

/// Trust-gated dispatch: on Windows the wndproc already filtered the report
/// against the pinned identity, so here we only resolve the focused app and
/// dispatch; drops are accounted in the TOFU state for visibility.
fn dispatch_report(
    shared: &Arc<Shared>,
    dispatcher: &mut Dispatcher,
    report: &Report,
    focus: &Win32Focus,
    injector: &SendInputInjector,
) {
    use crate::backend::FocusQuery;
    let focused = focus.focused_app();
    let app_id = focused.as_ref().map(|a| a.id.as_str());
    let cfg = shared.lock_config();
    if let Err(e) = dispatcher.dispatch(report, &cfg, app_id, injector) {
        shared.alog(
            LogLevel::Warn,
            "agent-engine",
            &format!("dispatch error: {e}"),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn location_hash_is_nonzero_and_stable() {
        let a = location_hash(r"\\?\HID#VID_05AC&PID_029C&MI_00#7&abc&0&0000#{guid}");
        let b = location_hash(r"\\?\HID#VID_05AC&PID_029C&MI_00#7&abc&0&0000#{guid}");
        let c = location_hash(r"\\?\HID#VID_05AC&PID_029C&MI_01#7&xyz&0&0000#{guid}");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, 0);
    }

    #[test]
    fn pinned_identities_requires_complete_windows_pin() {
        let mut cfg: Config =
            toml::from_str(&crate::config::defaults::default_config_toml()).unwrap();
        cfg.device.seize.clear();
        // pending entry without pins → skipped
        cfg.device.seize.push(crate::config::types::DeviceMatch {
            vendor_id: "0x05AC".into(),
            product_id: "0x029C".into(),
            usage_page: Some(1),
            usage: Some(6),
            identity: Some(crate::config::types::DeviceIdentity {
                trust: Trust::Pending,
                ..Default::default()
            }),
        });
        assert!(pinned_identities(&cfg).is_empty());
        // complete pinned entry → included
        cfg.device.seize[0].identity = Some(crate::config::types::DeviceIdentity {
            trust: Trust::Pinned,
            product: Some(HUB_PRODUCT.into()),
            container_id: Some("container-a".into()),
            interface_id: Some("iface-a".into()),
            ..Default::default()
        });
        let pins = pinned_identities(&cfg);
        assert_eq!(pins.len(), 1);
        assert_eq!(pins[0].container_id, "container-a");
    }
}
