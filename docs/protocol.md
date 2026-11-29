# Override Hub — IPC wire protocol

JSON-RPC-style request/response plus unsolicited push events, shared by the
Rust agent, Rust CLI and the Swift GUI.  Canonical Rust types live in
`src/protocol.rs` — this document is the reference for re-implementing them
(Swift `Codable`).  Any code drift is a bug; fix the code or this doc, never
silently.

The NDJSON GUI/CLI protocol remains version **1.0**; the privileged XPC
protocol below is independently versioned at **1.1**.

## Framing (NDJSON)

- One JSON object per line, UTF-8, terminated by `\n`.
- Readers MUST skip blank / whitespace-only lines (keep-alives tolerated).
- A stream endpoint carries all three frame types in both directions:
  - macOS/Unix: Unix socket `~/Library/Application Support/override-hub/agent.sock`
    (mode 0600, peer-uid checked).
  - Windows: named pipe `\\.\pipe\com.gabrielebaldassarre.override-hub.agent`
    (byte mode, ACL `D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;IU)` — SYSTEM,
    Administrators, interactive user). Same NDJSON 1.0 frames; the Rust
    `StreamTransport` trait (`src/protocol.rs`) abstracts both.
- End-of-stream (EOF) means the peer is gone; clients should reconnect and
  re-run the handshake.

## Frame types

Distinguished by shape (untagged), checked in this order:

1. **Request** — has `id` (integer) **and** `method`.
2. **Notification** — has `event` (string).
3. **Response** — has `id`, no `method`, no `event`; exactly one of
   `result` / `error`.

```json
{"id":1,"method":"EngineStart"}
{"id":1,"result":{"state":"running"}}
{"id":2,"error":{"code":2,"msg":"engine stopped"}}
{"event":"LogLine","payload":{"level":"info","line":"device seized pid=0x045e"}}
```

`params` may appear on a Request as a forward-compat escape hatch; senders
omit it today, receivers must ignore unknown members everywhere.

## Handshake & versioning

The first frame of every connection MUST be `Hello`. The agent replies with
its own supported `version`. Rule: the **minor** protocol version only grows
additively (new methods/events/fields); breaking changes bump the major. A
client that gets a major it cannot speak must disconnect and tell the user to
update.

```json
{"id":0,"method":{"Hello":{"version":"1.0"}}}
{"id":0,"result":{"version":"1.0","agent":"hagibis_hub_mapper 0.1.1"}}
```

## Method enum encoding

`method` uses serde's default externally-tagged form: parameterless methods
are plain strings; methods with data are single-key objects, e.g.
`"method": {"ConfigSave": {"json": {...}}}`.  Names are PascalCase **exactly**
as written below.

## Methods

| Method | Params | Result (on success) | Meaning |
|---|---|---|---|
| `Hello` | `version: str` | `{version, agent}` | Handshake, must be first. |
| `EngineStart` | — | `{state}` | Start the mapping engine. |
| `EngineStop` | — | `{state}` | Stop the engine (releases all devices). |
| `EngineStatus` | — | `{state, devices: []}` | Snapshot; `state` ∈ `stopped`/`starting`/`running`/`error`. |
| `ConfigGet` | — | full config as JSON (TOML-derived object) | Read live config. |
| `ConfigSave` | `json: object` | `{path}` | Persist config (validated server-side). |
| `ConfigReload` | — | `{}` | Re-read config from disk. |
| `LogTail` | `follow: bool` | `{lines: []}` | Recent log lines; `follow=true` also arms `LogLine` notifications. |
| `TccStatus` | — | `{entries: []}` | macOS TCC permission status. |
| `TccTriggerPrompt` | `which: str` (`"input_monitoring"` \| `"accessibility"`) | `{}` | Fire the system consent prompt. |
| `TrustList` | — | `{devices: [{device_id, name, pinned, blocked}]}` | Known devices. |
| `DeviceDiscover` | `{selector: {vid,pid,usage_page,usage}, index: u32}` | `{status, discovery_id, lease_token, expires_in_ms, identities}` | Observation-only discovery for one exact pending entry; no seize. |
| `TrustPin` | `{device_id, lease_token}` | `{committed: true, apply_pending: bool}` | Consume the current session/generation lease and pin one observed interface. |
| `TrustBlock` | `{device_id, lease_token}` | `{committed: true, apply_pending: bool}` | Consume the current session/generation lease and block one observed interface. |

Unknown method or bad params → `error` response, never a dropped connection.
Error `code` is an implementation-defined `i64` (≥1); `msg` is
human-readable and must not be parsed programmatically.

## Events (agent → clients)

`event` is the event name string; data rides in `payload` (may be omitted).

| Event | Payload | Fired when |
|---|---|---|
| `EngineStateChanged` | `{state}` | Engine state transitions. |
| `DeviceAttached` | `{device_id, name}` | New HID device seen. |
| `DeviceSeized` | `{device_id}` | Engine grabbed exclusive access. |
| `DeviceRejected` | `{device_id, reason}` | Device not in trust list. |
| `TccDenied` | `{which}` | Action blocked by missing TCC permission. |
| `ConfigReloaded` | `{}` | Successful reload/save-and-reapply. |
| `TrustPinRequest` | `{device_id, name}` | GUI should ask the user to pin/block. |
| `LogLine` | `{level, line}` | New log output while `LogTail{follow:true}` is active. |

Pending and Legacy trust states are observation-only: they produce no
dispatch, autopin, or normal seize. Discovery is deliberately non-seizing;
only an explicit trust decision can make an entry Pinned or Blocked.

## Swift client notes (Codable + Network.framework)

- **Types**: model `Request`/`Response`/`Notification` as structs mirroring
  the JSON above; the agent ignores unknown fields, and Codable does too by
  default — stay additive.  Use `JSONEncoder`/`JSONDecoder` per line.
- **Method**: because Rust enum cases are PascalCase, give the Swift `Method`
  enum explicit `CodingKeys` raw values (e.g. `case engineStart` ↔
  `"EngineStart"`), or an `enum Method: Codable` whose synthesized
  externally-tagged form is customized per case with associated-value structs.
- **Frame demux**: decode into a neutral `[String: Any]`/`JSONValue` first (or
  an untagged Swift sum via `init(from:)` trying each case in Request →
  Notification → Response order); do **not** rely on key-order or `try?` over
  all cases blindly — a `Response`-shaped decode would otherwise swallow
  `Request`s.
- **Framing over NWConnection**: use `send(content: json + UInt8(0x0A))`; in
  `receive(minimumIncompleteLengthOf: 1, maximumLengthOf: …)` accumulate into
  a buffer and split complete lines on `\n` (handle partial lines and
  multiple lines per callback).  Strip `\r` defensively.
- **Connection**: `NWConnection` to the agent's Unix socket path
  (`NWEndpoint.hostPort(host: .unixSocketPath(path), port: 0)` style). The
  same line protocol will later run over a Windows named pipe — keep all
  transport concerns behind one small `Transport` protocol so the pipe swap is
  drop-in.
- **Reconnect**: on `wait(.ready)` after a `failed`, re-send `Hello` before
  any other request.

## Privileged XPC protocol (1.1)

The root launchd daemon exposes only the Mach XPC service named
`com.gabrielebaldassarre.override-hub.daemon`. This is distinct from the
additive NDJSON socket protocol above. A transport-authenticated connection
must first send exactly `{"type":"hello","id":N,"proto":"1.1"}`; no
lifecycle, status, or report traffic is accepted before the matching successful
`hello_reply`. Requests and replies use exact IDs and bounded schemas. Raw HID
reports are capped at 4096 bytes and the seize configuration string is bounded
at 4096 bytes before allocation (the daemon checks `xpc_string_get_length`
before copying it). Raw reports include canonical identity
 `0xvvvv:0xpppp:0xwwww:0xuuuu:0xllllllll`, product, and optional serial. The
 unsigned development admission path is disabled by default and
 is enabled only by the explicit daemon flag in a development launch. TrustPin
 and TrustBlock require a current-generation observation and use a
 clone/validate/save/swap transaction followed by exactly one reseize.

The exact XPC request shapes are:

```json
{"type":"hello","id":1,"proto":"1.1"}
{"type":"status","id":2}
{"type":"seize_set","id":3,"config":"{\"matches\":[]}"}
{"type":"release","id":4}
{"type":"discover","id":5,"selector":{"vid":3190,"pid":5904,"usage_page":12,"usage":1}}
```

Replies use `type`, matching `id`, and integer `ok` (0/1). `hello_reply`
contains `proto`, `version`, `euid`, `console_uid`, and `seize_active` on
success. `seize_set_reply` contains `matches` on success; `status_reply`
contains `console_uid`, `agent_connected`, `seize_state`, counters, and the
deprecated `grace_left_s: 0`. `release_reply` has no additional fields.

`raw_report` contains `device_id`, `vid`, `pid`, `usage_page`, `usage`,
`location`, `product`, optional `serial`, `report_id`, `seq`, `ns_ts`, and
`data` (maximum 4096 bytes). The canonical interface key used by NDJSON trust
commands is exactly
`0xvvvv:0xpppp:0xwwww:0xuuuu:0xllllllll` (lowercase, fixed widths).

The XPC `discover_reply` shape is `{type,id,ok,discovery_id,lease_id,
lease_ttl_ns,status,error?,results?}`. Each `results` item contains
`device_id`, `vid`, `pid`, `usage_page`, `usage`, `location`, `product`, and
optional `serial`. Discovery replies use relative `lease_ttl_ns`
(1..=30,000,000,000) on XPC;
the agent derives a local monotonic deadline. NDJSON 1.0 exposes locally
computed `expires_in_ms`. A complete result has `status: "complete"`,
`discovery_id`, `lease_token`, `expires_in_ms`, and nonempty bounded
`identities`; error/timeout results have `status`, `error`, and no identities.
The token is session-, daemon-generation-, TTL-, and single-use-bound.
