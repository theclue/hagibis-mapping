---
title: "Core Event Engine"
description: "Per-user agent pipeline for trusted HID report dispatch, focused-app mapping, and macOS event injection"
category: "modules"
source_files:
  - "src/engine/mod.rs"
  - "src/engine/dispatcher.rs"
  - "src/engine/injector_util.rs"
  - "src/engine/key_mapper.rs"
  - "src/engine/keyboard.rs"
  - "src/engine/consumer.rs"
  - "src/agent/engine.rs"
created: "2026-06-25"
last_updated: "2026-09-02"
---

# Core Event Engine

## Purpose

The production engine is owned by the per-user [daemon-agent](../components/daemon-agent.md). Its `agent-engine` thread owns the XPC client, `Dispatcher`, `CGEventInjector`, and `NSWorkspaceFocus`; these handles do not cross threads. The privileged daemon supplies raw reports over [IPC](../api/ipc-protocol.md), while the agent performs replay checks, device trust validation, [HID](./hid.md) conversion, focused-application mapping, and injection through the [backend](./backend.md).

The lower-level `src/engine` module is the report-to-event layer. It resolves mappings from [configuration](./config.md), tracks input edges, and invokes the `Injector` trait.

## Key Files

| File | Role |
|------|------|
| `src/agent/engine.rs` | Owns the agent engine thread, XPC lifecycle, Ready handshake, seize reconciliation, replay protection, TOFU gate, focus query, and injection objects. |
| `src/engine/dispatcher.rs` | Resolves the active mapping and routes keyboard, consumer, and MediaKeys reports. |
| `src/engine/key_mapper.rs` | Merges the first matching application profile over default mappings and maps hub keycodes. |
| `src/engine/keyboard.rs` | Tracks pressed keycodes and dispatches newly pressed mapped buttons. |
| `src/engine/consumer.rs` | Tracks consumer bits and dispatches mapped rising edges. |
| `src/engine/injector_util.rs` | Executes every `TargetEvent` variant through `Injector`. |
| `src/engine/mod.rs` | Declares engine submodules, re-exports `Dispatcher`, and provides the test injector. |

## Agent Ownership and XPC Lifecycle

`agent::engine::start()` creates one named `agent-engine` thread. The thread constructs its injector, focus query, and dispatcher before entering the reconnecting pipeline.

Each XPC connection must complete a strict handshake:

1. Connect to the daemon Mach service and assign the client's connection generation.
2. Clear generation-scoped TOFU and replay state, then send `hello` with the configured protocol.
3. Enter `AwaitingHello`; any non-terminal event other than the exact, live `hello_reply` for that request ID and generation is a protocol error.
4. Validate a successful reply with the same protocol, enter `Ready`, then send the desired seize or release request and an initial status request.

Commands requiring the daemon are rejected until Ready. A second hello after Ready is invalid. Terminal events clear connection-scoped state and pending requests, then the agent reconnects with exponential backoff from two to thirty seconds.

## Seize Configuration and Reconciliation

`build_seize_json()` forwards only explicit `[[device.seize]]` entries whose identity trust is `Pinned`. A match must have valid vendor ID, product ID, usage page, usage, and a nonzero pinned location. The `0x0c76:0x1710` device additionally requires a nonempty product pin. Partial, blocked, unconfigured, or otherwise unusable entries are skipped; if no usable match remains, the desired operation is `release` rather than an empty `seize_set`.

The daemon still enforces its compiled allowlist. Accepted and refused seize replies update `DaemonMirror.last_seize_error` and emit policy diagnostics. After every handshake the agent re-sends desired state from `engine_on` and current configuration, then polls daemon status every five seconds. Status replies are accepted only for an unexpired pending request with the exact ID, kind, and connection generation. A failed status reply never replaces the last complete snapshot.

The mirror records connectivity, negotiation details, daemon status, policy rejection counts, and the latest seize error. A transition to active seize emits `DeviceSeized`; increased policy rejects are logged. The externally reported engine state follows the reconciled flags: `stopped` when disabled, `error` after repeated link failure, `starting` while enabled but not actively seized, and `running` when daemon status reports an active seize.

## Trusted Report Pipeline

```mermaid
graph LR
    Daemon["Privileged daemon"] -->|"XPC raw_report"| Agent["Per-user agent engine"]
    Agent --> Replay["Generation and sequence gate"]
    Replay --> TOFU["TOFU identity gate"]
    TOFU --> HID["HID Report conversion"]
    HID --> Dispatcher["Dispatcher and edge handlers"]
    Config["Config and app profiles"] --> Dispatcher
    Focus["NSWorkspace focus"] --> Dispatcher
    Dispatcher --> Backend["CGEvent injector"]
```

### Replay Protection

Before identity evaluation or parsing, `RawReportSequences` validates each frame against the active XPC generation. Sequence numbers must be nonzero and advance independently for each `(vid, pid, usage_page, usage, location)` interface. Duplicate and stale values are rejected; wrapping progression is accepted when the wrapping delta is in the forward half of the `u64` range. Reconnects reset sequence history, and frames from an old generation are rejected.

### TOFU Before Parse and Dispatch

After replay acceptance, `handle_frame()` records the observed interface identity. A first sighting emits `DeviceAttached` and `TrustPinRequest`. If the engine is stopped, this observation still occurs for accounting, but the frame is dropped without injection.

While running, `tofu::evaluate_observed()` compares the frame identity with configuration. Rejected or mismatched identities are counted, logged, and announced once through `DeviceRejected`. Only `Decision::Accept` reaches `AgentFrame::to_report()`, the focus query, and `Dispatcher::dispatch()`. Thus an untrusted frame is never parsed into an actionable report or injected.

## Dispatch and Input State

`Dispatcher::dispatch()` calls `ConfigKeyMapper::resolve()` for every accepted report. The first profile whose `app_id` equals the focused application's ID is merged over `config.default`; otherwise the default mapping is cloned. `map_keycode()` recognizes the top-left, top-left-hold, bottom-right, and bottom-right-hold hub keycodes.

Report behavior is edge-based:

| Report | Behavior |
|--------|----------|
| `Keyboard` | `KeyboardHandler` diffs the current key set against its previous set and fires only newly pressed mapped keys. Releases and held keys do not fire. |
| `Consumer` | `ConsumerHandler` fires rising edges for `0x01` knob clockwise, `0x02` knob counterclockwise, `0x04` knob click, and `0x40` play/pause. |
| `MediaKeys` | The Interface 2 `play` flag dispatches the `play_pause` mapping on its rising edge. Held and release reports do not fire; the other MediaKeys flags are currently logged but not mapped. |
| `Vendor` or `Unknown` | No dispatch action. |

When paused by `EngineStop` (`engine_on == false`), the pipeline reports `stopped`, remains connected, and continues status polling and observation accounting. Its desired state is release, and frames cannot reach TOFU evaluation, dispatch, or injection. Discovery is allowed only after the handshake when both desired and reconciled seize state are stopped.

## Focus and Injection

For every trusted frame, `NSWorkspaceFocus::focused_app()` supplies the application ID used for profile selection. `injector_util::fire()` then translates the selected `TargetEvent` through the agent-owned `CGEventInjector`:

| Target event | Injection |
|--------------|-----------|
| `Keyboard` with modifiers | Parse the binding and call `inject_key_combo`. |
| Plain `Keyboard` | Parse the binding, then inject key down followed by key up. |
| `MediaKey` | `inject_media_key`. |
| `SystemEvent` | `inject_system_event`. |
| `MouseMove` | `inject_mouse_move`. |
| `MouseClick` | `inject_mouse_click`. |
| `MouseScroll` | `inject_mouse_scroll`. |

Invalid keyboard bindings return a configuration error. Accessibility permission is checked during status cycles; denial emits `TccDenied`, and individual dispatch failures are logged without terminating the engine loop.

## Public API

The module root re-exports `Dispatcher`. The agent-facing helpers expose the engine thread and status data:

```rust
pub use dispatcher::Dispatcher;

pub fn start(shared: Arc<Shared>, cmd_rx: Receiver<OutCmd>) -> JoinHandle<()>;
pub fn build_seize_json(config: &Config) -> Option<String>;
pub fn device_entries(shared: &Shared) -> Vec<Value>;
```

`device_entries()` combines complete persisted identities with currently observed, unconfigured identities for trust-list and engine-status RPC responses.

## Dependencies

- [Daemon-agent](../components/daemon-agent.md) — owns the per-user runtime and communicates with the privileged report source.
- [HID](./hid.md) — defines typed reports and hub keycodes.
- [Backends](./backend.md) — provides `FocusQuery` and `Injector`; the agent uses the [macOS backend](./backend-macos.md).
- [Configuration](./config.md) — supplies device trust entries, default mappings, and application profiles; see the [TOML reference](../config/config-toml.md).
- [IPC protocol](../api/ipc-protocol.md) — carries hello, seize, release, status, discovery, and raw-report messages.
