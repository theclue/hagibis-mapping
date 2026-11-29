---
title: "HID Report Layer"
description: "Validates and decodes authoritative raw-report frames into typed keyboard, consumer, media, vendor, or unknown reports"
category: "modules"
source_files:
  - "src/hid/mod.rs"
  - "src/hid/parser.rs"
  - "src/hid/report.rs"
  - "src/hid/keycode.rs"
  - "src/daemon/frame.rs"
  - "src/agent/engine.rs"
  - "src/agent/xpc.rs"
created: "2026-06-25"
last_updated: "2026-09-02"
---

# HID Report Layer

## Purpose

The HID module converts validated raw input bytes into typed `Report` values for the [engine](./engine.md). In the production macOS path, it does not read devices or call GUI/backend FFI directly. The privileged daemon captures input through the [macOS backend](./backend-macos.md), creates bounded `raw_report` frames, and sends them over the [IPC protocol](../api/ipc-protocol.md). The [daemon-agent pipeline](../components/daemon-agent.md) rejects invalid identity or replayed frames before invoking this parser.

## Key Files

| File | Role |
|------|------|
| `src/hid/mod.rs` | Declares the HID submodules and re-exports the principal report and keycode types. |
| `src/hid/parser.rs` | Implements report-ID dispatch and actual-buffer-length checks. |
| `src/hid/report.rs` | Defines typed report structures and the `Report` enum. |
| `src/hid/keycode.rs` | Defines keyboard usages, hub button constants, and consumer-bit helpers. |
| `src/daemon/frame.rs` | Constructs and bounds the authoritative daemon `raw_report` frame. |
| `src/agent/engine.rs` | Rejects replay/stale frames and validates observed identity before parsing. |
| `src/agent/xpc.rs` | Decodes frame data and calls `parse()` with the received buffer. |

## Runtime Data Flow

```mermaid
graph LR
    Device["HID device"] --> Mac["macOS backend"]
    Mac --> Frame["Bounded daemon frame"]
    Frame --> IPC["IPC decoder"]
    IPC --> Replay["Agent replay gate"]
    Replay --> Identity["Identity and trust gate"]
    Identity --> Parser["HID parser"]
    Parser --> Report["Typed Report"]
    Report --> Engine["Engine"]
```

The daemon frame is the authoritative raw-input envelope. `RawReportFrame::try_from_raw()` refuses a zero location, invalid product or serial strings, empty or oversized data, report IDs outside `u8`, and sequence zero. Its identity fields include VID, PID, usage page, usage, location, product, and optional serial; `data` is transported as raw bytes rather than JSON in the live path.

The agent performs two gates before HID parsing:

1. `RawReportSequences::accept()` rejects sequence zero, the wrong connection generation, duplicate sequence numbers, and stale sequence numbers independently per device interface.
2. `handle_frame()` evaluates the frame's complete observed identity against configured trust and pins. Rejected or mismatched devices never reach `AgentFrame::to_report()`.

Only an accepted frame reaches `parse(&self.data, self.report_id as u32, self.data.len())`. Replay detection therefore belongs to the agent, not the HID parser.

## Public API

### `parse()`

```rust
pub fn parse(data: &[u8], report_id: u32, _report_len: usize) -> Report
```

`parse()` uses `data.len()`, the actual received buffer length, before indexing or slicing. The `report_len` argument is intentionally unused; descriptor or caller metadata cannot make a truncated buffer safe.

| Report ID | Required actual length | Result |
|-----------|------------------------|--------|
| `0x01` | At least 9 bytes | `Keyboard`; modifier at byte 1 and six key slots at bytes 3–8. |
| `0x52` | At least 2 bytes | `MediaKeys`; flags come from byte 1. |
| `0x3F` | Non-empty frame | `Vendor`. |
| Other nonzero ID | Non-empty frame | `Unknown`. |

An empty buffer is always `Unknown`. A truncated `0x01` or `0x52` buffer is also `Unknown`; exact boundary lengths are accepted. Keyboard decoding discards zero-valued empty slots and wraps each remaining byte in `KeyCode`.

### Future Windows report-ID-zero branch

The parser contains a report-ID-zero length heuristic: an actual buffer of at least 8 bytes is decoded as a keyboard report, 4–7 bytes as a consumer report, and fewer than 4 bytes as `Unknown`. This branch is retained and tested for future Windows/no-report-ID input support. It is not the active authoritative daemon-agent runtime contract and must not be described as descriptor-length dispatch: the decision uses `data.len()`, not `report_len`.

### Report types

```rust
pub enum Report {
    Keyboard(KeyboardReport),
    Consumer(ConsumerReport),
    MediaKeys(MediaKeysReport),
    Vendor,
    Unknown,
}
```

| Variant | Contents and handling |
|---------|-----------------------|
| `Keyboard` | `modifier: u8` plus up to six currently pressed, nonzero `KeyCode` values. |
| `Consumer` | A `ConsumerBits` byte for volume, mute, and play/pause queries. |
| `MediaKeys` | Boolean play, fast-forward, rewind, next-track, and previous-track flags from report `0x52`. |
| `Vendor` | Recognized vendor-defined report `0x3F`; no payload is decoded. |
| `Unknown` | Empty, truncated, unsupported, or otherwise unrecognized input. |

`src/hid/mod.rs` re-exports `KeyCode`, `KeyboardReport`, `ConsumerReport`, `MediaKeysReport`, and `Report`. `ConsumerBits` remains available through `hid::keycode`.

## Keycode Handling

`KeyCode(pub u8)` preserves each USB HID keyboard-page usage as received and implements equality and hashing for pressed-key state tracking. The four named constants emitted by the hub are:

| Constant | Value | Meaning |
|----------|-------|---------|
| `BTN_TOP_LEFT` | `0x0F` | Top-left button, short press. |
| `BTN_TOP_LEFT_HOLD` | `0x14` | Top-left button, hold longer than 500 ms. |
| `BTN_BOTTOM_RIGHT` | `0x46` | Bottom-right button, short press. |
| `BTN_BOTTOM_RIGHT_HOLD` | `0x20` | Bottom-right button, hold longer than 500 ms. |

`ConsumerBits(pub u8)` exposes focused bit tests rather than decoding unrelated consumer usages:

| Method | Mask | Meaning |
|--------|------|---------|
| `has_vol_up()` | `0x01` | Volume up. |
| `has_vol_down()` | `0x02` | Volume down. |
| `has_mute()` | `0x04` | Mute. |
| `has_play_pause()` | `0x40` | Play/pause. |

Combined masks can make multiple helpers true; zero makes all helpers false.

## Parsing Example

This test-backed composite keyboard input contains report ID `0x01`, modifier `0x08`, and keycode `0x46`:

```rust
let data = [0x01, 0x08, 0x00, 0x46, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
if let Report::Keyboard(kb) = parse(&data, 0x01, 10) {
    assert_eq!(kb.modifier, 0x08);
    assert_eq!(kb.keycodes, vec![KeyCode(0x46)]);
}
```
