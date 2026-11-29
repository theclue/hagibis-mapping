---
title: "Configuration System"
description: "Versioned configuration schema, device trust policy, validation, and agent-owned persistence"
category: "modules"
source_files:
  - "src/config/mod.rs"
  - "src/config/types.rs"
  - "src/config/defaults.rs"
  - "src/config/manager.rs"
  - "src/agent/rpc.rs"
  - "src/agent/tofu.rs"
created: "2026-06-25"
last_updated: "2026-09-02"
---

# Configuration System

## Purpose

The configuration module defines the versioned data model for device selectors, explicit device trust, button mappings, application profiles, logging, and destructive-event policy. It also provides production defaults and hardened TOML file I/O. The unprivileged user [agent](../components/daemon-agent.md) owns live configuration and persistence; clients read, save, reload, discover, pin, and block through the [IPC protocol](../api/ipc-protocol.md).

## Key Files

| File | Role |
|---|---|
| `src/config/mod.rs` | Declares the configuration submodules and re-exports `Config`, `ButtonMappingSet`, and `TargetEvent` |
| `src/config/types.rs` | Schema version 2 types, migration, selector validation, trust states, mappings, and event policy |
| `src/config/defaults.rs` | Documented schema version 2 default TOML |
| `src/config/manager.rs` | Secure loading, validation-before-save, locking, ownership/mode checks, and atomic persistence |
| `src/agent/rpc.rs` | Agent-owned config transactions and discovery lease commit handlers |
| `src/agent/tofu.rs` | Fail-closed runtime trust evaluation and discovery lease state machine |

## Schema and Public API

`Config::CURRENT_SCHEMA_VERSION` is **2**. The top-level structure is:

```rust
pub struct Config {
    pub schema_version: u32,
    pub device: DeviceConfig,
    pub default: ButtonMappingSet,
    pub profiles: Vec<Profile>,
    pub logging: LoggingConfig,
    pub allow_destructive: bool,
}
```

- `device.seize` is the device-interface selector allowlist.
- `default` contains the eight fallback hub-control mappings.
- `profiles` contains ordered per-application partial overrides; `ButtonMappingSet::merge` fills omitted fields from `default`.
- `logging.loglevel` defaults to `"info"`; the shipped TOML selects `"debug"`.
- `allow_destructive` defaults to `false`. Agent validation rejects Sleep, Restart, or Shutdown bindings unless it is explicitly enabled; `TargetEvent::is_destructive` does not classify Eject or Brightness as destructive.

The complete TOML field and `TargetEvent` reference is in [Configuration File Reference](../config/config-toml.md).

## Device Selectors and Identity

Each `DeviceMatch` has required hexadecimal `vendor_id` and `product_id` strings, optional `usage_page` and `usage`, and an optional `DeviceIdentity`. Entries are ORed; fields in one selector are ANDed. VID/PID parsers accept values with or without `0x` and ignore surrounding whitespace.

```rust
pub struct DeviceIdentity {
    pub serial: Option<String>,
    pub location_id: Option<String>,
    pub product: Option<String>,
    pub trust: Trust,
}
```

`location_id` accepts prefixed hexadecimal or bare decimal. A complete Pinned identity requires:

- a parseable, nonzero `location_id`;
- a nonempty `product` of at most 256 bytes; and
- when present, a nonempty `serial` of at most 256 bytes.

`Config::validate` rejects malformed VID/PID values, unsupported schema versions, incomplete Pinned identities, and duplicate or overlapping selectors. Overlap is computed after canonical VID/PID parsing: an omitted usage field is a wildcard, so selectors conflict when each usage dimension is equal or either side omits it. Runtime trust lookup and explicit discovery require exact VID/PID/usage selectors; partial selectors never authorize dispatch.

## Trust States and Runtime Policy

Trust values deserialize case-insensitively and serialize in lowercase.

| State | Meaning and runtime result |
|---|---|
| `Pending` | Observation-only; reports are rejected and the entry is eligible for explicit discovery |
| `Legacy` | Pre-version-2 input state; observation-only and normalized to `Pending` by migration |
| `Pinned` | Eligible only when identity pins are complete; location and product must match, and a configured serial must also match |
| `Blocked` | Always rejected and counted |

Pending and Legacy entries **never auto-pin**, dispatch, or normally enter the daemon seize set. Missing entries and identity mismatches also fail closed. Pinning a serial-less device still leaves physical-device spoofing risk because runtime can compare only location and product.

## Migration and Version Handling

`migrate` is idempotent for current data and runs on load and `ConfigSave` parsing:

1. A schema version greater than 2 is rejected rather than interpreted.
2. An older or omitted version is set to 2.
3. A selector without an identity receives an empty `DeviceIdentity` in `Pending` state.
4. `Blocked` and complete `Pinned` identities are preserved.
5. `Legacy`, incomplete `Pinned`, and other non-blocked identities become `Pending`.

Loading migration changes memory only; it does not rewrite the user's file. A later explicit save persists the migrated schema. `load_or_default` does not activate an unreadable, unparsable, or future-version configuration: it falls back to the built-in version-2 defaults. Unsafe-permission files are neither read nor overwritten.

## Agent Ownership and Config Transactions

The agent is the single live-config and file owner. `ConfigGet` clones its in-memory `Config`; `ConfigSave`, `ConfigReload`, `TrustPin`, and `TrustBlock` serialize mutations with `Shared::config_writer`. A normal save transaction parses JSON, migrates it, validates event bindings and destructive-event policy, calls `manager::save` for full schema validation and durable persistence, then swaps the live config, resets trust announcements, clears the last seize error, and requests reconciliation.

```rust
let _writer = shared.config_writer.lock().unwrap_or_else(|e| e.into_inner());
let config: Config = serde_json::from_value(cfg_json)
    .map_err(|e| format!("config parse: {e}"))?;
let config = crate::config::types::migrate(config)?;
validate(&config)?;
manager::save(&config, &path).map_err(|e| format!("save: {e}"))?;
*shared.lock_config() = config;
```

The live swap occurs only after the atomic disk save succeeds. Reload uses the same writer mutex before loading and replacing live state. Configuration persistence and runtime ownership do not belong to an FFI bridge or a root engine.

## Explicit Discovery Lease Commit

Discovery is non-seizing and requires the engine and daemon seizure to be stopped. `DeviceDiscover` accepts an exact Pending selector and asks the daemon to observe interfaces. The agent then creates an opaque CSPRNG lease bound to the client session, daemon generation, config-entry index, exact selector, discovery ID, observed identity set, and expiry.

`TrustPin` and `TrustBlock` must use the same connection, lease token, and one returned five-component interface key. The transaction is:

1. `Available` → `Reserved`: verify lease ownership, generation, deadline, entry, selector, and selected observed identity.
2. Under `config_writer`, clone current config and recheck that the selector and trust state have not become stale.
3. Copy the authoritative nonzero location, product, and optional serial; set trust to Pinned or Blocked; validate the full configuration.
4. `Reserved` → `Persisting`, then atomically save and replace live configuration.
5. Consume the lease, reset announcements, and request one reseize/reconciliation.

Failures before durable persistence roll back only when lease reuse remains safe. Disconnect or generation change revokes available leases and marks active reservations cancelled. Once persistence begins and the disk write linearizes, cancellation or expiry cannot reverse the durable commit. Success returns `committed: true`; `apply_pending: true` means persistence succeeded but the reconciliation command could not be queued. It is not reported as a failed trust commit.

## Safe Persistence

`manager::save` first runs `Config::validate`, obtains the nonblocking directory lock on Unix, serializes TOML, and performs an atomic same-directory write:

1. Create a unique temporary file with `O_NOFOLLOW | O_EXCL`.
2. Write, flush, and `sync_all` its content.
3. Apply mode `0600` with `fchmod` on the open descriptor.
4. Rename the completed temporary file over `config.toml`.
5. Remove the temporary file if any step fails.

Unix loads use `O_NOFOLLOW`, require a regular file, reject group/world-writable mode bits, and require ownership by the effective user; the root/invoking-real-user case is accepted for compatibility. `validate_secure_directory` walks existing path components without following unsafe symlinks, accepts only effective-user or root ownership, and rejects writable ancestors except trusted root sticky directories. The config directory lock prevents concurrent manager operations; lock failure makes loading use defaults and makes saving return `WouldBlock`. Windows retains atomic write/rename but has no Unix `flock`, ownership, or mode enforcement. See [Configuration Security](../concepts/config-security.md) for the filesystem threat model.

## Dependencies

```mermaid
graph LR
    Clients["GUI / CLI"] --> IPC["IPC protocol"]
    IPC --> Agent["User agent RPC"]
    Agent --> Config["Configuration module"]
    Config --> Serde["serde + toml"]
    Config --> FS["Filesystem"]
    Agent --> Trust["TOFU trust state"]
    Trust --> Daemon["Privileged daemon"]
```

- **Internal:** [Daemon + Agent Split](../components/daemon-agent.md), [IPC Protocol](../api/ipc-protocol.md), `crate::error`, `crate::logging`, and `config::combo`.
- **External:** `serde`, `serde_json`, `toml`, `libc`, and standard filesystem, synchronization, and Unix APIs.

## Default Configuration

The shipped version-2 TOML defines three exact Pending selectors: two `0x05AC:0x029C` interfaces for keyboard `(1,6)` and consumer control `(12,1)`, plus `0x0C76:0x1710` consumer control `(12,1)` with product observation `UC-1102AG`. None ships Pinned. Default mappings are `Shift+Cmd+N`, `Cmd+T`, `Shift+Cmd+4`, `Shift+Cmd+3`, Play/Pause, Volume Up, Volume Down, and Mute; the shipped log level is `debug`.
