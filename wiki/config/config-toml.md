---
title: "Configuration File Reference"
description: "TOML schema, defaults, validation, device trust, and discovery workflow"
category: "config"
source_files:
  - "src/config/types.rs"
  - "src/config/defaults.rs"
  - "src/config/manager.rs"
  - "src/agent/tofu.rs"
  - "src/agent/rpc.rs"
  - "src/agent/engine.rs"
  - "src/cli.rs"
created: "2026-06-25"
last_updated: "2026-09-02"
---

# Configuration File Reference

`config.toml` defines trusted HID interfaces, default control mappings, per-application profiles, logging, and destructive-event policy. The [config module](../modules/config.md) parses, migrates, validates, and saves it.

## Top-Level Schema

```toml
schema_version = 2
allow_destructive = false

[device]
# [[device.seize]] entries

[default]
# control mappings

[[profiles]]
# optional application overrides

[logging]
loglevel = "debug"
```

| Field | Required | Default | Meaning |
|---|---:|---|---|
| `schema_version` | No | Legacy input defaults to `0`; production defaults emit `2` | On-disk schema version. Current files should specify `2`. |
| `allow_destructive` | No | `false` | Permits bindings for Sleep (`11`), Restart (`12`), and Shutdown (`13`). Such bindings are rejected by RPC validation while this is false. |
| `device` | No | Empty seize list in `Config::default` | HID selector whitelist. The generated production file contains three pending selectors. |
| `default` | Yes | No mappings when deserialized from an empty table | Fallback mappings. The generated production file supplies all eight controls. |
| `profiles` | No | `[]` | Ordered per-application overrides. |
| `logging.loglevel` | No | `"info"` at the type level | Runtime log level. The generated production file explicitly uses `"debug"`. |

## Device Selectors and Identity

Each `[[device.seize]]` selector has these fields:

| Field | Type | Required | Matching rule |
|---|---|---:|---|
| `vendor_id` | Hex string | Yes | Parsed as a `u16`; `0x`/`0X` is optional and surrounding whitespace is ignored. |
| `product_id` | Hex string | Yes | Same parsing as `vendor_id`. |
| `usage_page` | `u16` | No in TOML | Selector component. Discovery and macOS runtime seizure require an explicit value. |
| `usage` | `u16` | No in TOML | Selector component. Discovery and macOS runtime seizure require an explicit value. |

Selectors are ORed; fields within one selector are ANDed. Runtime frame matching is exact across VID, PID, usage page, and usage. Omitting either usage field therefore does not produce a runtime-seizable entry.

The nested `[device.seize.identity]` table contains:

| Field | Required for `pinned` | Meaning |
|---|---:|---|
| `location_id` | Yes | Non-zero USB location, as hexadecimal (`"0x…"`) or decimal. |
| `product` | Yes | Exact HID product string. |
| `serial` | No | Exact USB serial string when present. |
| `trust` | Yes | Case-insensitive `pinned`, `pending`, `legacy`, or `blocked`; omitted trust defaults to `pending`. |

### Trust Meanings

- `pending`: observation-only and fail-closed. It never injects input and must be explicitly pinned or blocked through discovery.
- `pinned`: eligible for seizure only when the selector and all recorded identity pins match. Location and product are mandatory; a configured serial must also match. Unknown/zero location, product mismatch, or serial mismatch rejects the interface.
- `blocked`: never seized, even when its selector matches.
- `legacy`: accepted only as an old input value. Migration changes it to `pending`; it is also observation-only if evaluated before migration.

There is no automatic pinning. Only complete `pinned` entries are forwarded into the macOS seizure set. `pending`, `legacy`, `blocked`, malformed, partial, or zero-location entries do not enter runtime seizure. Windows configuration ownership and mapping runtime are future-only; the shipped Windows agent and daemon runtime are disabled.

### Generated Device Defaults

The generated file contains three `pending` entries:

| VID:PID | Usage page:usage | Initial identity |
|---|---|---|
| `05AC:029C` | `1:6` keyboard | No pins |
| `05AC:029C` | `12:1` consumer control | No pins |
| `0C76:1710` | `12:1` consumer control | `product = "UC-1102AG"` |

Minimal pending entry from the generated configuration:

```toml
schema_version = 2

[[device.seize]]
vendor_id = "0x0C76"
product_id = "0x1710"
usage_page = 12
usage = 1

[device.seize.identity]
trust = "pending"
product = "UC-1102AG"

[default]
```

A valid pinned entry has a non-zero location and non-empty product; serial is optional:

```toml
schema_version = 2

[[device.seize]]
vendor_id = "0x05AC"
product_id = "0x029C"
usage_page = 1
usage = 6

[device.seize.identity]
location_id = "0x14100000"
product = "HAGIBIS Hub"
serial = "AB12CD34"
trust = "pinned"

[default]
```

## Validation Rules

Saving validates the structural device rules below; agent RPC saves additionally validate bindings and destructive events.

- `schema_version` must equal `2` after migration.
- VID and PID must each parse as hexadecimal `u16` values.
- A pinned location must parse as `u64` and be non-zero.
- A pinned product must be non-blank and at most 256 bytes.
- A pinned serial is optional, but when present must be non-blank and at most 256 bytes.
- A pinned entry missing any mandatory pin is rejected as incomplete.
- Keyboard bindings must be empty or parse successfully according to [keyboard binding syntax](../modules/config-combo.md).
- Sleep, Restart, and Shutdown bindings require `allow_destructive = true`; Eject and Brightness are not classified as destructive.

Duplicate and overlap detection canonicalizes VID/PID first, so prefixed and unprefixed spellings are equivalent. Two entries conflict when VID and PID match and both usage dimensions overlap. Equal values overlap, and an omitted usage field is a wildcard for validation. For example, `(usage_page=1, usage omitted)` conflicts with `(usage_page omitted, usage=6)` for the same VID/PID. Keep every selector disjoint and explicit.

## Discovery and Pinning

Discovery is deliberately non-seizing: the engine must be stopped and the daemon must report seizure inactive. The selected config entry must be `pending` and must have an exact VID/PID/usage-page/usage selector.

Use the [CLI](../modules/cli.md) one-shot workflow:

```text
override-hub discover --config-index 0
override-hub discover --config-index 0 --pin --identity-index 0
override-hub discover --config-index 0 --block --identity-index 0
```

The CLI reads the selector at the zero-based config index, stops and releases the engine if necessary, discovers identities, and optionally commits one selected identity. Pinning records the observed non-zero location, exact product, optional serial, and `trust = "pinned"`; blocking records the same observed identity with `trust = "blocked"`. If the engine was previously running, the combined pin/block command starts it again after the commit.

Discovery returns a short-lived random lease token bound to the exact selector, config entry, daemon generation, observed identity, and RPC session. Trust must be committed on that same connection/session. Therefore, use `--pin` or `--block` in the same CLI invocation; a token printed by discover-only cannot be reused by a later CLI process after its session closes. See the [IPC protocol](../api/ipc-protocol.md) for the underlying `DeviceDiscover`, `TrustPin`, and `TrustBlock` calls.

## Control Mappings

The generated `[default]` table supplies all controls:

| Control | Generated event |
|---|---|
| `button_top_left` | Keyboard `Shift+Cmd+N` |
| `button_top_left_hold` | Keyboard `Cmd+T` |
| `button_bottom_right` | Keyboard `Shift+Cmd+4` |
| `button_bottom_right_hold` | Keyboard `Shift+Cmd+3` |
| `play_pause` | Media key `16` |
| `knob_cw` | Media key `0` |
| `knob_ccw` | Media key `1` |
| `knob_click` | Media key `7` |

Mappings use a `type` discriminator:

```toml
[default.button_top_left]
type = "Keyboard"
binding = "Shift+Cmd+N"
label = "Screenshot" # optional

[default.knob_cw]
type = "MediaKey"
key_type = 0
```

Supported variants are `Keyboard { binding, label? }`, `MediaKey { key_type, label? }`, `SystemEvent { subtype, data, label? }`, `MouseMove { dx, dy, label? }`, `MouseClick { button, x?, y?, label? }`, and `MouseScroll { dx, dy, label? }`. Empty labels fall back to the binding or the event's built-in label.

## Profiles and Logging

Profiles are checked in order. The first matching `app_id` is merged over `[default]`; omitted mapping fields inherit their defaults.

```toml
[[profiles]]
app_id = "com.apple.Terminal"
app_name = "Terminal"

[profiles.mappings]
button_top_left = { type = "Keyboard", binding = "Cmd+N" }
```

`logging.loglevel` defaults to `"info"` when omitted, while the generated file sets `"debug"`. Runtime handling recognizes `debug`, `info`, and `warn`; an unrecognized value falls back to info behavior.

## Migration, Loading, and Saving

Schema `0` or other older input is migrated in memory to schema `2`. Entries without identity become pin-less `pending` entries. Migration preserves `blocked` identities and complete `pinned` identities; every other identity, including `legacy` and incomplete pinned data, becomes `pending`. Loading does not rewrite the source file; the migrated form is persisted only by an explicit save.

A schema version greater than `2` fails migration as unsupported. On the file load path, migration, parse, or read failure falls through to regeneration of the generated defaults; callers using the migration function directly receive the error.

On Unix, loading and saving follow the protections detailed in [configuration security](../concepts/config-security.md): secure directory ownership/modes, a non-blocking directory lock, `O_NOFOLLOW`, descriptor-based file checks, owner-only files, and atomic synchronized replacement. A rejected unsafe file is not read or overwritten; malformed or unsupported content is regenerated from defaults.
