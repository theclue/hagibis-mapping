---
title: "IPC Protocol"
description: "Authoritative client NDJSON 1.0 and privileged daemon-agent XPC 1.1 wire contracts, discovery leases, failure handling, and security invariants"
category: "api"
source_files:
  - "docs/protocol.md"
  - "src/protocol.rs"
  - "src/xpc_schema.rs"
  - "src/daemon/xpc_schema.rs"
  - "src/daemon/frame.rs"
  - "src/agent/rpc.rs"
  - "src/agent/xpc.rs"
created: "2026-09-02"
last_updated: "2026-09-02"
---

# IPC Protocol

Override Hub has two independently versioned IPC layers. GUI and CLI clients use
NDJSON 1.0 to reach the per-user agent; the agent alone uses native Mach XPC 1.1
to reach the privileged daemon. See [Daemon + Agent Split](../components/daemon-agent.md),
[CLI Entry Point](../modules/cli.md), and [Swift GUI](../components/swift-gui.md).

| Layer | Version | Transport | Participants | Encoding |
|---|---:|---|---|---|
| Client control | 1.0 | Unix socket `agent.sock` | GUI/CLI ↔ agent | UTF-8 JSON, one object per line |
| Privileged channel | 1.1 | Mach service `com.gabrielebaldassarre.override-hub.daemon` | Agent ↔ root daemon | Native typed XPC dictionaries |

## Client NDJSON Protocol 1.0

### Framing and frame discrimination

- Each frame is one UTF-8 JSON object terminated by `\n`. Readers strip a
  trailing `\r`, tolerate fragmented or coalesced reads, and skip blank lines.
- A frame is limited to **65,536 bytes excluding `\n`**. The bound is enforced
  while reading, including when a peer never sends a newline.
- EOF delivers a final nonblank unterminated frame once, then means the peer is
  gone. Invalid JSON and oversized frames are errors, not keep-alives.
- Frames are decoded in this order: Request (`id` and `method`), Notification
  (`event`), then Response (`id` without `method` or `event`). Unknown object
  members are ignored except in the explicitly strict discovery structures.
- A Response must contain exactly one of `result` or `error`; `result: null` is
  a valid result. An error is `{code: i64, msg: string}` with code at least 1;
  callers must not parse the human-readable message.

```json
{"id":1,"method":"EngineStart"}
{"id":1,"result":{"state":"running"}}
{"id":2,"error":{"code":2,"msg":"engine stopped"}}
{"event":"LogLine","payload":{"level":"info","line":"device seized pid=0x045e"}}
```

`method` is externally tagged: parameterless variants are strings; variants
with data are one-key objects. `params` is an optional request-level
forward-compatibility field and is not used by current senders.

### Hello and connection lifecycle

The first request on every connection must be `Hello`. The agent accepts exactly
version `1.0`; another request first receives error code 1, and a mismatched
version receives `unsupported protocol version`.

```json
{"id":0,"method":{"Hello":{"version":"1.0"}}}
{"id":0,"result":{"version":"1.0","agent":"hagibis_hub_mapper 0.1.1"}}
```

| Limit or behavior | Value |
|---|---:|
| Concurrent client connections | 32 |
| Per-connection outbound response/event queue | 64 lines |
| Request worker queue | 1 request |
| Hello read timeout | 10 s |
| Idle read timeout after first frame | 5 min |
| Socket write timeout | 5 s |

The socket is created mode `0600` inside a validated secure directory. One
reader thread dispatches requests; one writer thread serializes responses and
events in queue order. A full outbound queue drops the attempted enqueue rather
than blocking the engine. A busy request worker returns code 3 when that error
can be queued. The 33rd connection is closed before session state or threads are
created. Client-originated notification frames are silently ignored.

On EOF, timeout, framing error, or writer failure, the agent revokes every lease
for that random session, cancels its pending operations, unsubscribes events,
and closes the connection. Clients reconnect and send a fresh `Hello` before
anything else; no pending request or lease survives reconnection.

### Methods

| Method | Data | Successful result |
|---|---|---|
| `Hello` | `{version}` | `{version, agent}` |
| `EngineStart` | — | `{state}` and one `EngineStateChanged` event |
| `EngineStop` | — | `{state}` and one `EngineStateChanged` event |
| `EngineStatus` | — | `{state, devices, blocked, daemon}` |
| `ConfigGet` | — | Full live configuration object |
| `ConfigSave` | `{json}` | `{path}` and `ConfigReloaded` |
| `ConfigReload` | — | `{}` and `ConfigReloaded` |
| `LogTail` | `{follow}` | `{lines, follow}`; `true` enables `LogLine` |
| `TccStatus` | — | `{entries, seize}` |
| `TccTriggerPrompt` | `{which}` | `{}`; `which` is `input_monitoring` or `accessibility` |
| `TrustList` | — | `{devices}` |
| `DeviceDiscover` | `{selector:{vid,pid,usage_page,usage},index}` | Discovery result described below |
| `TrustPin` | `{device_id,lease_token}` | `{committed:true,apply_pending}` |
| `TrustBlock` | `{device_id,lease_token}` | `{committed:true,apply_pending}` |

Unknown methods and malformed arguments produce an error response rather than
intentionally dropping the connection. `ConfigSave` and trust commits use the
hardened persistence path described in [Configuration Security](../concepts/config-security.md).

### Events

Events are agent-to-client notifications with an `event` string and optional
`payload`.

| Event | Payload |
|---|---|
| `EngineStateChanged` | `{state}` |
| `DeviceAttached` | `{device_id,name}` |
| `DeviceSeized` | `{device_id}` |
| `DeviceRejected` | `{device_id,reason}` |
| `TccDenied` | `{which}` |
| `ConfigReloaded` | `{}` |
| `TrustPinRequest` | `{device_id,name}` |
| `LogLine` | `{level,line}` |

## Privileged XPC Protocol 1.1

### Native types and exact schemas

XPC messages are native dictionaries, not JSON strings. Dictionary keys are
closed: missing required keys, extra keys, wrong native types, out-of-range
integers, empty bounded strings, and interior NULs are rejected. Types map as
follows:

| Schema kind | Native XPC type |
|---|---|
| String | XPC string |
| `UInt64`, `UInt32`, `UInt16`, `UInt8`, `BoolInt` | XPC `uint64`, range-checked |
| `BoolInt` | Integer `0` or `1`, never an XPC boolean |
| Bytes | XPC data object |
| Object | XPC dictionary |
| Array | XPC array |

Requests have these exact keys:

| `type` | Required keys and types |
|---|---|
| `hello` | `type:string`, `id:uint64`, `proto:string` |
| `status` | `type:string`, `id:uint64` |
| `seize_set` | `type:string`, `id:uint64`, `config:string` |
| `release` | `type:string`, `id:uint64` |
| `discover` | `type:string`, `id:uint64`, `selector:dictionary` |

The `selector` dictionary is exactly four nonzero `uint16` values: `vid`,
`pid`, `usage_page`, and `usage`.

```json
{"type":"hello","id":1,"proto":"1.1"}
{"type":"status","id":2}
{"type":"seize_set","id":3,"config":"{\"matches\":[]}"}
{"type":"release","id":4}
{"type":"discover","id":5,"selector":{"vid":3190,"pid":5904,"usage_page":12,"usage":1}}
```

Replies/events use these closed key sets; fields after the semicolon are
optional:

| `type` | Required; optional keys |
|---|---|
| `hello_reply` | `type,id,ok`; `proto,version,euid,console_uid,seize_active,error` |
| `status_reply` | `type,id,ok`; `error,console_uid,agent_connected,seize_state,captured,forwarded,dropped_no_console_agent,raw_queue_lost,rejected_low_uid,evictions,policy_rejects,send_errors,seize_opens,seize_failures,grace_left_s` |
| `seize_set_reply` | `type,id,ok`; `matches,error` |
| `release_reply` | `type,id,ok` |
| `error` | `type,id,ok` |
| `raw_report` | `type,device_id,vid,pid,usage_page,usage,location,product,report_id,seq,ns_ts,data`; `serial` |
| `discover_reply` / `discover_event` | `type,id,discovery_id,lease_id,lease_ttl_ns,status`; `results,error` |

All request/reply/discovery IDs are nonzero. Replies match their request `id`.
For ordinary replies, `ok:1` forbids `error`, while `ok:0` requires it;
`grace_left_s` is deprecated and reported as zero. `seize_state` is `0` (off)
or `1` (active).

### Hello-first and generation isolation

The first accepted message must be exactly a valid `hello` for protocol `1.1`.
No status, lifecycle, discovery, or report traffic is accepted before the
matching successful `hello_reply`. Each agent XPC connection receives a
monotonically increasing local generation. The event callback publishes only
events from the active generation, so late replies and reports from a cancelled
connection cannot affect its replacement.

Terminal XPC errors end the session and drive reconnection. Retry delay is
`min(base × 2^min(attempt,6), cap)`, with attempt zero as the first retry. A new
connection must repeat `hello` and submit a fresh desired seize set; it does not
inherit seizure intent or discovery authority from the old generation.

### Raw identity and pinned seizure

`raw_report.data` is a native XPC data object of **1..=4096 bytes**. `config` in
`seize_set` is **1..=4096 bytes**, and at most eight matches are accepted.
Product and serial strings are at most 256 bytes; serial is optional. Reports
also require nonzero `seq`, nonzero identity components, and `report_id <= 255`.

The daemon supplies authoritative raw identity on every report. Only complete,
Pinned runtime selectors are sent in `seize_set`; Pending and Legacy entries are
observation-only, and discovery itself never seizes. A report not matching the
requested/pinned identity is not eligible for dispatch.

## Discovery and Trust Transaction

`DeviceDiscover` accepts only an exact Pending config entry, with selector
fields all nonzero and `index <= 255`. The engine and daemon seizure must both
be stopped. The daemon observes without seizing and returns at most eight
identities.

| Layer | Complete result | Failure result |
|---|---|---|
| XPC 1.1 | `status:"complete"`, nonzero `discovery_id`, nonzero `lease_id`, `lease_ttl_ns`, nonempty `results` | `status:"error"` or `"timeout"`, `error`, no `results` |
| NDJSON 1.0 | `status:"complete"`, `discovery_id`, opaque `lease_token`, locally computed `expires_in_ms`, nonempty `identities` | RPC error for pipeline/timeout failures |

XPC `lease_ttl_ns` is relative and must be in `1..=30,000,000,000`; the agent
converts it into a local monotonic deadline. The agent mints a CSPRNG-backed
opaque token and records the discovery ID, daemon generation, client session,
config index, exact selector, deadline, and observations.

The client must send `TrustPin` or `TrustBlock` on the **same NDJSON connection**
with one returned identity's five-component interface key and the lease token.
Admission verifies the token is current, unexpired, unused, from the same
session and daemon generation, for the same entry/selector, and that the chosen
identity was actually observed.

The commit is serialized with other config writes:

1. Reserve the lease and clone the current config.
2. Recheck selector, entry, trust state, and nonzero observed location.
3. Write trust, location, product, and optional serial into the clone.
4. Validate the full config and move the lease to Persisting.
5. Save durably, then swap the in-memory config.
6. Commit and consume the lease, reset announcements, and request exactly one
   reseize/reconciliation.

Before persistence, failure or disconnect can roll the reservation back. Once
the disk write linearizes, cancellation and TTL expiry cannot undo the durable
decision. A successful response always has `committed:true`; `apply_pending:true`
means the config commit succeeded but the reseize command could not be queued,
so runtime reconciliation remains pending. A token cannot authorize a second
decision.

## Device Identifier Forms

Two identifiers coexist and must never be normalized into one another:

| Context | Canonical form | Meaning |
|---|---|---|
| XPC `raw_report` and discovery identity `device_id` | `0xLLLLLLLL` | IOKit LocationID only; uppercase hex, exactly eight digits |
| NDJSON `TrustPin` / `TrustBlock` `device_id` | `0xvvvv:0xpppp:0xwwww:0xuuuu:0xllllllll` | VID, PID, usage page, usage, LocationID; lowercase fixed-width hex |

For XPC identity, `device_id` must equal `format!("0x{location:08X}")` exactly;
zero location is invalid. Example raw ID: `0x01A2B3C4`. Example trust key from
the source tests: `0x05ac:0x029c:0x0001:0x0006:0x00aa00bb`. The obsolete
three-component `vid:pid:location` shape is rejected by trust RPCs.

## Failure and Security Invariants

- **Fail closed on schema drift:** XPC rejects unknown keys and wrong native
  types; NDJSON discovery structs reject unknown fields. Raw identity is checked
  against location before use.
- **Hello first, every time:** neither transport carries authority across a
  reconnect. XPC generation filtering rejects stale asynchronous traffic.
- **No implicit trust:** Pending and Legacy identities do not dispatch, autopin,
  or normally seize. Only explicit leased Pin/Block decisions persist.
- **No seizing during discovery:** discovery is observation-only and requires
  the current seizure to be stopped.
- **Bounded memory and backpressure:** NDJSON frames, connection count, queues,
  XPC config, reports, matches, identity strings, and discovery results are all
  bounded before allocation or forwarding.
- **Session-confined capability:** a lease token is bound to one random client
  session, daemon generation, selector, entry, TTL, and observed identity, and
  is single-use. Disconnect revokes it.
- **Durable-before-apply:** trust configuration is validated and saved before
  the in-memory swap and reseize. Runtime apply failure is reported separately
  through `apply_pending`, never as a false persistence failure.
- **Privilege separation:** client applications never access privileged XPC;
  the user agent mediates policy, while the daemon forwards native raw bytes and
  performs only validated pinned seizure.
