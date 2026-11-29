---
title: "Architecture"
description: "Privilege-separated macOS architecture, trust boundary, protocols, and input data flow"
category: "root"
source_files:
  - "src/lib.rs"
  - "src/bin/hagibis-daemon.rs"
  - "src/bin/hagibis-agent.rs"
  - "src/daemon/mod.rs"
  - "src/daemon/auth.rs"
  - "src/daemon/policy.rs"
  - "src/daemon/slots.rs"
  - "src/daemon/frame.rs"
  - "src/agent/mod.rs"
  - "src/agent/engine.rs"
  - "src/agent/rpc.rs"
  - "src/agent/tofu.rs"
  - "src/agent/xpc.rs"
  - "src/protocol.rs"
  - "src/xpc_schema.rs"
created: "2026-06-25"
last_updated: "2026-09-02"
---

# Architecture

## Overview

Override Hub uses a privilege-separated macOS runtime. A root launch daemon owns exclusive IOKit access to approved HID interfaces, while an unprivileged launch agent in the current console user's Aqua session owns configuration, trust decisions, HID parsing, mapping dispatch, focus lookup, and synthetic event injection. GUI and CLI processes are control clients of the agent rather than alternate mapping runtimes.

The runtime has two versioned boundaries:

- **[XPC 1.1](./api/ipc-protocol.md)** connects the root daemon to the per-user agent. It carries strict typed dictionaries for handshake, status, discovery, seizure control, release, and raw reports.
- **NDJSON 1.0** connects the agent to GUI and CLI clients through a mode-`0600` Unix socket. Each client must send `Hello` before other requests and may receive responses and pushed notifications.

On Windows the split collapses into a single per-user process
(`hagibis-agent.exe`, see `agent::win_engine`): RawInput exclusion + the
`WH_KEYBOARD_LL` hook need no elevation, so no root daemon exists — the
Windows `hagibis-daemon.exe` entry point exits with a pointer to the agent.
The control plane is a named pipe instead of the Unix socket; the NDJSON 1.0
wire protocol is identical (see `docs/protocol.md`).

## Component Diagram

```mermaid
graph TD
    HID["Approved HID interfaces"] --> DAEMON["Root launch daemon<br/>IOKit discovery, seize, framing"]
    CONSOLE["Current-console monitor"] --> DAEMON
    DAEMON -->|"strict Mach XPC 1.1"| AGENT["Console-user launch agent"]
    AGENT --> TRUST["Trust gate and HID parser"]
    TRUST --> ENGINE["Mapping dispatcher and focus resolver"]
    ENGINE --> INJECT["CoreGraphics / NSEvent injection"]
    GUI["Swift GUI"] <-->|"NDJSON 1.0<br/>Unix socket 0600"| AGENT
    CLI["CLI client"] <-->|"NDJSON 1.0<br/>Unix socket 0600"| AGENT
    AGENT --> CONFIG["Per-user config and trust pins"]
```

The [daemon-agent component](./components/daemon-agent.md) is the security boundary. The daemon alone touches IOKit and accepts only policy-approved seizure requests. The agent contains the reusable [HID parser](./modules/hid.md) and [mapping engine](./modules/engine.md), but receives reports from XPC instead of opening the device itself. The [Swift GUI](./components/swift-gui.md) and [CLI](./modules/cli.md) use the same agent-owned control plane.

## Runtime Responsibilities

### Root daemon

`hagibis-daemon` is launched in the system domain as root. It:

- authenticates an XPC peer from its audit PID/UID, process start snapshot, executable descriptor, and secure no-follow path;
- maintains a bounded slot table for UIDs `>= 500`;
- polls the current console UID and routes reports only to that UID's established connection;
- performs non-exclusive discovery and exclusive, pinned IOKit seizure on a dedicated run-loop thread;
- validates every requested VID/PID/usage/location/product tuple against a compiled allowlist;
- frames captures as bounded `raw_report` XPC dictionaries with identity, sequence, timestamp, and bytes;
- releases immediately when readiness is lost, the console user changes, or an accepted `release` clears the desired set.

The daemon starts with no desired seizure. It cannot capture an arbitrary keyboard merely because it is running as root.

### Console-user agent

`hagibis-agent` runs unprivileged in the console user's Aqua session. It is the single owner of the per-user [configuration](./modules/config.md), trust pins, log stream, and control socket. Its pipeline thread owns the XPC connection and executes this order for every accepted frame:

1. validate the strict XPC frame and copy it into owned Rust data;
2. reject stale connection generations and replayed or non-increasing per-interface sequence numbers;
3. observe the complete interface identity and apply the trust gate;
4. parse raw HID bytes into a typed report;
5. resolve the focused application and dispatch its mapping;
6. inject the resulting event through the [macOS backend](./modules/backend-macos.md).

Pending, legacy, blocked, missing, or identity-mismatched entries fail closed before parsing and dispatch. Only pinned entries whose location and product match are injectable; a configured serial, when present, must match as well.

### GUI and CLI clients

The agent listens at `~/Library/Application Support/override-hub/agent.sock`. The NDJSON API supports engine control, status, config operations, log following, TCC operations, discovery, and trust changes. A single writer thread per connection serializes replies and notifications so pushed events cannot interleave at the byte level with responses. Frame size, connection count, queue depth, handshake, idle, and write time are bounded.

## Connection Lifecycle and Routing

### Pending to Established

Daemon admission creates a **Pending** slot owner with a fresh generation and a five-second `hello` deadline. A Pending connection is not live and cannot receive reports or invoke privileged operations. Reconnecting with the same UID may replace only that UID's Pending owner; an existing Established owner remains authoritative during the new handshake.

The first valid `hello` must specify XPC protocol `1.1`. Before promotion, the daemon repeats peer admission and requires the process and executable identities to equal the snapshots stored with the Pending owner. Exact UID, slot, connection pointer, and generation must all match. Successful promotion moves the Pending owner to **Established** and only then cancels the previous Established connection. Duplicate, late, or stale-generation handshakes cannot promote or remove another owner.

### Current-console authority

Multiple UIDs may have established slots, but only the slot whose UID equals the polled current console UID is authoritative. The daemon accepts `seize_set`, `release`, and `discover` only from that connection and forwards raw reports only to it. With no current-console agent, reports are dropped and counted.

A console-user transition clears the desired match set, increments the control generation, marks the agent unready, and drains queued reports. The seize worker consequently releases its manager. A disconnected current-console connection also clears readiness; the next worker tick releases any active seizure. There is no disconnect grace period—`grace_left_s` remains only as a compatibility status field fixed at zero.

## Data Flow

```mermaid
sequenceDiagram
    participant Client as GUI / CLI
    participant Agent as Console-user agent
    participant Daemon as Root daemon
    participant IOKit as IOKit HID device
    participant Gate as Trust / parse / dispatch
    participant OS as macOS event system

    Client->>Agent: NDJSON Hello 1.0, then EngineStart
    Agent->>Daemon: XPC hello {proto: 1.1}
    Daemon-->>Agent: hello_reply
    Agent->>Daemon: seize_set with pinned selectors
    Daemon->>IOKit: seize exact location/product interfaces
    IOKit-->>Daemon: raw HID callback
    Daemon->>Daemon: validate, sequence, frame, console-route
    Daemon-->>Agent: raw_report over XPC
    Agent->>Gate: generation/replay check, trust, parse, dispatch
    Gate->>OS: inject mapped event
    Agent-->>Client: status and pushed notifications
    Client->>Agent: EngineStop
    Agent->>Daemon: release
    Daemon->>IOKit: release immediately
```

The daemon assigns a nonzero global sequence to each forwarded frame. The agent tracks monotonic sequence progress independently for each interface and resets that state only for a new XPC generation. Replies are accepted only when request ID, expected reply type, connection generation, and deadline match an outstanding request.

## First-Use Trust and Discovery

First use is deliberately fail-closed. Default or migrated entries remain `pending` or `legacy`, so the agent does not include them in `seize_set` and their frames cannot reach injection. To establish trust:

1. A GUI or CLI client stops the engine; discovery is refused while the engine is enabled or seizure is active.
2. The client requests `DeviceDiscover` for an exact pending config selector and entry index.
3. The daemon verifies current-console authority and its coarse allowlist, then performs bounded, non-seizing discovery on a separate worker.
4. A complete result returns canonical device identities and a daemon TTL of at most 30 seconds.
5. The agent mints a random lease token bound to the client session, daemon generation, config entry, selector, discovered identities, and deadline.
6. `TrustPin` or `TrustBlock` reserves that single-use lease, revalidates the selected identity and unchanged config entry, persists location/product/optional serial, consumes the lease, and requests reconciliation.
7. After pinning, `EngineStart` produces a pinned `seize_set`; only then can the daemon seize that exact interface.

Available leases disappear on expiry or client disconnect. Reserved leases are cancelled on disconnect and cannot be reused; persistence has an explicit reservation phase so a failed save can roll back safely, while a completed durable write consumes the token. Reconnects invalidate leases from older daemon generations.

## Seizure Policy

The agent serializes only complete `trust = "pinned"` entries with nonzero location IDs. The daemon independently restricts requests to:

- VID/PID `05AC:029C` or `0C76:1710`;
- usage `(1, 6)` for keyboard or `(12, 1)` for consumer control;
- a mandatory nonzero IOKit location;
- exact product `UC-1102AG` for `0C76:1710`.

The third-party product requirement is enforced both when constructing and validating the seizure set. Discovery accepts only the coarse allowlisted VID/PID/usage selector and cannot itself seize a device. An empty set is not an ambiguous stop command; the agent must send the dedicated `release` RPC.

## Key Design Decisions

### Privilege separation

- **Context**: Exclusive IOKit seizure requires root authority, while config parsing, trust persistence, focus lookup, and event injection should run with user privileges.
- **Decision**: Keep only admission, policy, discovery, seizure, capture, and console routing in the root daemon. Run the mapping engine and all user-facing APIs in the console-user agent.
- **Consequences**: A compromised client cannot directly access IOKit, and a compromised agent can request only compiled allowlisted, pinned device tuples.

### Strict protocols at both boundaries

- **Context**: Both boundaries carry security-sensitive identity and control data.
- **Decision**: XPC 1.1 rejects unknown fields, wrong native types, zero or oversized values, inconsistent device IDs, malformed reply shapes, and protocol-order violations. NDJSON 1.0 requires a per-connection handshake and bounded line framing.
- **Consequences**: Protocol evolution must be explicit, but malformed or ambiguous messages fail closed before affecting seizure or injection.

### Generation and replay isolation

- **Context**: Asynchronous XPC callbacks and reconnects can deliver messages from obsolete connections.
- **Decision**: Tag daemon slots and agent XPC clients with monotonically increasing generations. Correlate replies by ID, kind, generation, and deadline; correlate raw reports by generation and increasing per-interface sequence.
- **Consequences**: Delayed callbacks, duplicate frames, stale replies, and old discovery leases cannot act on a replacement session.

### Immediate release over continuity

- **Context**: Holding a keyboard interface after the authoritative agent disappears or the console user changes is unsafe.
- **Decision**: Readiness is required to keep an active seizure. Release on explicit stop, console transition, disconnect, missing configuration, or stale reopen; close before every reopen.
- **Consequences**: Brief agent interruptions stop mapping instead of retaining privileged capture. Reconnection must complete a fresh handshake and resend the desired pinned set.
