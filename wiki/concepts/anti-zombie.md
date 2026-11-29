---
title: "Anti-Zombie Safety Architecture"
description: "Safeguards that prevent the privileged macOS HID seize from surviving stale agent sessions or worker failures"
category: "concepts"
source_files:
  - "src/backend/macos/seize.rs"
  - "src/daemon/mod.rs"
  - "src/daemon/slots.rs"
  - "src/agent/engine.rs"
  - "src/bin/hagibis-daemon.rs"
  - "Cargo.toml"
created: "2026-06-25"
last_updated: "2026-09-02"
---

# Anti-Zombie Safety Architecture

The anti-zombie design prevents the root process from retaining exclusive HID access after its authority becomes stale or its seize worker unwinds. The current design places seizure in the privileged daemon rather than in a GUI FFI engine; see the [daemon-agent boundary](../components/daemon-agent.md) and [architecture](../architecture.md).

## Root Daemon Worker Confinement

`hagibis-daemon` is a launchd system daemon. `daemon::run` starts a dedicated worker whose local `IOKitManager` exclusively owns the seize lifecycle. The manager is never shared across threads: the worker opens it, pumps its Core Foundation run loop, drains reports, and releases it on the same thread. This preserves the run-loop affinity required by the [macOS backend](../modules/backend-macos.md).

The agent is unprivileged and only requests validated, physically pinned seize sets. The daemon remains the authority for whether seizure may exist, while the agent parses reports and injects mapped events. Device identity and policy restrictions are covered by [configuration security](./config-security.md).

## Unwind and Resource Release

Both development and release profiles explicitly use stack unwinding:

```toml
[profile.dev]
panic = "unwind"

[profile.release]
panic = "unwind"
```

If the seize worker panics, unwinding drops its thread-local `IOKitManager`. Its `Drop` implementation calls the idempotent `release()` method:

```rust
impl Drop for IOKitManager {
    fn drop(&mut self) {
        self.release();
    }
}
```

Normal transitions also call `release()` explicitly. Release marks the manager stopped, unschedules it from the current run loop, closes and releases the `IOHIDManager`, reclaims callback `Arc` pointers, and advances the raw collector generation. Calling it again from `Drop` is safe because released pointers are cleared.

## Authority and Readiness Gates

The daemon starts with no desired set and does not seize until the authenticated console-user agent completes `hello` and submits a fresh, nonempty, allowlisted `seize_set`. Acceptance sets `ready = true` and increments the control generation. A pending or merely connected agent is not enough.

`seize_decision` releases an active manager whenever configuration is absent or `ready` is false. It opens only when a configured set is ready, and refreshes an active seize when the control generation changes.

There is **no active 120-second seize grace**. An authoritative agent disconnect clears readiness, and a console-user switch clears the desired set and readiness. The seize worker therefore releases on its next bounded worker tick, rather than retaining the device for a grace period. The status field `grace_left_s` remains only for wire compatibility and is always `0`.

## Stale-Work Rejection

Several checks prevent delayed work from restoring or using obsolete authority:

- **Stale-open rollback:** after `seize_pinned_with_raw` succeeds, the worker rechecks both the control generation and the exact desired set. If either changed during the open, it immediately releases the new manager and leaves seize state off.
- **Slot generations:** each pending connection receives a monotonically increasing generation. Promotion, replies, disconnects, and callback dispatch require the exact slot, generation, and connection identity, so delayed callbacks cannot affect a reused slot.
- **Ready reset:** authoritative disconnects set `ready = false`; console transitions additionally discard `desired` and increment its generation.
- **Agent generations:** replies must match request ID, expected reply kind, deadline, and XPC client generation. Raw reports must belong to the current connection generation and have a forward-moving per-interface sequence number.

## Stale Report Clearing

Queued reports are discarded when the console user changes, when a connection disconnects, on an accepted release, and whenever the worker is not actively seized. Releasing an `IOKitManager` advances the collector generation and clears its device-pointer identity map, preventing pointer reuse from inheriting an old identity.

On the agent side, terminal or protocol-invalid sessions clear report sequence state and generation-scoped trust observations. A status error is not treated as authoritative state: only a successful, correlated `status_reply` replaces the daemon mirror. Successful `seize_set` replies also clear a previously recorded policy error.

## Bounded Ownership and Queues

The privileged daemon bounds resources that could otherwise grow or retain stale ownership:

- The raw HID queue is capped at `MAX_RAW_REPORT`; overflow drops the oldest report and increments `lost`.
- The connection table has eight slots, admits at most one pending and one established owner per UID, expires pending handshakes after five seconds, and never evicts an established connection merely to admit a new UID.
- Discovery uses a `sync_channel` of capacity one and permits only one tracked operation at a time.

XPC connection references have explicit ownership: the slot table owns retained handles, while send paths take a temporary retain under the slot lock and release it after the final XPC call. Exact removal prevents an old callback from releasing a replacement connection.

## Discovery Worker Quarantine and Recovery

Device discovery is isolated to one long-lived worker. The daemon accepts a discovery request only when there is no active operation, the worker is marked available, and discovery is not quarantined. Each operation carries its own generation, requester slot generation, connection, discovery ID, lease ID, and deadline.

If the three-second deadline expires, the operation returns a timeout and the worker is quarantined. New discovery requests remain rejected while the timed-out call is still executing. When that same singleton worker eventually finishes and marks itself available, maintenance clears the quarantine; this recovers capacity without spawning overlapping IOKit discovery workers. A late result is not sent unless the original established console slot, generation, and connection are still authoritative.

## Failure Boundary

These safeguards cover panics that unwind the seize worker and stale daemon-agent lifecycle events. They do not make forced process termination run destructors. If the root daemon exits, however, macOS tears down the process-owned IOKit resources, and launchd `KeepAlive` relaunches `hagibis-daemon` with the safe default of no seizure until a fresh agent `seize_set` is accepted.
