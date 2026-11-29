---
title: "Windows Backend"
description: "Disabled experimental Windows mapping internals and the work required before runtime enablement"
category: "modules"
source_files:
  - "src/backend/windows/mod.rs"
  - "src/backend/windows/seize.rs"
  - "src/backend/windows/identity.rs"
  - "src/backend/windows/inject.rs"
  - "src/backend/windows/brightness.rs"
  - "src/backend/windows/eject.rs"
  - "src/backend/windows/focus.rs"
  - "src/backend/windows/ffi.rs"
  - "src/bin/hagibis-agent.rs"
  - "src/bin/hagibis-daemon.rs"
  - "build.rs"
created: "2026-06-25"
last_updated: "2026-11-29"
---

# Windows Backend

## Status and Purpose

> **The Windows runtime is active.** `hagibis-agent.exe` is a single
> per-user process (no elevated daemon: RawInput `RIDEV_INPUTSINK|RIDEV_EXCLUDE`
> + `WH_KEYBOARD_LL` run unprivileged) that owns capture, TOFU trust, parse,
> dispatch, `SendInput` injection, config and the NDJSON 1.0 control plane on
> the named pipe `\\.\pipe\com.gabrielebaldassarre.override-hub.agent`.
> CLI (`hagibis_hub_mapper.exe`) and tray GUI (`hagibis-gui.exe`) are pure pipe
> clients. See `src/agent/win_engine.rs`, `src/agent/win_pipe.rs`,
> `src/gui_win/`, and the README "Windows" section.

The generic `HIDBackend::seize()` path remains fail-closed (calls `release()`
and returns `Error::Seize`); the only live capture path is `seize_pinned()`
(reached from `agent::win_engine` only with a complete pinned identity that is
revalidated against the present device's SetupAPI container id before any
RawInput exclusion or hook is registered).

## Key Files

| File | Future-only role |
|------|------------------|
| `mod.rs` | Windows compile surface; re-exports `WinHIDManager`, `SendInputInjector`, and `Win32Focus` inside the platform backend |
| `seize.rs` | Fail-closed generic seizure plus unreachable pinned RawInput and hook prototype |
| `identity.rs` | SetupAPI container/instance discovery and exact pinned-identity matching |
| `inject.rs` | `SendInput` keyboard, mouse, media, and system-event prototype |
| `brightness.rs` | External-monitor DXVA2/DDC-CI brightness prototype |
| `eject.rs` | Optical-media eject prototype |
| `focus.rs` | Foreground executable-name query prototype |
| `ffi.rs` | Manual Win32 ABI types, constants, structures, and imports |
| `build.rs` | Best-effort Windows `asInvoker` manifest and `VERSIONINFO` resources |

## Dependencies

```mermaid
graph LR
    Runtime["Disabled agent and daemon stubs"] -. no call .-> WB["Windows backend internals"]
    WB --> Capture["RawInput and keyboard hook"]
    WB --> Identity["SetupAPI identity"]
    WB --> Injection["SendInput and system actions"]
    WB --> Display["DXVA2 / DDC-CI"]
    WB --> Focus["Foreground process query"]
    Capture --> FFI["Win32 FFI"]
    Identity --> FFI
    Injection --> FFI
    Display --> FFI
    Focus --> FFI
```

The internals implement traits from the [Backend](./backend.md), but the
disabled Windows entry points do not construct or run them. `ffi.rs` links
SetupAPI, HID, Advapi32, and DXVA2 where required; the Rust toolchain supplies
the normal Kernel32/User32 imports.

## Runtime Boundary

The apparent Rust exports are not a supported public runtime API:

- `windows::seize` and `windows::identity` are private modules.
- `WinHIDManager` is re-exported for crate/platform compilation, but its trait
  `seize()` always fails closed.
- `seize_pinned()` is crate-private and has no runtime/configuration caller.
- The agent and daemon Windows `main` functions exit before any backend can run.

This boundary must remain intact until a trusted Windows runtime owns capture,
transport, lifecycle, and configuration.

## Future-Only Capture and Suppression Design

### RawInput and message processing

The unreachable pinned path would create a message-only window, register
keyboard usage `1:6` and consumer usage `12:1` with
`RIDEV_INPUTSINK | RIDEV_EXCLUDE`, and process `WM_INPUT`. It parses HID payloads
with the shared parser and queues `Report` values. `run_once()` drains at most
16 pending `WM_INPUT` messages before dispatching one general message, avoiding
message-loop starvation.

RawInput registration is usage-wide, not device-specific. Therefore any future
runtime must continue to pass non-matching interfaces to `DefWindowProcW` and
must not enable exclusion or suppression from VID/PID alone.

### Trust-aware identity

Suppression requires a complete `PinnedIdentity` containing all of:

| Identity component | Required check |
|--------------------|----------------|
| VID and PID | Exact values, not only membership in the known-hub list |
| Usage page and usage | Exact HID interface role |
| Container ID | Exact SetupAPI `DEVPKEY_Device_ContainerId` GUID |
| Interface ID | Exact RawInput device path |

`seize_pinned()` validates every field, resolves the present hub through
SetupAPI, and rejects a container mismatch before registering RawInput or the
hook. Each `WM_INPUT` packet must then match all six pinned fields. On device
removal, the code clears tracked virtual keys and the global suppression
identity. Generic seizure clears all suppression state and fails.

The low-level `WH_KEYBOARD_LL` prototype suppresses only recently observed hub
virtual-key codes while a validated suppression identity exists. Entries expire
after three seconds. Events marked `LLKHF_INJECTED` or
`LLKHF_LOWER_IL_INJECTED` pass through, preventing suppression of synthetic
input. A future runtime must preserve these trust gates, verify reconnects
against the pin before restoring suppression, and validate consumer-page
suppression on Windows hardware; the keyboard hook cannot independently
attribute consumer-page media events.

### Device notifications

The prototype registers `GUID_DEVINTERFACE_HID` notifications. Notification
names are currently screened by known VID text for presence changes, while
actual input suppression requires the stronger complete pin. Failure to
register notifications is nonfatal and leaves polling as the intended fallback.

## Future-Only Output and Context Internals

### Injection

`SendInputInjector` contains direct `SendInput` calls for key up/down, modifier
combinations, relative mouse motion, left/right/middle clicks, and vertical or
horizontal wheel events. Its media mapping is limited to volume up/down, mute,
play/pause, next, and previous; unsupported Apple `NX_KEYTYPE` values return
`Error::Inject`.

System-event prototypes route subtype 10 to optical eject, subtype 53 to
brightness, and subtypes 11–13 to sleep, restart, and shutdown. These paths are
not runtime-accessible. Sleep/restart/shutdown additionally fail unless
`SeShutdownPrivilege` can be enabled for the current token.

### Brightness, eject, and focus

- **Brightness:** DXVA2 targets the first primary-display physical monitor with
  `MC_CAPS_BRIGHTNESS`, moving about 10% of its reported range. This is only a
  DDC-CI path for compatible external monitors. The WMI/COM cascade required by
  built-in laptop panels is not implemented.
- **Eject:** the code enumerates drive letters, finds `DRIVE_CDROM`, converts a
  `\Device\CdRomN` target to `\\.\CdRomN`, and sends
  `IOCTL_STORAGE_EJECT_MEDIA`. No drive or no reachable media produces an
  explicit injection error.
- **Focus:** `Win32Focus` reads the foreground PID and executable path, then uses
  the executable file stem for both `FocusedApp.id` and `name`. This is a
  prototype Windows identifier, not a shipped profile format.

## Allocation and Processing Bounds

Untrusted or driver-reported lengths are bounded before allocation or pointer
arithmetic:

| Input | Bound |
|-------|-------|
| Entire RawInput packet | 64 KiB |
| One HID report | 4,096 bytes |
| HID reports per packet | 256 |
| RawInput interface name | 4,096 UTF-16 code units |
| Device-notification name | 512 bytes, read up to 256 UTF-16 code units |
| SetupAPI hardware-ID list | 1,024 bytes |
| SetupAPI instance ID | 4,096 UTF-16 code units |
| Physical monitors | 32 entries with checked sizing and fallible reservation |
| `WM_INPUT` drain | 16 messages per `run_once()` call |

The `VecDeque<Report>` itself has no explicit queue-length bound. Before runtime
enablement, backpressure or a fixed queue cap is required so sustained input
cannot grow memory without limit.

## UAC and Binary Resources

For Windows targets, `build.rs` asks `winresource` to embed an `asInvoker`
manifest with `uiAccess="false"` plus product name, description, and version.
This does not request elevation or produce a UAC prompt. Resource compilation
is best-effort: failure emits a Cargo warning rather than failing the build.

The shutdown privilege bootstrap attempts `OpenProcessToken`,
`LookupPrivilegeValueW`, and `AdjustTokenPrivileges`, caching success or failure.
An ordinary filtered `asInvoker` token may not contain the privilege; destructive
system events then return an error. This behavior must not be presented as
automatic administrative capability.

## Remaining Windows Work

1. **Hardware validation:** run the full matrix on physical Windows machines
   (multiple hubs, USB hubs, unplug/replug, sleep/resume, elevated foreground
   apps, DDC-CI vs laptop panels, optical eject).
2. **Consumer-page suppression:** the `WH_KEYBOARD_LL` hook cannot attribute
   consumer-page media events; verify RawInput exclusion fully covers them on
   real hardware and bound the report queue (currently unbounded `VecDeque`).
3. **WMI brightness path** for built-in laptop panels.
4. **Packaging/signing:** Authenticode signing + an installer (MSI/MSIX) —
   today distribution is a zip + `scripts/install.ps1` (HKCU Run key).
5. **CI:** add a Windows runner to `.github/workflows` running
   `cargo test --target x86_64-pc-windows-msvc` and `make windows-check`.

Until those requirements are met, the Windows files are implementation research
behind a fail-closed boundary, not user-facing functionality.
