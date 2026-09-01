---
title: "macOS Backend"
description: "HID seizure and raw-report capture, input injection, and focus query for macOS via IOKit, CoreGraphics, and AppKit — consumed by the privileged daemon (seize) and the per-user agent (inject/focus)"
category: "modules"
source_files:
  - "src/backend/macos/mod.rs"
  - "src/backend/macos/seize.rs"
  - "src/backend/macos/inject.rs"
  - "src/backend/macos/focus.rs"
  - "src/backend/macos/ffi.rs"
  - "src/backend/macos/nsevent_helper.m"
created: "2026-06-25"
last_updated: "2026-09-02"
---

# macOS Backend

## Purpose

The macOS backend provides platform-specific implementations for the three core
[backend](../modules/backend.md) traits (HIDBackend, Injector, FocusQuery) on macOS. It owns the device
seizure via IOKit with exclusive-access flags, injects keyboard and mouse input
via CoreGraphics Quartz Event Services, and queries the frontmost application
via AppKit's NSWorkspace. Since the [daemon + agent split](../components/daemon-agent.md) the
three traits serve **two different processes**: the daemon runs
`IOKitManager::seize_with_raw` as root and forwards raw report bytes, while
the per-user agent uses `CGEventInjector` and `NSWorkspaceFocus` (plus the
ObjC `nsevent_helper.m` media/system-event pathway) to inject and query focus.
The old global C FFI bridge for in-process GUI embedding (`src/ffi.rs` engine
lifecycle, `gui/bridge.h`) and the root elevation shim (`gui/elevate.c`,
`AuthorizationExecuteWithPrivileges`) are **gone** — GUI and CLI are socket
clients of the agent.

## Key Files

| File | Role |
|------|------|
| `src/backend/macos/mod.rs` | Module root — re-exports `IOKitManager`, `CGEventInjector`, `NSWorkspaceFocus` |
| `src/backend/macos/seize.rs` | `IOKitManager` — IOHIDManager-based exclusive device seizure (parsed-report and raw-capture paths), `SeizeMatch` / `build_match_array` |
| `src/backend/macos/inject.rs` | `CGEventInjector` — CGEvent-based keyboard, mouse, media-key injection |
| `src/backend/macos/focus.rs` | `NSWorkspaceFocus` — frontmost application query via ObjC bridge |
| `src/backend/macos/ffi.rs` | Raw FFI declarations for IOKit, CoreFoundation, CoreGraphics, and NSEvent helpers |
| `src/backend/macos/nsevent_helper.m` | ObjC helpers for media-key/system-event injection and workspace focus |

## Architecture

```mermaid
graph LR
    subgraph "macOS Backend"
        IOKitManager["IOKitManager<br/>(seize.rs)"]
        CGEventInjector["CGEventInjector<br/>(inject.rs)"]
        NSWorkspaceFocus["NSWorkspaceFocus<br/>(focus.rs)"]
        FFI["FFI Bindings<br/>(ffi.rs + nsevent_helper.m)"]
    end
    DM["hagibis-daemon<br/>(root)"] --> IOKitManager
    AG["hagibis-agent<br/>(per-user)"] --> CGEventInjector
    AG --> NSWorkspaceFocus
    IOKitManager --> ffi_rs["src/backend/macos/ffi.rs"]
    CGEventInjector --> nsevent["nsevent_helper.m"]
    NSWorkspaceFocus --> nsevent
```

Three concrete structs each implement one of the platform-abstracted backend
traits. An ObjC helper file provides operations that require the AppKit runtime
(media keys, system events, frontmost application). The consumers are split:
`IOKitManager` is instantiated only by the privileged daemon; the injector and
focus query only by the unprivileged agent (both processes link the same
crate).

## IOKitManager (HIDBackend)

`IOKitManager` implements the `HIDBackend` trait and provides exclusive access
to the physical device(s) using IOKit's `IOHIDManager` with the
`kIOHIDOptionsTypeSeizeDevice` flag.

### Constructor and State

```rust
pub struct IOKitManager {
    manager: ffi::IOHIDManagerRef,
    reports: Arc<Mutex<VecDeque<Report>>>,
    ctx_ptr: *const Mutex<VecDeque<Report>>,
    removal_ctx_ptr: *const AtomicBool,
    device_present: Arc<AtomicBool>,
    running: Arc<Mutex<bool>>,
    raw_ctx_ptr: *const RawCollectorCtx,
}
```

Constructed via `IOKitManager::new()`, which initialises all fields to null or
default values. The manager pointer and context pointers are populated during
`seize()` / `seize_with_raw()`.

### Seize

`seize()` (the classic `HIDBackend` path, retained for tests/dev) is not the
agent runtime admission path; runtime seizure is performed by the daemon only
after a fresh `seize_set` of complete Pinned entries. Its direct test/dev path
performs the following sequence:

1. Calls `IOHIDManagerCreate` to create the manager.
2. Schedules the manager on the current thread's CFRunLoop via `IOHIDManagerScheduleWithRunLoop`.
3. Builds a matching array via `build_seize_array()`/`build_match_array(&hub_seize_matches())` targeting three device profiles:
   - `{ VendorID: 0x05AC, ProductID: 0x029C, UsagePage: 1, Usage: 6 }` (hub HID controller — keyboard)
   - `{ VendorID: 0x05AC, ProductID: 0x029C, UsagePage: 12, Usage: 1 }` (hub HID controller — consumer)
   - `{ VendorID: 0x0C76, ProductID: 0x1710, UsagePage: 12, Usage: 1, Product: "UC-1102AG" }` (audio chip — consumer; the *external* hub pair additionally carries a Product-string key as a defense-in-depth match)
4. Passes the matching array to `IOHIDManagerSetDeviceMatchingMultiple`.
5. Opens the manager with `kIOHIDOptionsTypeSeizeDevice` (value `1`) — this grants
   exclusive access and prevents other processes from receiving events from the device.
6. Registers the HID input report callback (`hid_report_collector`) with
   `IOHIDManagerRegisterInputReportCallback`.
7. Registers the device removal callback (`device_removal_callback`) with
   `IOHIDManagerRegisterDeviceRemovalCallback`.

### Raw capture path (`seize_with_raw` — production)

The privileged daemon uses `seize_with_raw(&mut self, matches: &[SeizeMatch], collector: Arc<RawCollectorCtx>)`:
the same open-with-seize machinery, but the input-report callback pushes
**verbatim** byte reports (into a bounded sink) instead of parsing them:

- `SeizeMatch { vid, pid, usage_page, usage, product: Option<String> }` — plain
  ints + optional product string so the daemon's policy layer can validate
  tuples without touching CoreFoundation; `build_match_array` turns them into
  4-key or 5-key CF dictionaries (empty set → `Error::Seize`).
- `RawHidReport { location_id, vid, pid, report_id, data, ts_ns }` — one
  forwarded report; `kIOHIDLocationIDKey` of the origin device is captured
  (0 = unresolved), plus a unix-nanosecond capture timestamp. Device identity
  is snapshotted at *attach* time (`DeviceIdentity` map) because the report
  hot path must not call IOKit property APIs.
- `RawCollectorCtx` — `Mutex<VecDeque<RawHidReport>>` queue capped at 4096
  reports (overflow drops the oldest and increments `lost_count`), drained by
  the daemon's worker after each run-loop pump slice (`drain()` FIFO,
  `lost_count()` exposed for counters).

Runtime admission is stricter than raw discovery: only complete `Pinned`
configuration entries are sent by the agent in `seize_set`. Pending and Legacy
entries remain observation-only until the explicit CLI discovery workflow pins
them. Product and optional serial are checked with the authoritative interface
identity; serial-less devices retain residual spoofing risk.

### Run Loop and Polling

`run_once(timeout_ms)` runs the CFRunLoop for a short time slice
(`CFRunLoopRunInMode`) then drains one report from the internal queue. The
engine calls this repeatedly in a poll loop.

### Device Removal Detection

The `device_removal_callback` sets `device_present` to `false` via an
`AtomicBool`. The engine loop checks `is_device_present()` on each iteration and
transitions back to the SEEKING state when the device is unplugged.

### [Anti-Zombie](../concepts/anti-zombie.md) Drop Safety

The `Drop` implementation calls `self.release()`:

```rust
impl Drop for IOKitManager {
    fn drop(&mut self) {
        self.release();
    }
}
```

This guarantees that the device is released even if the engine thread panics
before reaching the explicit `release()` call. Without this guard, a panic
anywhere in the engine loop would leave the hub seized until a physical
unplug — the classic "zombie process" failure mode. `release()` is idempotent,
so a normal stop followed by this drop is a no-op.

### Release

`release()` performs orderly teardown:
1. Sets running to false.
2. Calls `IOHIDManagerUnscheduleFromRunLoop` to detach from the run loop.
3. Calls `IOHIDManagerClose` to close the manager.
4. Calls `CFRelease` on the manager to balance the +1 retain from `IOHIDManagerCreate`.
5. Reclaims the Arc pointers (`Arc::from_raw`) that were handed to the C callbacks,
   ensuring no memory leak across start/stop cycles.

Because `release()` uses `CFRunLoopGetCurrent()`, it must run on the same thread
that called `seize()`.

### [HID Report](../concepts/hid-protocol.md) Callbacks

Two collector shapes share the IOKit input-report callback slot:

- `hid_report_collector` (classic path) — receives raw report bytes from IOKit,
  logs them, parses them via `crate::hid::parser::parse`, and pushes the
  resulting `Report` into the shared `VecDeque<Report>` behind a mutex.
- `hid_raw_report_collector` (+ `device_attached_raw` / `device_detached_raw`
  for the identity map) — raw path used by the daemon: appends a
  `RawHidReport` to the `RawCollectorCtx` sink without parsing.

### Matching Dictionary Builders

Private helper functions construct CF container objects:
- `cf_string(s)` — creates a `CFStringRef` from a Rust string.
- `cf_number(v)` — creates a `CFNumberRef` (SInt32) from an i32.
- `cf_dict_4(vid, pid, up, u)` — creates a `CFDictionaryRef` with keys
  VendorID, ProductID, PrimaryUsagePage, PrimaryUsage.
- `cf_dict_5(... product)` — same plus `kIOHIDProductKey` (external-hub
  defense-in-depth; see the enumeration-order caveat in `hub_seize_matches`).

All helpers release their intermediate CF objects after the parent container
is created, relying on CF's standard `kCFType*CallBacks` to retain the
elements inside the container.

## CGEventInjector (Injector)

`CGEventInjector` implements the `Injector` trait and provides input injection
via CoreGraphics Quartz Event Services (CGEvent).

### Constructor

Creates a `CGEventSource` with `kCGEventSourceStateHIDSystemState` (state ID
`1`). The event source is reused for all injections and released on drop.

### Keyboard Injection

- `inject_key(vk, down)` — Creates a `CGEventCreateKeyboardEvent` and posts it
  to `kCGSessionEventTap` (session tap, value `1`).
- `inject_key_combo(vk, modifiers)` — Creates a key-down event, sets modifier
  flags via `CGEventSetFlags` (using `modifier_mask_to_cgflags` conversion),
  posts to `kCGSessionEventTap`, then posts a key-up event with the same flags.

The modifier conversion maps USB HID modifier bits to CGEventFlags:
- `0x01` (Ctrl) → `kCGEventFlagMaskControl` (0x40000)
- `0x02` (Shift) → `kCGEventFlagMaskShift` (0x20000)
- `0x04` (Alt) → `kCGEventFlagMaskAlternate` (0x80000)
- `0x08` (Cmd/Super) → `kCGEventFlagMaskCommand` (0x100000)

### Media and System Key Injection

- `inject_media_key(key_type)` — Routes to the ObjC helper
  `hagibis_post_media_key` for volume up/down/mute and play.
  Supported types: `0` (NX_KEYTYPE_SOUND_UP), `1` (NX_KEYTYPE_SOUND_DOWN),
  `7` (NX_KEYTYPE_MUTE), `16` (NX_KEYTYPE_PLAY).
- `inject_system_event(subtype, data)` — Routes brightness (subtype `53`) through
  the media-key pathway, and sleep (`10`), restart (`11`), shutdown (`12`),
  eject (`13`) through `hagibis_post_system_event`.

These use the NSEvent pathway because the WindowServer processes volume, media,
and power controls via `NSEventTypeSystemDefined` events, which cannot be
generated with CGEventCreateKeyboardEvent alone.

### Mouse Injection

- `inject_mouse_move(dx, dy)` — Creates a `CGEventCreateMouseEvent` with type
  `kCGEventMouseMoved` (value `5`), posts to `kCGHIDEventTap` (value `0`).
- `inject_mouse_click(btn, x, y)` — Optionally warps the cursor to `(x, y)` via
  `CGWarpMouseCursorPosition`, then posts down/up mouse events for left (type
  `1`/`2`), right (`3`/`4`), or center (`25`/`26`) buttons.
- `inject_mouse_scroll(dx, dy)` — Creates a `CGEventCreateScrollWheelEvent` with
  two wheels (vertical = `dy`, horizontal = `dx`) in line units, posts to
  `kCGHIDEventTap`.

## NSWorkspaceFocus (FocusQuery)

`NSWorkspaceFocus` implements the `FocusQuery` trait and retrieves the currently
focused application.

### focused_app()

Calls the ObjC helper `hagibis_focused_app`, which:
1. Gets `[NSWorkspace sharedWorkspace].frontmostApplication`.
2. Reads the `bundleIdentifier` and `localizedName`.
3. Copies them into provided C char buffers.

Returns `Some(FocusedApp { id, name })` on success, or `None` if no frontmost
application is available.

## ObjC NSEvent Helper (`nsevent_helper.m`)

This file provides three C-callable functions that bridge Rust code to the
AppKit runtime, avoiding direct `objc_msgSend` usage from Rust:

### hagibis_post_media_key

```objectivec
void hagibis_post_media_key(int key_code, int key_down)
```

Creates an `NSEvent` of type `NSEventTypeSystemDefined` (value `14`) with
subtype `NX_SUBTYPE_AUX_CONTROL_BUTTONS` (value `8`). The `data1` field encodes
the key code (shifted left by 16 bits) OR'd with the modifier flags
(`0xA00` for key-down, `0xB00` for key-up). Posts the event's CGEvent
representation to `kCGHIDEventTap` via `CGEventPost`.

Used for volume controls, mute, play, and brightness.

### hagibis_post_system_event

```objectivec
void hagibis_post_system_event(int subtype, int data)
```

For brightness subtypes (`NX_KEYTYPE_BRIGHTNESS_UP`/`DOWN`), delegates to
`hagibis_post_media_key`. For other subtypes — sleep (`11`), restart (`12`),
shutdown (`13`), eject (`10`) — creates an `NSEventTypeSystemDefined` event with
the given subtype and posts it to `kCGHIDEventTap`.

### hagibis_focused_app

```objectivec
int hagibis_focused_app(char *bundle_id_out, int bundle_id_cap,
                         char *name_out, int name_cap)
```

Calls `[NSWorkspace sharedWorkspace].frontmostApplication`, copies the
`bundleIdentifier` and `localizedName` into the output buffers via `snprintf`.
Returns `1` on success, `0` if no app is focused.

## Raw FFI Bindings (`src/backend/macos/ffi.rs`)

This module declares `unsafe extern "C"` function signatures and associated
constants for three frameworks:

### IOKit HID Manager
- `IOHIDManagerCreate`, `IOHIDManagerOpen`, `IOHIDManagerClose`
- `IOHIDManagerScheduleWithRunLoop`, `IOHIDManagerUnscheduleFromRunLoop`
- `IOHIDManagerSetDeviceMatching`, `IOHIDManagerSetDeviceMatchingMultiple`
- `IOHIDManagerRegisterInputReportCallback`, `IOHIDManagerRegisterDeviceRemovalCallback`
- Constants: `IOHID_OPTIONS_TYPE_SEIZE_DEVICE` (1)

### CoreFoundation
- `CFStringCreateWithCString`, `CFNumberCreate`
- `CFDictionaryCreate`, `CFArrayCreate`
- `CFRelease`, `CFRunLoopGetCurrent`, `CFRunLoopRunInMode`, `CFRunLoopStop`
- Callback globals: `kCFTypeDictionaryKeyCallBacks`,
  `kCFTypeDictionaryValueCallBacks`, `kCFTypeArrayCallBacks`
- Constants: `CF_STRING_ENCODING_UTF8` (0x0800_0100), `CF_NUMBER_SINT32_TYPE`
  (3)

### CoreGraphics
- `CGEventSourceCreate`, `CGEventCreateKeyboardEvent`
- `CGEventCreateMouseEvent`, `CGEventCreateScrollWheelEvent`
- `CGEventPost`, `CGEventSetFlags`, `CGWarpMouseCursorPosition`
- Event tap constants: `kCGHIDEventTap` (0), `kCGSessionEventTap` (1)
- Mouse event types: `kCGEventMouseMoved` (5), `kCGEventLeftMouseDown` (1),
  `kCGEventLeftMouseUp` (2), `kCGEventRightMouseDown` (3),
  `kCGEventRightMouseUp` (4), `kCGEventOtherMouseDown` (25),
  `kCGEventOtherMouseUp` (26)
- Mouse button constants: left (0), right (1), center (2)
- Scroll units: line (1), pixel (0)

## Consumers & the Privilege Split

The old global C FFI bridge (`src/ffi.rs` engine lifecycle: `hagibis_start` /
`hagibis_stop` / `hagibis_status_json` / `hagibis_*_config_json`) and the GUI
root-elevation shim (`gui/elevate.c`,
`AuthorizationExecuteWithPrivileges`) have been **removed** together with
`gui/bridge.h`: the GUI never embeds the engine and never elevates. `src/ffi.rs`
now only holds the crate-private `real_home()` helper (config/log/socket path
resolution that copes with a root-launched context).

Who instantiates what:

| Struct | Instantiated by | Process privilege |
|--------|-----------------|-------------------|
| `IOKitManager` (raw path) | `hagibis-daemon` worker thread | root (LaunchDaemon, system domain) |
| `CGEventInjector` + `nsevent_helper.m` | `hagibis-agent` pipeline thread | console user (Aqua LaunchAgent) |
| `NSWorkspaceFocus` | `hagibis-agent` (and agent RPC) | console user |

The injection/focus side additionally requires a WindowServer connection in the
agent's session: `agent::run` calls `NSApplicationLoad()` — the launchd
counterpart of the implicit bootstrap a Terminal-launched CLI used to get.
Full design, XPC protocol and trust model: [Daemon + Agent Split](../components/daemon-agent.md).
