---
title: "Daemon + Agent Split"
description: "Privileged macOS hub-seizer daemon and per-user input-mapping agent: XPC flow, TOFU trust, anti-zombie lifecycle and the first-use seize gate"
category: "components"
source_files:
  - "src/bin/hagibis-daemon.rs"
  - "src/bin/hagibis-agent.rs"
  - "src/daemon/mod.rs"
  - "src/daemon/policy.rs"
  - "src/daemon/slots.rs"
  - "src/daemon/frame.rs"
  - "src/daemon/console.rs"
  - "src/agent/mod.rs"
  - "src/agent/engine.rs"
  - "src/agent/xpc.rs"
  - "src/agent/tofu.rs"
  - "src/agent/rpc.rs"
  - "build/launchd/com.gabrielebaldassarre.override-hub.daemon.plist"
  - "build/launchd/com.gabrielebaldassarre.override-hub.agent.plist"
created: "2026-09-01"
last_updated: "2026-09-02"
---

# Daemon + Agent Split

## Purpose

This pair of processes replaces the old GUI-as-root design. The problem it
solves: `kIOHIDOptionsTypeSeizeDevice` requires root, but a root process cannot
reliably attach to the user's WindowServer session — injection (CGEvent/NSEvent),
focus queries, and TCC consent prompts all need to run as the console user. The
split gives each half exactly the privileges its job needs:

| Process | Domain | Runs as | Owns |
|---|---|---|---|
| `hagibis-daemon` | launchd **system** (root) | root | IOKit exclusive seize; forwards raw reports |
| `hagibis-agent` | launchd **Aqua** session (console user) | unprivileged user | TOFU gate, HID parse, dispatch, CGEvent/NSEvent injection (incl. media keys via `NSApplicationLoad`), config, logs, control socket |
| GUI / CLI / TUI | user apps | unprivileged user | — pure socket clients of the agent |

Both binaries live in the crate as `[[bin]]` targets (`src/bin/hagibis-daemon.rs` / `hagibis-agent.rs`) with macOS-only logic behind `#[cfg(target_os = "macos")]`; non-macOS builds get an explicit "macOS-only" stub so cross-platform `cargo build --bins` (Windows CI) stays green.

## Key Files

| File | Role |
|------|------|
| `src/daemon/mod.rs` | XPC server, admission, seize lifecycle decision kernel (`seize_decision`), forward worker |
| `src/daemon/policy.rs` | Compiled allowlist validator for agent-supplied `seize_set` (VID/PID × usage pairs, hub product string) |
| `src/daemon/slots.rs` | Per-uid connection slot table (reconnect replaces the previous connection) |
| `src/daemon/frame.rs` | `raw_report` frame construction (typed payload, `device_id` = LocationID hex) |
| `src/daemon/console.rs` | Console-user uid polling (reports route only to the active login session) |
| `src/daemon/xpc_ffi.rs` | Raw libxpc bindings shared by both sides (the agent client re-exports them) |
| `src/agent/mod.rs` | Agent entry point: paths, config/log ownership, `NSApplicationLoad`, signal handling |
| `src/agent/engine.rs` | Pipeline thread: XPC client lifecycle + per-frame TOFU/dispatch/inject loop |
| `src/agent/xpc.rs` | XPC client (`hello`/`seize_set`/`release`/`status`, event channel) |
| `src/agent/tofu.rs` | Trust-on-first-use decision kernel + config pin migration |
| `src/agent/rpc.rs` | JSON-RPC NDJSON Unix socket (`agent.sock`, 0600) serving GUI/CLI |
| `build/launchd/*.plist` | The two service definitions (labels == bundle plists copied by `make dist-dev`) |

## Architecture

```mermaid
graph TD
    HUB["Hagibis hub<br/>(USB HID)"] -->|"IOHIDManager seize<br/>raw bytes"| DM["hagibis-daemon<br/>root, system domain"]
    DM <-->|"Mach XPC service<br/>com.gabrielebaldassarre.override-hub.daemon"| AG["hagibis-agent<br/>Aqua session, per-user"]
    AG -->|"CGEvent / NSEvent post"| WS["WindowServer"]
    AG <-->|"agent.sock<br/>JSON-RPC NDJSON, 0600" CLI["GUI (Swift)<br/>+ CLI/TUI"]
    AG --> CFG["config.toml<br/>TOFU pins<br/>hagibis.log"]
```

The GUI is a pure socket client ([Swift GUI](./swift-gui.md)); the CLI likewise ([CLI Entry Point](../modules/cli.md)). No client ever touches IOKit or posts events.

## XPC Flow

Transport: the Mach service declared in the daemon plist (`MachServices` key); the agent connects with `xpc_connection_create_mach_service`. Lifecycle per [`src/agent/mod.rs`](../../src/agent/mod.rs) threading docs:

1. Agent connects → daemon admits the connection (below) → agent `hello` with XPC protocol **1.1** → agent sends `seize_set` only for complete, pinned `{vid, pid, usage_page, usage, location, product?}` entries → daemon validates against the compiled allowlist and opens the seize → daemon pumps its IOKit run loop on a dedicated thread and pushes `raw_report` frames containing canonical interface identity, product, optional serial, report metadata, and data to the slot whose uid matches the current console user.
2. The agent parses raw bytes with the shared [`hid::parser`](../modules/hid.md) path, runs them through the [TOFU](#tofu-device-trust) gate, dispatches via [engine](../modules/engine.md) (`Dispatcher` + per-app profiles) and injects through the macOS backend ([CGEventInjector](../modules/backend-macos.md)).
3. Agent polls `status` every 5 s; the daemon side reports seize state and counters. On disconnect the daemon releases the active seize immediately. Reconnect and rediscovery use a new daemon generation; the agent must send a fresh `seize_set` to reacquire. On SIGTERM/Ctrl+C the agent sends a best-effort `release`.

### Admission and routing policy (daemon side)

- Only uids ≥ 500 may connect (`MIN_AGENT_UID`); at most one connection per uid (`slots::SlotTable`, capacity 8) — a reconnect **replaces and cancels** the zombie predecessor.
- Reports are forwarded **only** to the connection owned by the current console user (`console.rs`); everyone else is dropped and counted.
- `seize_set`/`release` RPCs are honored only from the console-side agent, and only tuples on the compiled allowlist (VID:PID ∈ {(0x05AC,0x029C), (0x0C76,0x1710)} × usage (1,6)/(12,1), with the external hub pair additionally pinned to product string `UC-1102AG`). A compromised per-user agent can therefore never seize arbitrary HID devices — at most the hub it could already talk to, or stop the mapping.
- Use-after-free hardening: the slot table owns one XPC reference per connection; forward paths `xpc_retain` temporarily **under the slots lock** — the refcount discipline is by-construction safe rather than best-effort.

### First-Use-Seize (FUS) gate and release semantics

`seize_decision` (pure, unit-tested kernel in `daemon/mod.rs`):

- **No seize before the agent asks.** A booting root daemon holds *nothing*: the default state is `desired = None`. This is the FUS ("first use must be requested") gate — a daemon that grabbed the keyboard/consumer interfaces unattended would hard-lock the user's built-in input.
- **Immediate release.** When the authoritative console agent disappears, the daemon releases the active seize immediately. A reconnect does not inherit the previous user's desired intent; the console agent must send a fresh `seize_set`.
- **Console switch clears intent.** When the console uid changes, the daemon
  clears the previous user's desired set and requires the new console agent to
  send a fresh `seize_set` before reacquiring.
- **Empty set releases immediately.** `release` (or an allowlist-empty `seize_set`) takes effect at once — the explicit "stop holding my devices" path.
- The classic in-process [anti-zombie](../concepts/anti-zombie.md) layers survive unchanged at the worker level: `IOKitManager::Drop` (the seize manager is confined to its own pump thread), a bounded raw queue (4096 reports, overflow drops oldest + counts) so a wedged forwarder cannot balloon root memory, and `run_once`-slice pumping.

## TOFU Device Trust

The per-frame gate in the agent (`tofu.rs`, pure kernel; [config security context](../concepts/config-security.md)):

1. Find the `[[device.seize]]` entry matching the frame's vid/pid/usage — **no entry ⇒ reject** (frames that were not requested are never injected).
2. `trust = "blocked"` ⇒ drop + count.
3. `trust = "pinned"` ⇒ compare recorded pins; mismatch ⇒ hard drop + `DeviceRejected` push event to clients.
4. `trust = "pending"` or `"legacy"` ⇒ observe and reject for dispatch. Neither state autopins, dispatches, nor normally seizes.

The supported trust workflow is non-seizing discovery, then `TrustPin` or
`TrustBlock` with the same-session lease token. The canonical interface key is
`0xvvvv:0xpppp:0xwwww:0xuuuu:0xllllllll`. Authoritative identity includes
VID, PID, usage page, usage, nonzero location, product, and optional serial.
Serial-less devices retain residual spoofing risk: location and product are
authoritative observations, but no serial uniquely binds the physical unit.

## Control Socket

The agent owns `~/Library/Application Support/override-hub/agent.sock` (mode 0600, bound at startup; same 0700 tree holds config and TOFU writes). Wire format and method/event tables: [docs/protocol.md](../../docs/protocol.md). One reader per connection plus a spawned writer so pushed events never block request handling. `EngineStop` pauses dispatch only — frames keep arriving and TOFU accounting continues, so `TrustList` stays live while the engine is off. The agent is also the single owner of `hagibis.log` (flock'd, single writer): the legacy in-process path is gone; the CLI exists as socket client precisely to avoid two writers.

## Packaging & Registration

- `make dist-dev` copies both binaries into `HagibisMapping.app/Contents/Helpers/` and both plists into `Contents/Library/LaunchAgents/` + `Contents/Library/LaunchDaemons/`, ad-hoc-signing nested binaries for local development. The normal plist is default-off; the explicit unsigned development plist/flag is mutually exclusive with it because both advertise the same Mach service.
- The GUI onboarding registers exactly those two bundle plists via `SMAppService.agent(plistName:)` / `.daemon(plistName:)` — which **requires a Developer ID signature**; that is the one remaining blocker for the fully signed distribution flow (see the [Swift GUI](./swift-gui.md) onboarding section and README *Developer fallback* for the unsigned `launchctl bootstrap` path). The daemon's live runtime validation (full XPC + seize under `sudo launchctl bootstrap system`) is deferred until that Developer ID exists; today the pure kernels (admission, decision, policy, framing) carry the unit-test coverage.
