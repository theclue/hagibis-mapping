---
title: "Backend Abstraction"
description: "Platform traits, implementations, and their runtime ownership boundaries"
category: "modules"
source_files:
  - "src/backend/mod.rs"
  - "src/backend/traits/mod.rs"
  - "src/backend/traits/seize.rs"
  - "src/backend/traits/inject.rs"
  - "src/backend/traits/focus.rs"
  - "src/backend/macos/mod.rs"
  - "src/backend/macos/seize.rs"
  - "src/backend/macos/inject.rs"
  - "src/backend/macos/focus.rs"
  - "src/backend/windows/mod.rs"
  - "src/backend/windows/seize.rs"
  - "src/backend/windows/inject.rs"
  - "src/backend/windows/focus.rs"
  - "src/agent/engine.rs"
  - "src/daemon/mod.rs"
created: "2026-06-25"
last_updated: "2026-09-02"
---

# Backend Abstraction

## Purpose

The backend module defines operating-system boundaries for HID seizure, synthetic input, and foreground-application lookup. The active runtime is macOS-specific and splits those responsibilities across two processes: the privileged daemon owns IOKit seizure and discovery, while the per-user agent owns focus queries and event injection. The CLI and FFI layers do not construct platform backends.

Windows source remains behind target conditional compilation, but it has no shipped runtime owner or configuration path. Its internals are future implementation work rather than a supported execution path.

## Key Files

| File | Role |
|---|---|
| `src/backend/mod.rs` | Re-exports the traits and conditionally exposes the target platform module |
| `src/backend/traits/seize.rs` | Defines `HIDBackend`, including device-presence reporting |
| `src/backend/traits/inject.rs` | Defines keyboard, media, system, and pointer injection operations |
| `src/backend/traits/focus.rs` | Defines `FocusedApp` and `FocusQuery` |
| `src/backend/macos/mod.rs` | Re-exports `IOKitManager`, `CGEventInjector`, and `NSWorkspaceFocus` |
| `src/backend/windows/mod.rs` | Collects disabled Windows future internals and re-exports their backend types |
| `src/daemon/mod.rs` | Owns active macOS seizure, discovery, raw collection, and report forwarding |
| `src/agent/engine.rs` | Owns active macOS focus/injection and dispatches daemon-provided reports |

## Public API

### `HIDBackend`

`HIDBackend` abstracts seizure lifecycle and parsed report polling:

```rust
pub trait HIDBackend {
    fn seize(&mut self) -> Result<(), Error>;
    fn run_once(&mut self, timeout_ms: u32) -> Result<Option<Report>, Error>;
    fn release(&mut self);

    fn is_device_present(&self) -> bool {
        true
    }
}
```

`is_device_present` defaults to `true`, so a backend without notification support does not report a false removal. `IOKitManager` exposes an inherent method backed by its device-removal callback. `WinHIDManager` overrides the trait method using a flag updated by Windows device-change notifications.

The active daemon uses `IOKitManager::seize_pinned_with_raw` instead of generic `HIDBackend::seize`: it captures verbatim reports for XPC forwarding, pumps the manager on its owning run-loop thread with `run_once`, and releases it on that same thread.

### `Injector`

`Injector` defines:

- `inject_key` and `inject_key_combo` for keyboard input;
- `inject_media_key` and `inject_system_event` for OS-level actions;
- `inject_mouse_move`, `inject_mouse_click`, and `inject_mouse_scroll` for pointer input.

Modifier bits are USB HID-style values: `1` Ctrl, `2` Shift, `4` Alt/Option, and `8` GUI. The active implementation is macOS `CGEventInjector`.

### `FocusQuery` and `FocusedApp`

`FocusQuery::focused_app` returns `Option<FocusedApp>`. `FocusedApp.id` is a macOS bundle identifier or a Windows executable basename without its extension; `name` is the display name. The active implementation is macOS `NSWorkspaceFocus`.

## Runtime Ownership

```mermaid
graph LR
    Config["Pinned device config"] --> Agent["Per-user agent"]
    Agent -->|"seize_set / discover"| Daemon["Privileged macOS daemon"]
    Daemon --> IOKit["IOKitManager"]
    IOKit -->|"raw reports over XPC"| Agent
    Agent --> Focus["NSWorkspaceFocus"]
    Agent --> Inject["CGEventInjector"]
    Agent --> Engine["Dispatcher"]
    Windows["Windows internals (disabled)"] -.-> Traits["Backend traits"]
```

The [daemon-agent architecture](../components/daemon-agent.md) enforces the privilege boundary:

- The daemon creates and thread-confines `IOKitManager`, validates seizure sets, performs IOKit discovery, and forwards raw reports only to the current console user's agent.
- The agent creates `CGEventInjector`, `NSWorkspaceFocus`, and `Dispatcher`. For each accepted frame, it queries focus and passes the report, configuration, focused app ID, and injector to the [engine](./engine.md).
- CLI and FFI entry points communicate with the running system; neither is a backend construction site.

See [macOS Backend](./backend-macos.md) for implementation details and [Windows Backend](./backend-windows.md) for the isolated future code.

## Runtime Selection and Trust

Platform modules are selected at compile time in `src/backend/mod.rs`, but compilation does not imply runtime support. The active macOS runtime also applies pinned-only selection before it asks the daemon to seize anything.

`build_seize_json` includes an entry only when:

- `identity.trust` is `Pinned`;
- vendor ID, product ID, usage page, and usage are all complete and valid;
- the pinned location is nonzero;
- the UC-1102AG tuple includes a nonempty product identity.

If no usable pinned entry remains, it returns `None`, and the agent sends `release` rather than a seizure request. The daemon independently requires a nonempty allowlisted set from the authenticated console agent. Generic `IOKitManager::seize` exists at the trait layer, but the active runtime does not use it.

Windows is stricter by default because no corresponding runtime owner exists. `WinHIDManager::seize_pinned` contains identity-bound future internals, but generic `HIDBackend::seize` first releases suppression state and then returns an error:

```rust
fn seize(&mut self) -> Result<(), Error> {
    self.release();
    Err(Error::Seize(
        "Windows runtime is disabled: suppression requires an internal, explicitly validated pinned identity".into(),
    ))
}
```

This fail-closed behavior prevents a generic HID request from enabling untrusted system-wide suppression. Consequently, Windows backend types being present in source and target-gated exports must not be interpreted as supported Windows runtime behavior.

## Dependencies

- Internal: [macOS Backend](./backend-macos.md), [Windows Backend](./backend-windows.md), [Daemon-Agent Architecture](../components/daemon-agent.md), and [Engine](./engine.md).
- Platform APIs: IOKit, Core Foundation run loops, Core Graphics, AppKit/NSWorkspace, Mach XPC, and dormant Win32 Raw Input/SendInput internals.
