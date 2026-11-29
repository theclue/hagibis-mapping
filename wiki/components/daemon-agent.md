---
title: "Daemon + Agent Split"
description: "Privileged macOS HID seizure, authenticated XPC transport, explicit device trust, and the per-user control plane"
category: "components"
source_files:
  - "src/bin/hagibis-daemon.rs"
  - "src/bin/hagibis-agent.rs"
  - "src/daemon/mod.rs"
  - "src/daemon/auth.rs"
  - "src/daemon/console.rs"
  - "src/daemon/frame.rs"
  - "src/daemon/policy.rs"
  - "src/daemon/slots.rs"
  - "src/daemon/xpc_ffi.rs"
  - "src/agent/mod.rs"
  - "src/agent/engine.rs"
  - "src/agent/fs_security.rs"
  - "src/agent/logs.rs"
  - "src/agent/rpc.rs"
  - "src/agent/tcc.rs"
  - "src/agent/tofu.rs"
  - "src/agent/xpc.rs"
  - "src/xpc_schema.rs"
created: "2026-09-01"
last_updated: "2026-09-02"
---

# Daemon + Agent Split

## Purpose

The macOS runtime separates root-only HID seizure from user-session input injection. `hagibis-daemon` runs in launchd's system domain, exclusively opens approved IOKit interfaces, and forwards raw reports. `hagibis-agent` runs as the console user in an Aqua session, applies device trust, parses and dispatches reports, injects CGEvent/NSEvent events, and serves GUI and CLI clients. This is the privileged path in the broader [Architecture](../architecture.md).

| Process | Privilege/session | Responsibility |
|---|---|---|
| `hagibis-daemon` | root, system domain | Authenticate the agent, enforce seize policy, own `IOHIDManager`, and route reports |
| `hagibis-agent` | unprivileged console user, Aqua session | Trust, parse, dispatch, inject, persist config, log, and serve the Unix socket |
| GUI/CLI/TUI | unprivileged user | Use the agent control socket; never access IOKit directly |

Both binaries have explicit unsupported-platform entry points. On macOS the binary entry points delegate to `daemon::run` and `agent::run`.

## Key Files

| File | Role |
|---|---|
| `src/daemon/auth.rs` | Executable-descriptor and process-instance admission |
| `src/daemon/slots.rs` | Bounded per-UID `Pending` and `Established` connection ownership |
| `src/daemon/mod.rs` | XPC server, current-console authorization, discovery, seize lifecycle, and forwarding |
| `src/daemon/policy.rs` | Compiled selector allowlist and pinned seize validation |
| `src/daemon/frame.rs` | Exact `raw_report` and discovery-result construction |
| `src/daemon/console.rs` | Current console UID polling through SystemConfiguration |
| `src/daemon/xpc_ffi.rs` | Minimal typed libxpc and SystemConfiguration bindings |
| `src/agent/xpc.rs` | Generation-tagged XPC client and strict native decoding |
| `src/agent/engine.rs` | Handshake state machine, replay checks, TOFU/dispatch pipeline, and daemon supervision |
| `src/agent/tofu.rs` | Identity evaluation and discovery-lease transaction state |
| `src/agent/rpc.rs` | Bounded NDJSON Unix-socket control plane |
| `src/agent/fs_security.rs` | Private directory, instance lock, and socket-inode checks |
| `src/agent/tcc.rs` | TCC preflight and system consent prompts |

## Runtime Flow

```mermaid
sequenceDiagram
    participant Hub as USB HID hub
    participant Daemon as Root daemon
    participant Agent as User agent
    participant Client as GUI / CLI
    participant WS as WindowServer
    Agent->>Daemon: hello {proto: "1.1"}
    Daemon-->>Agent: hello_reply
    Agent->>Daemon: seize_set with pinned selectors
    Daemon->>Hub: seize approved interfaces
    Hub-->>Daemon: raw report
    Daemon-->>Agent: raw_report with identity + seq
    Agent->>Agent: generation/replay check, trust, parse, dispatch
    Agent->>WS: inject mapped event
    Client->>Agent: NDJSON RPC over agent.sock
```

The agent owns the XPC connection on its pipeline thread and polls daemon status every five seconds. `NSApplicationLoad` establishes the WindowServer connection required by focus queries and NSEvent media-key posting. Accessibility status is preflighted; prompt RPCs can only ask macOS to show its normal consent UI and cannot grant TCC access.

## Daemon Admission and Slots

### Executable and process admission

Normal mode is fail-closed: unsigned development admission is disabled unless the daemon receives the exact, non-repeatable `--allow-unsigned-development-agent` flag. Unknown arguments are fatal. The development exception accepts only:

- an effective UID of at least 500 whose XPC euid and audit-token UID agree;
- the exact executable path `/Applications/HagibisMapping.app/Contents/Helpers/hagibis-agent`;
- a no-symlink path whose components are root-owned and not group/world writable;
- a root-owned, non-writable, regular executable final descriptor; and
- one unchanged process instance, identified by PID, UID, audit PID/UID, and process start time before and after descriptor inspection.

On macOS, each path component is opened descriptor-relative with `O_NOFOLLOW`; `fstat` supplies ownership, mode, device, and inode, and `F_GETPATH` must resolve back to the configured executable. The resulting descriptor/process identity is stored with the pending slot. `hello` repeats the complete observation and promotion succeeds only if it exactly matches the stored admission identity. This closes path replacement and PID-reuse windows.

This strict path mechanism is explicitly a local-development exception, not production code-signature verification. Production Developer ID signing and signed-code admission remain deferred. Consequently, normal mode admits no development agent and does not weaken itself automatically.

### `Pending` and `Established`

The daemon has eight UID slots. A newly admitted connection owns a `Pending` generation and has five seconds to send an exact XPC 1.1 `hello`; pending connections are not routable or authorized. A new connection for the same UID may replace only that UID's pending candidate. It does not evict a working `Established` connection.

Successful identity revalidation atomically promotes the exact pending connection to `Established`, then cancels the old established owner, if any. Expiry or failed promotion leaves the old established connection intact. Every callback and removal checks slot index, connection identity, and generation, so a delayed callback cannot act on a reused slot. The table never evicts another UID when full.

The slot table owns an XPC reference. Senders take a temporary retain while holding the slot lock and release it after sending, preventing disconnect-time use-after-free.

## Current-Console Authorization

`SCDynamicStoreCopyConsoleUser` is polled every 1.5 seconds. A missing name or `UINT32_MAX` means no console user. Only the `Established` slot whose UID equals the current console UID is authoritative:

- only it may call `seize_set`, `release`, or `discover`;
- only it receives `raw_report` traffic; and
- all other reports are dropped and counted.

A console-user transition atomically changes routing, clears the desired seize set, increments its generation, marks the new agent unready, and drains queued reports. The new console agent must submit a fresh pinned set.

## XPC 1.1 Contract

`src/xpc_schema.rs` is the transport-neutral authority. Both sides reject unknown message types, missing or extra fields, wrong native XPC types, zero request IDs, out-of-range integers, oversized values, and invalid success/error combinations. Strings reject empty, oversized, or interior-NUL values. Requests and replies use these exact top-level schemas:

| Type | Exact fields |
|---|---|
| `hello` | `type`, `id`, `proto` (`proto` must be `"1.1"`) |
| `status`, `release` | `type`, `id` |
| `seize_set` | `type`, `id`, `config` |
| `discover` | `type`, `id`, `selector`; selector is exactly `vid`, `pid`, `usage_page`, `usage` |
| `hello_reply` | `type`, `id`, `ok`; optional `proto`, `version`, `euid`, `console_uid`, `seize_active`, `error` |
| `status_reply` | `type`, `id`, `ok`; optional `error`, console/seize fields, counters, and deprecated `grace_left_s` |
| `seize_set_reply` | `type`, `id`, `ok`; optional `matches`, `error` |
| `release_reply`, `error` | `type`, `id`, `ok`; optional `error` |
| `raw_report` | `type`, `device_id`, `vid`, `pid`, `usage_page`, `usage`, `location`, `product`, optional `serial`, `report_id`, `seq`, `ns_ts`, `data` |
| `discover_reply`, `discover_event` | `type`, `id`, `discovery_id`, `lease_id`, `lease_ttl_ns`, `status`; either `results` or `error` |

`ok` is an integer boolean. A successful reply cannot include `error`; a failed reply must include it. A completed discovery must contain one to eight identities and no error. Error/timeout discovery must contain an error and no results. Identity results require canonical `device_id`, nonzero VID/PID/usage/location, nonempty product, and optional nonempty serial. Discovery TTL is between 1 ns and 30 seconds.

Raw data is 1–4096 bytes. `device_id` is exactly uppercase `0x%08X` and must equal `location`; `seq` is nonzero. `seize_set.config` is at most 4096 bytes, and its JSON uses `deny_unknown_fields` with at most eight matches.

## Pinned-Only Seizure and Release

The agent constructs `seize_set` only from entries with `trust = "pinned"`, complete VID/PID/usage values, and a nonzero location. The external `0x0C76:0x1710` device additionally needs its product pin. Pending, legacy, blocked, partial, and unlocated entries are omitted; if no usable pinned entries remain, the agent sends `release`. There is no auto-pin or auto-seize path.

```rust
if identity.trust != crate::config::types::Trust::Pinned {
    continue;
}
let Some(location) = identity.location_id_u64().filter(|v| *v != 0) else {
    continue;
};
```

The daemon independently limits requests to the compiled matrix of VID/PID pairs `(0x05AC, 0x029C)` and `(0x0C76, 0x1710)` and usages `(1, 6)` and `(12, 1)`. Every match requires nonzero `location`; the external pair also requires the exact product `UC-1102AG`. A nonempty accepted set arms the worker and increments its generation. The worker opens only if that generation and set are still current after IOKit returns.

Boot holds nothing. `release`, an engine stop, loss of readiness, or loss of the authoritative connection releases the active manager on the next 50 ms worker tick. Disconnect does not retain readiness: reconnecting and completing `hello` is insufficient; a fresh accepted `seize_set` is required. `grace_left_s` remains on `status_reply` only for wire compatibility and is always zero—there is no grace period. Console switches clear desired intent entirely.

The dedicated seize thread owns `IOHIDManager`, pumps its run loop, and drains a bounded raw collector. Its close-first reopen and `Drop` behavior complement the [Anti-Zombie Safety Architecture](../concepts/anti-zombie.md).

## Non-Seizing Discovery and Device Trust

Discovery is a separate, non-seizing worker. It accepts one allowlisted coarse selector only when the caller is the established console agent and both the engine and seize are stopped. The daemon permits one active operation, uses a capacity-one worker channel, applies a three-second deadline, and quarantines a timed-out operation until the worker becomes available. Results are returned only to the exact requesting slot connection and generation.

The authoritative observed interface identity is:

- VID and PID;
- usage page and usage;
- nonzero IOKit LocationID;
- required product string; and
- serial string when the device supplies one.

The canonical trust key is `0xvvvv:0xpppp:0xwwww:0xuuuu:0xllllllll`. Pinning writes the observed location, product, and optional serial. Runtime acceptance requires exact location and product; if a serial was pinned, it must also match. A serial-less pin therefore retains physical-device spoofing risk.

The [configuration](../config/config-toml.md) trust gate is fail-closed:

| Trust/config state | Runtime result |
|---|---|
| no exact VID/PID/usage entry | Reject |
| `blocked` | Reject and count |
| `pending` or `legacy` | Observe only; reject |
| `pinned` with missing/mismatched identity | Reject and notify |
| `pinned` with authoritative identity match | Parse, dispatch, and inject |

There is no first-frame auto-pin. A user must stop the engine, run discovery for an exact pending selector, and call `TrustPin` or `TrustBlock` using the returned lease token.

### Lease and persistence transaction

Each control-socket connection receives a collision-checked random 128-bit session ID from `/dev/urandom`. After daemon discovery, the agent mints a separate collision-checked random 128-bit lease token. The lease is bound to the socket session, daemon generation, config-entry index, exact selector, discovery ID, observed identity set, and the daemon-supplied TTL deadline. Disconnect revokes that session's available leases.

Trust mutation is a transaction: `Available` → `Reserved` → `Persisting` → consumed. Reservation verifies token ownership, TTL, daemon generation, entry, selector, and exact selected identity. Under the serialized config writer, the agent rechecks that the entry is still pending for pinning, copies the authoritative identity, validates the config, admits persistence, saves atomically, swaps live config, and consumes the lease. Failures roll back only while reuse is still safe; disconnect/expiry marks active work cancelled. Once persistence has linearized, completion is allowed to finish so durable and live state cannot diverge. Lease storage is bounded to 1,024 globally and 64 per session.

## Replay and Generation Protection

Every XPC client connection receives a monotonically increasing local generation. Libxpc callbacks publish only for the active generation, and all pending replies are correlated by request ID, expected reply type, generation, and deadline. Before `hello_reply`, any nonterminal message other than the exact pending hello response is a protocol failure; a second hello after readiness is also fatal.

Raw reports are tracked independently per complete interface key and connection generation. Sequence zero, duplicates, backwards/old values, and frames from stale generations are rejected. Sequence wrap is accepted only in the forward half of the `u64` space. Reconnect clears sequence history, current observations, announcements, and reusable leases.

## Agent Control Plane Security

The agent stores `config.toml`, `agent.lock`, and `agent.sock` under `~/Library/Application Support/override-hub`. Startup creates the tree with restrictive umask, verifies safe ownership and directory types, forces the agent directory to `0700`, and takes a nonblocking `0600` `O_NOFOLLOW` instance lock. See [Configuration Security](../concepts/config-security.md) for config persistence details.

The socket is an owned Unix socket with mode `0600`. Before unlinking a stale or shutdown socket, the agent verifies owner, type, mode, device, and inode through a no-follow parent directory descriptor, then uses `unlinkat`. A live listener or unsafe replacement is never removed.

RPC resource limits are explicit: at most 32 connections, one 64 KiB NDJSON frame, one queued request per client worker, 64 outbound frames, a 10-second initial handshake timeout, five-minute idle timeout, and five-second write timeout. Full queues cause rejection or disconnection instead of unbounded allocation. One writer thread serializes responses and notifications; slow log followers may lose log lines and slow general subscribers are removed. The agent is the single config and log writer, with a 500-line in-memory log ring.

## Signing Status

Production signing and signed peer validation are deferred. The currently implemented exception is suitable only for explicit local development: it must be enabled by the daemon flag and still requires the exact root-controlled application path, secure executable descriptor, and stable process identity. Without that opt-in, normal mode fails closed and rejects the unsigned agent; the daemon also defaults to no seizure until an authenticated, established current-console agent submits a valid pinned set.

## Related

- [IPC Protocol](../api/ipc-protocol.md)
- [Configuration File Reference](../config/config-toml.md)
- [Swift GUI](./swift-gui.md)
- [macOS Backend](../modules/backend-macos.md)
- [HID Module](../modules/hid.md)
- [Mapping Engine](../modules/engine.md)
- [CLI Entry Point](../modules/cli.md)
