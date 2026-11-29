---
title: "macOS Backend"
description: "Daemon-side IOKit HID discovery and seizure, plus agent-side AppKit focus and event injection"
category: "modules"
source_files:
  - "src/backend/macos/ffi.rs"
  - "src/backend/macos/focus.rs"
  - "src/backend/macos/inject.rs"
  - "src/backend/macos/nsevent_helper.m"
  - "src/backend/macos/seize.rs"
  - "src/daemon/frame.rs"
  - "src/daemon/policy.rs"
  - "src/daemon/mod.rs"
  - "src/agent/engine.rs"
created: "2026-06-25"
last_updated: "2026-09-02"
---

# macOS Backend

## Purpose

The macOS implementation of the [backend traits](./backend.md) is split across the two processes described in [Daemon and Agent](../components/daemon-agent.md). The privileged daemon alone discovers and seizes HID interfaces through IOKit, captures bounded raw reports, and forwards validated frames over the [IPC protocol](../api/ipc-protocol.md). The console-user agent alone queries AppKit focus and injects keyboard, pointer, media, and system events through CoreGraphics and NSEvent.

## Key Files

| File | Role |
|------|------|
| `src/backend/macos/seize.rs` | IOKit discovery, pinned seizure, attach identity, callback generations, raw-report collection, and teardown |
| `src/backend/macos/ffi.rs` | Raw IOKit, CoreFoundation, CoreGraphics, and Objective-C helper declarations |
| `src/backend/macos/focus.rs` | `NSWorkspaceFocus` implementation |
| `src/backend/macos/inject.rs` | `CGEventInjector` implementation |
| `src/backend/macos/nsevent_helper.m` | AppKit bridge for frontmost-app queries and system-defined events |
| `src/daemon/policy.rs` | Compiled seizure allowlist and `seize_set` validation |
| `src/daemon/frame.rs` | Validated raw-report and discovery XPC frames |
| `src/daemon/mod.rs` | Seizure worker, immediate-release policy, stale-report draining, and forwarding |
| `src/agent/engine.rs` | Agent handshake, generation and sequence checks, TOFU gate, dispatch, focus, and injection |

## Architecture

```mermaid
graph LR
    Agent["Console-user agent"] -->|"pinned seize_set / discover"| IPC["XPC protocol"]
    IPC --> Daemon["Privileged daemon"]
    Daemon --> IOKit["IOKit discovery and seizure"]
    IOKit -->|"bounded raw reports"| Daemon
    Daemon -->|"validated raw_report"| IPC
    IPC --> Agent
    Agent --> Focus["AppKit focus"]
    Agent --> Inject["CGEvent and NSEvent injection"]
```

No AppKit or injection work runs in the daemon. No IOKit manager is owned by the agent's runtime pipeline.

## Daemon-Side IOKit

### Discovery Without Seizure

`discover` validates a coarse VID, PID, usage-page, and usage selector, creates an `IOHIDManager`, and opens it with options `0`. It registers no input-report callback. After a zero-duration run-loop pump, it obtains the current interfaces synchronously with `IOHIDManagerCopyDevices`, reads complete identities, deduplicates them, and enforces `MAX_DISCOVERY_RESULTS`.

The function closes and unschedules the manager and releases the copied device set, matching dictionary, and manager before returning on success or error. Discovery therefore neither captures input nor leaves a manager resident.

### Pinned Seizure Policy

Production seizure uses `seize_pinned_with_raw` and requires each selector to contain:

- allowlisted VID and PID;
- allowlisted primary usage page and usage;
- a nonzero `LocationID` that fits `u32`;
- the exact product `UC-1102AG` for VID:PID `0x0C76:0x1710`.

The daemon accepts at most eight entries and rejects duplicates, foreign tuples, unknown JSON fields, and empty `seize_set` requests. An empty desired set is represented by the dedicated release operation. The agent constructs requests only from complete configuration entries whose trust state is `Pinned`; incomplete, legacy, blocked, or unconfigured entries do not become seizure selectors.

Each runtime matching dictionary includes VID, PID, primary usage page, primary usage, and pinned location; product is included when configured. `IOHIDManagerOpen(..., IOHID_OPTIONS_TYPE_SEIZE_DEVICE)` provides exclusive access only after the daemon policy accepts the set.

### Authoritative Attach Identity

Callbacks are registered in matching, removal, then input-report order before the manager opens. The matching callback reads the live interface's authoritative properties:

```rust
pub struct DeviceIdentity {
    pub location_id: u32,
    pub vid: u16,
    pub pid: u16,
    pub usage_page: u16,
    pub usage: u16,
    pub product: String,
    pub serial: Option<String>,
}
```

An identity is admitted only when all numeric fields and the product are present and bounded, the pinned location/product/usage selector matches, and an optional serial is nonempty and bounded. The serial is observed and forwarded when hardware exposes it; it is not required by `PinnedSeizeMatch`. Reports never query device properties on the hot path: they inherit the snapshot associated with the callback's device pointer.

### Generation-Safe Callbacks

`RawCollectorCtx` stores each device pointer together with a collector generation. Opening or releasing a manager advances the generation and clears the identity map. A raw callback is accepted only when its captured generation equals the stored identity generation. A delayed detach can remove only an identity from its own generation, so pointer reuse cannot attribute an old device identity to a newly attached interface.

The agent applies a second lifetime boundary. Every XPC connection has a generation, pending replies must match request kind, request ID, generation, and deadline, and `RawReportSequences` rejects zero, duplicate, backwards, or wrong-generation sequences independently per HID interface. Disconnect and terminal handling clear sequence and TOFU generation state.

### Bounded Capture and Framing

The raw callback rejects null, empty, oversized, non-input, and out-of-range report IDs. `RawCollectorCtx` uses a bounded FIFO; when full it removes the oldest report and increments `lost_count`. Draining atomically empties the queue.

Before transmission, `RawReportFrame::try_from_raw` revalidates nonzero location and sequence, bounded product and optional serial, and bounded nonempty report bytes. The frame carries location, VID/PID, usage tuple, product, optional serial, report ID, daemon sequence, capture timestamp, and raw XPC data.

### Immediate Release and Stale-Report Clearing

The daemon's worker confines `IOKitManager` to the thread whose CFRunLoop scheduled it. A changed seizure generation causes close-before-reopen. After an open, the worker verifies that the desired generation and match set are still current; otherwise it immediately releases the newly opened manager.

Loss of a ready authoritative console agent makes `seize_decision` return `Release` immediately even when a desired set remains stored. Explicit release, console-UID change, and agent disconnect drain the collector. `drain_and_forward` also clears queued reports whenever seizure is inactive. These rules prevent reports captured under a stale owner or policy generation from reaching a later session.

## Agent-Side Focus and Injection

The agent pipeline creates `CGEventInjector`, `NSWorkspaceFocus`, and `Dispatcher`; accepted daemon frames pass connection-sequence and TOFU checks before parsing and dispatch. Focus is read for each accepted frame so application-specific mappings use the current frontmost bundle identifier.

### AppKit Focus

`NSWorkspaceFocus::focused_app` calls `hagibis_focused_app`, which reads `[NSWorkspace sharedWorkspace].frontmostApplication` inside an autorelease pool. The bridge copies the bundle identifier and localized name into fixed 256-byte Rust buffers and returns `None` when no frontmost application exists.

### CoreGraphics and NSEvent Injection

`CGEventInjector` owns one reusable HID-system `CGEventSource`. It posts keyboard events and modifier combinations to the session tap; relative pointer movement, clicks, and line-based scrolling use the HID tap. Temporary `CGEvent` objects are released after posting.

Volume, mute, play, and brightness use `NSEventTypeSystemDefined` events created by `nsevent_helper.m`. Sleep, restart, shutdown, and eject use the same AppKit bridge with their system subtypes. The Objective-C entry points use autorelease pools and post each event's `CGEvent` representation at the HID tap.

## Ownership and Cleanup

- CoreFoundation create/copy results are balanced with `CFRelease`. Matching dictionaries and arrays use standard CF type callbacks so containers retain members while local references are released.
- The callback contexts created with `Arc::into_raw` are reclaimed with `Arc::from_raw` only after the manager is closed and callbacks can no longer fire.
- `IOKitManager::release` is idempotent, unschedules from the same thread's run loop, closes the manager, releases it, invalidates callback generations, and nulls owned pointers.
- `Drop` calls `release`, implementing the [anti-zombie guarantee](../concepts/anti-zombie.md) if the worker unwinds while a device is seized.
- `CGEventInjector::drop` releases its reusable event source; every created event is released after use.

## Hardware and OS Uncertainties

- `LocationID` is usually a `CFNumber` but can be little-endian `CFData`; the reader accepts only one to four bytes and rejects other shapes.
- IOKit's product-key filtering can depend on enumeration timing. The attach callback therefore rereads and verifies the authoritative product before admitting reports, even when the product was included in the matching dictionary.
- Some devices expose no serial number. Such interfaces remain distinguishable by location, VID/PID, usage, and product, but have greater residual spoofing and port-replacement risk than serial-bearing hardware.
- Product and serial strings must be valid bounded UTF-8. Missing, empty, oversized, or wrong-typed properties make an attach identity incomplete.
- CoreGraphics posting has no success return after event creation. Effective injection also depends on the agent's WindowServer session and Accessibility permission; the agent reports denied permission separately.
