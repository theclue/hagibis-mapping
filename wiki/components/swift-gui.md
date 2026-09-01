---
title: "Swift GUI"
description: "macOS menu-bar application for Hagibis hub binding configuration and live monitoring — a pure Unix-socket client of the per-user agent with SMAppService/TCC onboarding"
category: "components"
source_files:
  - "gui/main.swift"
  - "gui/AgentClient.swift"
  - "gui/Onboarding.swift"
  - "gui/entitlements.plist"
  - "gui/Info.plist.in"
  - "gui/hub.png"
  - "gui/icon.png"
created: "2026-06-25"
last_updated: "2026-09-01"
---

# Swift GUI

## Purpose

A native macOS menu-bar app for configuring hub bindings and watching the
mapping engine. Since the [daemon + agent split](./daemon-agent.md) it is a
**pure client**: all engine state lives in `hagibis-agent`, reached over a
JSON-RPC NDJSON Unix socket (`~/Library/Application Support/override-hub/agent.sock`, [wire protocol](../../docs/protocol.md)).
The GUI embeds no Rust engine, never elevates, and never touches IOKit — the
(old) root/AEWP design and its C FFI bridge (`bridge.h`, `elevate.c`,
`hagibis_*` symbols) are gone entirely.

## Key Files

| File | Role |
|------|------|
| `gui/main.swift` | AppKit app: menu bar, status visuals, monitor window + pills, binding editor, event/decision wiring (~840 lines) |
| `gui/AgentClient.swift` | Socket client: `JSONValue` (lossless Codable), `Method`/`AgentEvent` enums mirroring `src/protocol.rs`, reconnect + re-handshake |
| `gui/Onboarding.swift` | First-run Setup window: `SMAppService` agent/daemon registration + TCC prompts/settings deep-links + dev-fallback hints |
| `gui/entitlements.plist` | Ad-hoc bundle entitlement (`com.apple.security.device.usb`); kept for the signed-helper carve-out |
| `gui/Info.plist.in` | Bundle template (`LSUIElement`, identifier, `@APP_VERSION@`); the generated `Info.plist` is build output, not source |
| `gui/hub.png`, `gui/icon.png` | Device photo overlay for the monitor window; 512×512 icon source for `AppIcon.icns` |

## Architecture

```mermaid
graph LR
    GUI["HagibisMapping.app<br/>(menu bar, LSUIElement)"] --> AC["AgentClient<br/>NWConnection unix socket"]
    AC --> AG["hagibis-agent<br/>engine + config owner"]
    AG -- "push events" --> AC
    GUI --> OB["Onboarding window<br/>SMAppService register + TCC"]
    OB -- "register/verify" --> SM["launchd<br/>(Aqua + system domains)"]
```

Threading: every socket call in `AgentClient` runs on one dedicated serial
queue; all handlers (`onStateChange`, `onReady`, `onEvent`) hop back to the
main queue, so AppKit code never leaves the main thread.

## AgentClient — socket layer

- **Transport**: `NWConnection(to: .unix(path:))` with NDJSON framing (one
  frame per line, partial lines buffered). If the socket file does not exist
  yet (agent not launched) it backs off without a doomed syscall.
- **Handshake**: `Hello{version:"1.0"}` must be the first frame on every
  connection; the advertised agent major version gates compatibility, and
  mid-run tears reconnect with exponential backoff then re-handshake.
- **Codable mapping**: a JSON `Method` enum encodes PascalCase names exactly
  as in the protocol doc (e.g. `.engineStart` ↔ `"EngineStart"`); responses
  are decoded per call with `JSONValue.decode(v, as: EngineStatusResult.self)`
  style. Unknown fields and unknown events are ignored, so a newer agent never
  breaks the client.
- `LogTail{follow:true}` is armed at `[ready]`; `LogLine` pushes are mirrored
  to `NSLog` — there is no log window in this iteration.

## Onboarding — first-run flow

`applicationDidFinishLaunching` checks `SMAppService.agent(plistName:)` /
`.daemon(plistName:)` statuses; if either is not `.enabled` it opens the
**Setup & Permissions…** window unprompted. The window offers four rows, plus
a status line and a red error block:

| Section | Control | Behavior |
|---|---|---|
| Agent (per-user session) | **Register** | `SMAppService.agent(plistName: "com.gabrielebaldassarre.override-hub.agent.plist").register()` — registers the LaunchAgent shipped in `Contents/Library/LaunchAgents/` (`plistName` is the file name *with* its `.plist` extension) |
| Daemon (root) | **Register** | `SMAppService.daemon(plistName: "com.gabrielebaldassarre.override-hub.daemon.plist")` — the system-domain plist from `Contents/Library/LaunchDaemons/` |
| (when `.requiresApproval`) | Open Login Items… | `SMAppService.openSystemSettingsLoginItems()` |
| TCC: Accessibility / Input Monitoring | **Prompt…** | `TccTriggerPrompt` RPC (which:"accessibility" / "input_monitoring") → macOS consent dialog fires *for the agent binary* |
| TCC rows | **Settings…** | deep-link `x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility` / `Privacy_ListenEvent` |

Registration of a root daemon via `SMAppService` requires a **Developer ID**
signature — on ad-hoc/dev builds `register()` throws; the window catches it
and falls back to a printed dev recipe (copy binaries under
`/usr/local/libexec`, `launchctl bootstrap gui/$UID <agent.plist>`, `sudo launchctl bootstrap system <daemon.plist>`), the same flow the README documents. TCC green/red dots come from `TccStatus` refreshes (`refreshTcc()`, also on every `TccDenied` event).

## App lifecycle & live status

- LSUIElement (`.accessory`) menu-bar only; the `?HM`/`○HM`/`●HM`/`!HM` glyph
  maps agent connection + engine state (`stopped` / `starting` / `running` /
  `error`), and "Start/Stop" toggles via `EngineStart`/`EngineStop` RPCs.
- **Push-driven** state: `EngineStateChanged`, `ConfigReloaded`, `TrustPinRequest`, device attach/seize/reject events arrive through the ready stream; a 5 s `fallbackTimer` re-polls `EngineStatus` and the *locally observed* frontmost app (`NSWorkspace` — the protocol has no focus field; the GUI's own windows keep the previous value to avoid pill flicker).
- A one-shot auto-start (`didAutoStart`) reproduces the legacy "engine starts
  when the app launches": the first `onReady` fires `EngineStart`.
- The pill monitor (below) shows *effective mapping labels*, not live-key LEDs:
  the v1 agent protocol exposes engine/devices state only, so per-key flashes
  and a live HID monitor need a protocol extension (deferred, see *Residual*).

## Monitor window (hub.png + pills)

`hub.png` at ~300 pt with eight pills (`btn_tl(_hold)`, `btn_br(_hold)`,
`knob_cw/ccw`, `knob_click`, `play_pause`). Each pill label is resolved
client-side as focused-app profile > `default` section > shipped defaults
(`Cmd+R`, `Vol+`, …), via `effectiveLabel` on the `ConfigGet` cache refreshed
at `[ready]`, after saves, and on `ConfigReloaded` pushes. Clicking a pill
(located by `toolTip` over the image subviews) opens the editor for that
control.

## Binding editor

Modal-like window editing one control at a time:

- **App dropdown**: "Default" plus running `.regular`-policy apps, merged with
  apps that already own profiles in the config. Pre-selects the focused app
  when it has a profile.
- **Type radios**: Keyboard (a `KeyCaptureField` capturing Cmd/Shift/Opt/
  Ctrl+key into a "Cmd+…"-style string), MediaKey (`Vol+`, `Vol−`, `Mute`,
  `Play/Pause` — **only the four key types both platforms inject**, so a
  binding saved here never silently fails on Windows; brightness/eject stay
  macOS-only system events), Mouse (click/scroll gestures with fixed dx/dy).
- **Save**: mutates the in-memory config dict (`default` section or a
  profile's `mappings`) and sends `ConfigSave{json}`; the agent validates
  and persists (it is the *only* config writer — the GUI never touches
  `config.toml` directly), then the client sends a `ConfigReload` for
  symmetry and lets the `ConfigReloaded` push refresh its cache.

## Trust prompts

A `TrustPinRequest` push (TOFU saw an unpinned device identity — see [TOFU](./daemon-agent.md#tofu-device-trust)) pops a three-button `NSAlert`: *Allow permanently* → `TrustPin`, *Block permanently* → `TrustBlock`, *Ask later* → no-op. Results feed the agent's decision engine; the GUI itself enforces nothing.

## Build & packaging

`make gui` compiles the three Swift files in one module (`swiftc -o gui/HagibisMapping … -framework Foundation -framework AppKit -framework ServiceManagement`) — no clang shim, no Rust `.a` link in-process anymore. `make dist` assembles:

```
HagibisMapping.app/Contents/
├── Info.plist                       # LSUIElement=true, id com.gabrielebaldassarre.override-hub
├── MacOS/HagibisMapping             # GUI executable
├── Helpers/hagibis-agent            # cargo --release --bins (nested-signed)
├── Helpers/hagibis-daemon
├── Library/LaunchAgents/com.gabrielebaldassarre.override-hub.agent.plist
├── Library/LaunchDaemons/com.gabrielebaldassarre.override-hub.daemon.plist
└── Resources/{AppIcon.icns,hub.png}
```

All Mach-Os sign ad-hoc with hardened runtime + `entitlements.plist` (nested
first, bundle `--deep` after, with a codesign self-check); quarantine is
cleared and TCC reset for the bundle id on each `dist`. **For distribution,
the entire chain — GUI + both helpers — must re-sign with Developer ID and
the DMG be notarized; SMAppService daemon registration fails on ad-hoc
signatures.**

## Residual / known gaps

- **Per-control LEDs & live device monitor**: engine-scoped v1 protocol has no
  per-key live stream; UI shows static effective labels only.
- **Onboarding deep-links**: the registration buttons only surface
  `SMAppService` status; no per-service diagnostics beyond "needs approval".
- **Trust list UI**: no dedicated window listing pinned/blocked devices —
  pin/block happens reactively via the alert; CLI exposes the full list.
- **Windows**: GUI is macOS-only (named-pipe transport is next); no parity
  constraint on the Swift side.
