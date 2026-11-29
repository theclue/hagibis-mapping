---
title: "Override Hub"
description: "High-level overview of the macOS daemon-agent system for safely remapping Hagibis UC-1102AG hub controls"
category: "root"
source_files:
  - "src/lib.rs"
  - "src/bin/hagibis-daemon.rs"
  - "src/bin/hagibis-agent.rs"
  - "src/daemon/mod.rs"
  - "src/agent/mod.rs"
  - "src/agent/rpc.rs"
  - "src/protocol.rs"
  - "gui/main.swift"
  - "gui/AgentClient.swift"
  - "gui/Onboarding.swift"
  - "Cargo.toml"
  - "Makefile.in"
  - "README.md"
created: "2026-06-25"
last_updated: "2026-09-02"
---

# Override Hub

Override Hub remaps the physical buttons, rotary knob, and Play/Pause control of a Hagibis UC-1102AG USB-C hub to keyboard shortcuts, media keys, and mouse gestures. Its active runtime is macOS: a minimal root daemon owns exclusive HID access, while a per-user agent performs identity checks, mapping, event injection, configuration, and client control. Windows code remains experimental and compile-tested, but the shipped Windows runtime is explicitly disabled.

## Key Features

- **Least-privilege process split** — The root `hagibis-daemon` owns only IOKit seizure and raw-report forwarding; the console user's `hagibis-agent` owns HID parsing, per-app dispatch, CGEvent/NSEvent injection, configuration, and logs.
- **Pure GUI and CLI clients** — The Swift GUI and Rust CLI/TUI connect to the agent's mode-`0600` Unix socket using JSON-RPC-style NDJSON protocol 1.0. They do not embed the engine, elevate, or call a `hagibis_*` C FFI API.
- **Strict daemon-agent channel** — The agent and daemon communicate through the Mach service `com.gabrielebaldassarre.override-hub.daemon` using strict XPC protocol 1.1. The daemon validates peer identity, message shape, console-user authority, and a compiled device allowlist.
- **Non-seizing discovery** — Discovery observes one exact pending selector only while the engine is stopped; it does not open an exclusive seize.
- **Explicit leased trust** — Discovery returns a short-lived, single-use lease bound to the client session and daemon generation. Pinning or blocking requires that lease in the same combined CLI invocation; pending devices are never trusted automatically.
- **Fail-safe release** — The daemon starts with no seize, requires a fresh accepted set from the current console agent, and releases immediately on an explicit stop, agent disconnect, or console-user change.
- **Per-application mappings** — The agent resolves TOML-defined defaults and foreground-application profiles before injecting actions.
- **Development-only packaging** — `make dist-dev` creates an ad-hoc-signed local app bundle and DMG. `make dist` intentionally fails until Developer ID signing, notarization, and production admission are implemented.

## Tech Stack

| Layer | Technology |
|---|---|
| Runtime | Rust 2024 edition |
| Privileged capture | macOS IOKit in a root LaunchDaemon |
| User-session processing | Rust LaunchAgent, CGEvent/NSEvent, AppKit session bootstrap |
| Daemon-agent IPC | Mach XPC, protocol 1.1 |
| GUI/CLI IPC | Unix domain socket, JSON-RPC-style NDJSON 1.0 |
| GUI | Swift, AppKit, Network, ServiceManagement |
| Configuration | TOML with serde/toml serialization |
| Build and packaging | Cargo, `configure`, GNU Make; ad-hoc development bundle only |

## System Overview

```mermaid
graph TD
    HUB["Hagibis hub<br/>USB HID"] --> DAEMON["hagibis-daemon<br/>root LaunchDaemon"]
    DAEMON -->|"raw reports · XPC 1.1"| AGENT["hagibis-agent<br/>console-user LaunchAgent"]
    AGENT --> ENGINE["TOFU gate · parser · mapping engine"]
    ENGINE --> OUTPUT["CGEvent / NSEvent injection"]
    GUI["Swift GUI"] <-->|"NDJSON 1.0"| AGENT
    CLI["CLI / TUI"] <-->|"NDJSON 1.0"| AGENT
    AGENT --> CONFIG["config.toml + hagibis.log"]
```

The [daemon-agent design](./components/daemon-agent.md) keeps exclusive device access in the smallest privileged process. The agent is the sole runtime and configuration owner; the [Swift GUI](./components/swift-gui.md) and [CLI](./modules/cli.md) are replaceable clients of its control protocol.

## Trust and Seize Lifecycle

1. The daemon boots without seizing any interface.
2. With the engine stopped, the CLI requests non-seizing discovery for an exact pending configuration entry.
3. A complete discovery result returns observed identities and an expiring lease token.
4. The user explicitly pins or blocks one identity using the same session and lease. There is no automatic trust path.
5. Only complete pinned identities become location- and product-constrained runtime selectors. The console agent sends this set to the daemon, which validates it before seizing.
6. `EngineStop`, agent loss, or a console-user transition clears readiness and releases the active seize immediately. Reconnection requires a fresh accepted seize set.

See the [IPC Protocol](./api/ipc-protocol.md) for NDJSON request, response, notification, discovery, and trust payloads.

## Project Structure

| Path | Responsibility |
|---|---|
| `src/bin/hagibis-daemon.rs` | macOS root daemon entry point; Windows and unsupported platforms exit without a runtime |
| `src/daemon/` | XPC server, admission and routing policy, discovery, IOKit seize lifecycle, raw-report forwarding |
| `src/bin/hagibis-agent.rs` | macOS per-user agent entry point; Windows and unsupported platforms exit without a runtime |
| `src/agent/` | XPC client, trust state, mapping pipeline, TCC checks, config/log ownership, client RPC server |
| `src/protocol.rs` | Shared NDJSON 1.0 frames, methods, events, validation, and bounded line transport |
| `src/config/`, `src/hid/`, `src/engine/` | Configuration model, HID parsing, and mapping dispatch used by the agent |
| `src/cli.rs`, `src/tui.rs` | Thin terminal client and status interface |
| `gui/` | Pure Swift/AppKit agent client, binding editor, status UI, and service/TCC onboarding |
| `build/launchd/` | LaunchAgent, production LaunchDaemon, and explicit unsigned-development daemon definitions |
| `Makefile.in` | Build, development bundle/install, and mutually exclusive daemon lifecycle targets |

## Platform and Release Status

macOS is the only active mapping runtime. The daemon and agent binaries contain deterministic Windows stubs that report the runtime as disabled/experimental and exit nonzero. Existing Windows backend code is not connected to a shipped runtime and must not be treated as functional device suppression or mapping support.

Distribution is also not release-ready. The available package path is for local development: it uses ad-hoc signatures and a separate daemon plist that explicitly allows the unsigned development agent. Production service registration and distribution remain deferred until stable Developer ID signing, hardened runtime validation, notarization, and the production peer-admission path are complete.

## Quick Links

- [Architecture](./architecture.md) — system boundaries and design decisions
- [Daemon + Agent Split](./components/daemon-agent.md) — privilege separation, XPC, trust, and release behavior
- [Swift GUI](./components/swift-gui.md) — pure AppKit client and onboarding
- [CLI Entry Point](./modules/cli.md) — terminal control and explicit discovery/trust workflow
- [Configuration](./config/config-toml.md) — device identities, mappings, profiles, and logging
- [IPC Protocol](./api/ipc-protocol.md) — NDJSON 1.0 and XPC 1.1 wire contracts
- [Getting Started](./getting-started.md) — development build and setup workflow
