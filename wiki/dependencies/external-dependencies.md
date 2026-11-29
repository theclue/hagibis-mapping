---
title: "External Dependencies"
description: "Rust crates, native platform links, and build targets used by Override Hub"
category: "dependencies"
source_files:
  - "Cargo.toml"
  - "Cargo.lock"
  - "build.rs"
  - "Makefile.in"
created: "2026-06-25"
last_updated: "2026-09-02"
---

# External Dependencies

`Cargo.toml` is the source of truth for Rust package metadata, dependencies, crate outputs, and helper binaries. The former `Cargo.toml.in` template has been removed; configuration no longer generates the Cargo manifest. `Cargo.lock` records the resolved dependency graph. See [Getting Started](../getting-started.md) for the developer build workflow and [Architecture](../architecture.md) for the resulting runtime layout.

## Runtime Dependencies

| Crate | Manifest version | Resolved version | Purpose |
|-------|------------------|------------------|---------|
| `serde` | `1` with `derive` | 1.0.228 | Derives serialization and deserialization for project data models. |
| `serde_json` | `1` | 1.0.150 | Encodes and decodes JSON, including the agent's client protocol. |
| `toml` | `0.8` | 0.8.23 | Parses and serializes TOML configuration. |
| `ctrlc` | `3` | 3.5.2 | Installs process shutdown handlers. |
| `libc` | `0.2` | 0.2.186 | Exposes Unix process, filesystem, locking, terminal, and other C APIs used by the Rust runtime. |
| `block2` | `0.6.2` | 0.6.2 | Supplies Objective-C block ABI types used by macOS XPC callbacks. |

The serialization stack is `serde` plus `serde_json` and `toml`. Its transitive dependencies, including derive-macro and parser crates, are pinned by `Cargo.lock` rather than declared directly.

## Build Dependencies

| Crate | Scope | Resolved version | Purpose |
|-------|-------|------------------|---------|
| `cc` | All targets; used on macOS | 1.2.64 | Compiles `src/backend/macos/nsevent_helper.m` as the native `nsevent_helper` archive. |
| `winresource` | `cfg(windows)` build dependency | 0.1.31 | Embeds an `asInvoker` UAC manifest and VERSIONINFO in Windows-targeted binaries. |

`build.rs` derives the Rust `APP_VERSION` in this order: non-empty `VERSION`, an exact Git tag with a leading `v` removed, then `CARGO_PKG_VERSION`. Windows resource compilation is selected using `CARGO_CFG_TARGET_OS`, so cross-target selection follows the Cargo target rather than the build-script host. Resource compilation failures produce a Cargo warning instead of failing the build.

## Native Platform Links

Platform backends use native operating-system APIs alongside the Rust crates. Their role in the wider backend abstraction is described on the [Backend](../modules/backend.md) page.

### macOS

On macOS, `build.rs` links these frameworks into Rust outputs:

| Framework | Build role |
|-----------|------------|
| `IOKit` | Native HID and device access used by the macOS backend. |
| `CoreGraphics` | Native event and graphics APIs. |
| `Foundation` | Foundation and Objective-C interoperability. |
| `AppKit` | Application-level macOS APIs. |

It also compiles the Objective-C NSEvent helper through `cc`. `block2` covers the Objective-C block ABI required by the XPC-facing Rust code. See [macOS Backend](../modules/backend-macos.md).

The Swift GUI is compiled separately with `swiftc` and links `Foundation`, `AppKit`, and `ServiceManagement`. It is now a pure socket client of `hagibis-agent`: it has no C shim and does **not** link the Rust static library. GUI operations travel through the documented [IPC protocol](../api/ipc-protocol.md).

### Windows

Windows FFI declares native links to `setupapi` and `hid`; the Rust toolchain supplies the normal `kernel32` and `user32` links. `winresource` adds executable metadata and an `asInvoker` manifest for Windows-targeted builds.

These dependencies allow the Windows internals to compile, but they do not indicate runtime support. The shipped Windows runtime is disabled: its mapping and suppression internals are not connected to an active agent/daemon runtime. See [Windows Backend](../modules/backend-windows.md).

## Crate Outputs and Build Targets

The library retains `lib`, `staticlib`, and `cdylib` crate types. The retained `staticlib` output is not part of the current Swift GUI build model.

`Cargo.toml` defines two explicit helper binaries:

| Binary | Role |
|--------|------|
| `hagibis-daemon` | Privileged macOS launchd system daemon. |
| `hagibis-agent` | Per-user macOS launchd agent and Unix-socket server. |

The generated Makefile exposes the following build paths:

- `build` runs Cargo with the configured flags.
- `gui` compiles the standalone Swift executable on macOS.
- `all` runs the Rust build and, when `swiftc` is available on macOS, the GUI build.
- `dist-dev` runs `cargo build --release --bins`, packages `hagibis-agent` and `hagibis-daemon` under `Contents/Helpers`, installs their launchd property lists, applies ad-hoc hardened-runtime signatures, and creates a development DMG.
- `dist` deliberately fails because release signing and notarization are deferred.
- `check` and `test` run the Cargo test suite; `coverage` runs library-only `cargo llvm-cov` and excludes platform backend files.

The release profiles explicitly retain panic unwinding because daemon and engine cleanup rely on unwind-based safety paths.
