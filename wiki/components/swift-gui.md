---
title: "Swift GUI"
description: "macOS menu-bar client for agent status, configuration, logs, and onboarding over the NDJSON Unix-socket protocol"
category: "components"
source_files:
  - "gui/main.swift"
  - "gui/AgentClient.swift"
  - "gui/Onboarding.swift"
  - "gui/Info.plist.in"
  - "Makefile.in"
created: "2026-06-25"
last_updated: "2026-09-02"
---

# Swift GUI

## Purpose

The Swift GUI is a native macOS menu-bar application and a pure client of the
per-user agent. It connects to `~/Library/Application Support/override-hub/agent.sock`
and exchanges JSON-RPC messages using the [NDJSON IPC protocol](../api/ipc-protocol.md).
Engine state and configuration ownership remain in the
[daemon and agent](./daemon-agent.md); the GUI provides controls, rendering,
and setup guidance.

## Key Files

| File | Role |
|------|------|
| `gui/main.swift` | AppKit menu, status and monitor rendering, binding editor, event handling, and application lifecycle |
| `gui/AgentClient.swift` | Lossless JSON model, protocol types, bounded NDJSON framing, RPC completion management, and reconnect logic |
| `gui/Onboarding.swift` | `SMAppService` registration status, TCC controls, and development setup guidance |
| `gui/Info.plist.in` | Generated bundle metadata template, including `LSUIElement` and the macOS 13 minimum |
| `Makefile.in` | Swift build, development bundle assembly, installation, and development daemon targets |

## Architecture

```mermaid
graph LR
    GUI["HagibisMapping.app"] --> Client["AgentClient"]
    Client -- "NDJSON over Unix socket" --> Agent["hagibis-agent"]
    GUI --> Setup["OnboardingController"]
    Setup --> Services["SMAppService and TCC"]
```

`AgentClient` confines connection state, receive buffering, pending calls, and
timeouts to the serial `hub.agent-client` queue. It dispatches connection,
ready, event, and RPC completion callbacks to the main queue before AppKit code
handles them.

## Socket and JSON Handling

### Lossless values and checked numerics

`JSONValue` preserves JSON numbers as signed `Int64`, unsigned `UInt64`, or
`Double` rather than converting every number through a floating-point type.
Its `Any` bridge also distinguishes `NSNumber` booleans from numeric values.

Configuration rendering uses `exactIntValue`, `exactUInt8Value`, and
`exactDoubleValue`. These helpers reject booleans, overflow, fractional values
where integers are required, and non-finite `Double`/`NSNumber` inputs. Media-key IDs, mouse
buttons, and scroll values therefore cannot silently wrap or round.

### Bounded NDJSON framing

Each encoded request receives one trailing newline. Incoming data is buffered
across `NWConnection.receive` calls and drained one newline-delimited frame at
a time. Blank lines are ignored. A complete line or an unterminated buffered
line exceeding 64 KiB causes connection failure, teardown, and reconnect;
malformed JSON within a bounded line is logged and ignored.

The client demultiplexes decoded objects in protocol order: agent requests,
events, then response IDs. Agent-initiated requests and unknown events are
ignored. Known events are delivered on the main queue.

### Pending calls and exact-once completion

Normal requests use monotonically increasing `UInt64` IDs; ID `0` is reserved
for `Hello`. Each pending callback has a 15-second timeout token. `finish` first
removes the callback and cancels its timeout, so a response, timeout, or later
send failure can complete that request only once. Teardown removes all pending
callbacks and timeout tokens before failing the captured callbacks with
`dropped`. Offline calls fail immediately on the main queue.

## Connection and Hello Flow

1. `start()` enters the serial queue and checks whether the socket path exists.
2. A missing socket schedules reconnect without attempting a connection.
3. When `NWConnection` becomes ready, the client clears its receive buffer,
   starts receiving, and sends `Hello { version: "1.0" }` as request ID `0`.
4. Only a successful response whose version starts with `1` marks the client
   ready. The main-queue `onReady` callback then requests status, configuration,
   TCC state, and `LogTail { follow: true }`.
5. Failure, EOF, cancellation, an oversized frame, or an incompatible Hello
   tears down the connection. Reconnect delay doubles from one second up to 30
   seconds, with only one reconnect scheduled at a time. Every new connection
   repeats Hello.

On the first successful ready callback, the GUI also sends `EngineStart` once
to retain launch auto-start behavior. Reconnecting does not repeat that start.

## Status, Configuration, and Log Rendering

### Status

The status item renders `?HM` while disconnected, `●HM` while running, `!HM`
for an engine error, and `○HM` otherwise. Its menu shows agent connectivity,
Accessibility and Input Monitoring indicators, and a Start/Stop command backed
by `EngineStart` and `EngineStop`.

`EngineStateChanged` drives normal updates. A five-second fallback timer polls
`EngineStatus` when connected and refreshes the frontmost application through
`NSWorkspace`. When one of the GUI's own windows is frontmost, the previous app
identifier is retained to avoid profile-label flicker. Quitting the GUI stops
the socket client but intentionally leaves the agent engine running.

### Configuration

The monitor displays eight effective binding labels over `hub.png`. Labels are
resolved as frontmost-application profile, then `default`, then the shipped GUI
fallback. They describe mappings rather than live key activity because the
current protocol exposes engine and device state, not per-control events.

`ConfigGet` refreshes the cache after Hello, before opening the editor, and on
`ConfigReloaded`. The editor supports keyboard shortcuts, the cross-platform
media keys Volume Up, Volume Down, Mute, and Play/Pause, and fixed click or
scroll gestures. Saving sends the modified object through `ConfigSave`, updates
the local cache after success, and requests `ConfigReload`; the GUI does not
write the configuration file directly. The broader configuration workflow is
covered in [Getting Started](../getting-started.md).

### Logs and events

After Hello, `LogTail { follow: true }` subscribes to `LogLine` events. The GUI
renders each line to the system log with its agent-provided level; it does not
provide a separate log window. Device attach, seize, rejection, and TCC denial
events are also logged. TCC denial additionally refreshes permission status.

## Trust UX

`TrustPinRequest` opens an informational **Device pending trust** alert. The GUI
never sends `TrustPin` or `TrustBlock`, and dismissing the alert performs no
trust action. The device remains Pending.

The alert directs the user to the [CLI](../modules/cli.md) discovery workflow.
Discovery and the `--pin` or `--block` decision must be part of the same
combined invocation/session, for example:

```text
./target/debug/hagibis_hub_mapper discover --config-index N --pin --identity-index M
./target/debug/hagibis_hub_mapper discover --config-index N --block --identity-index M
```

Running discovery first and making the decision in a separate session is not
the supported workflow.

## Onboarding and TCC

At launch, the GUI checks the bundled LaunchAgent and LaunchDaemon with
`SMAppService`. If either is not enabled, it opens **Setup & Permissions…**.
Registration is disabled unless the running bundle path is exactly
`/Applications/HagibisMapping.app`; users are instructed to run `make install`
and reopen that installed bundle.

The setup window reports `notRegistered`, `enabled`, `requiresApproval`, and
`notFound` states. Register buttons use the full bundled plist filenames. When
approval is required, the window opens Login Items settings. TCC controls send
`TccTriggerPrompt` to the agent for `accessibility` or `input_monitoring`, while
Settings buttons open the corresponding Privacy panes. `TccStatus` supplies
the granted/not-granted indicators, ensuring permission prompts apply to the
agent process that performs input work.

For unsigned development, the displayed guidance separates the services:

- Bootstrap the bundled per-user agent plist from
  `/Applications/HagibisMapping.app/Contents/Library/LaunchAgents/`.
- Use `make daemon-bootstrap-dev` for the root development daemon, whose label
  is `com.gabrielebaldassarre.override-hub.daemon.dev` and whose plist is the
  separate `com.gabrielebaldassarre.override-hub.daemon.dev.plist`.
- Use `make daemon-status-dev` to inspect that exact development service.

The normal and development daemon targets boot out the opposite label and
verify that both variants are not loaded together.

## Build and Development Packaging

`make gui` compiles `main.swift`, `AgentClient.swift`, and `Onboarding.swift`
with Foundation, AppKit, and ServiceManagement. `Info.plist.in` supplies the
bundle identifier `com.gabrielebaldassarre.override-hub`, menu-bar-only
`LSUIElement`, generated version fields, icon name, and macOS 13 minimum.

Release packaging is intentionally unavailable: `make dist` fails with a
message directing developers to `make dist-dev`. That development-only target
builds the agent and daemon, assembles the application and DMG, includes the
normal and development launchd plists, and applies ad-hoc hardened-runtime
signatures. These artifacts are local development packages, not distributable
release artifacts. `make install` copies the resulting bundle to the required
path `/Applications/HagibisMapping.app`.

## Related

- [IPC Protocol](../api/ipc-protocol.md)
- [Daemon and Agent](./daemon-agent.md)
- [CLI](../modules/cli.md)
- [Getting Started](../getting-started.md)
