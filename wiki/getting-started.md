---
title: "Getting Started"
description: "Build, installation, onboarding, and validation workflow for Override Hub"
category: "root"
source_files:
  - "README.md"
  - "Cargo.toml"
  - "configure"
  - "Makefile.in"
  - "build.rs"
  - "build/launchd/com.gabrielebaldassarre.override-hub.agent.plist"
  - "build/launchd/com.gabrielebaldassarre.override-hub.daemon.plist"
  - "build/launchd/com.gabrielebaldassarre.override-hub.daemon.dev.plist"
  - "gui/Onboarding.swift"
  - "scripts/build.ps1"
  - "scripts/test.ps1"
  - "scripts/coverage.ps1"
created: "2026-06-25"
last_updated: "2026-09-02"
---

# Getting Started

Override Hub remaps controls on the Hagibis UC-1102AG USB hub. On macOS, the current [architecture](./architecture.md) separates the privileged daemon, per-user agent, [Swift GUI](./components/swift-gui.md), and [CLI](./modules/cli.md); the GUI and CLI are clients of the agent rather than static-library hosts. The agent owns the [configuration](./config/config-toml.md), while platform work follows the [backend abstraction](./modules/backend.md). See the [overview](./overview.md) for the project scope.

## Prerequisites

| Dependency | Purpose |
|---|---|
| Rust toolchain with Cargo | Builds the edition-2024 crate and its three binaries |
| Xcode Command Line Tools | Provides `swiftc` and `clang` for macOS |
| `make` and a POSIX shell | Runs the generated build workflow |
| Administrator access on macOS | Manages the system LaunchDaemon and installs its log directory |
| `cargo-llvm-cov` | Optional coverage generation |

Run `./configure` before using Make targets. It finds Cargo, detects the operating system and architecture, selects debug or release paths, generates `Makefile`, and generates `gui/Info.plist` on macOS. `Cargo.toml` is committed and is not generated.

```bash
./configure
# Or select optimized Cargo builds for ordinary Make targets:
RELEASE=1 ./configure
```

If `swiftc` is absent, configuration succeeds with a warning, but the GUI cannot be built.

## Build and Install on macOS

### Build Targets

```bash
make build      # cargo build; includes CLI, agent, and daemon binaries
make            # Rust build plus the Swift GUI when swiftc is available
make gui        # pure Swift socket client; no Rust static-library linkage
make check      # cargo test
make test       # cargo test
make coverage   # writes lcov.info; excludes platform backend files
make help       # lists supported targets
```

The crate still exposes `lib`, `staticlib`, and `cdylib` outputs, but the current GUI does not consume the static library. It communicates with `hagibis-agent` over the agent socket described in the [IPC protocol](./api/ipc-protocol.md).

### Development App Bundle

`dist-dev` is the explicit local-development packaging target:

```bash
make dist-dev
```

It builds all release binaries with `cargo build --release --bins`, creates `gui/HagibisMapping.app`, places `hagibis-agent` and `hagibis-daemon` in `Contents/Helpers/`, embeds the agent and both daemon plists, applies ad-hoc hardened-runtime signatures, verifies the bundle signature, and creates a development DMG. This output is not a release artifact.

Install the bundle before launching it or registering services:

```bash
make install
open /Applications/HagibisMapping.app
```

On macOS, `make install` builds through `dist-dev`, boots out the development daemon if loaded, verifies that it is gone, and copies the app to `/Applications/HagibisMapping.app`. Onboarding refuses service registration when the GUI is run from any other location.

## Service Setup

The [daemon-agent design](./components/daemon-agent.md) keeps USB seizing in a root LaunchDaemon and mapping, configuration, trust decisions, event injection, and the control socket in an Aqua-session LaunchAgent.

### Normal Production Path

The normal plist uses the label and Mach service `com.gabrielebaldassarre.override-hub.daemon`. It is default-off and does not pass an unsigned-development flag. The installed GUI registers its bundled agent and daemon through `SMAppService`, after which macOS may require approval in **System Settings → General → Login Items**.

This path is deliberately fail-closed: an ad-hoc development build is not an acceptable substitute for the daemon's required Developer ID identity. Production registration therefore remains unavailable until release signing is implemented. For a future signed installation, the exact lifecycle targets are:

```bash
make daemon-bootstrap
make daemon-status
make daemon-bootout
```

### Unsigned Development Path

Use this path only for local unsigned development. The separate development plist has label `com.gabrielebaldassarre.override-hub.daemon.dev` and is the only plist that passes:

```text
--allow-unsigned-development-agent
```

Unsigned admission is restricted to the exact agent path inside `/Applications/HagibisMapping.app` and validates root-owned, non-writable path components without following symlinks. This is path-based development admission, not cryptographic identity validation. Never register the development plist with `SMAppService`.

```bash
# Build and install first.
make install

# Load the per-user agent as the logged-in user, never with sudo.
launchctl bootstrap gui/$UID /Applications/HagibisMapping.app/Contents/Library/LaunchAgents/com.gabrielebaldassarre.override-hub.agent.plist

# Load the development daemon as root.
sudo mkdir -p /var/log/override-hub
make daemon-bootstrap-dev
make daemon-status-dev
```

For a faster agent-only iteration loop, omit the LaunchAgent and run:

```bash
RUST_LOG=debug cargo run --bin hagibis-agent
```

Unload the development services with their exact labels:

```bash
launchctl bootout gui/$UID/com.gabrielebaldassarre.override-hub.agent
make daemon-bootout-dev
```

The normal and development daemon plists publish the same Mach service and must be mutually exclusive. Each bootstrap target first boots out the opposite label and refuses to continue if it remains loaded. Status and bootout targets also address the exact corresponding label; do not use the normal target to manage the development daemon.

## Onboarding and TCC

Launch the installed app and open its Setup window. The [Swift GUI](./components/swift-gui.md) performs two setup groups:

1. **Background services** — register the per-user agent and normal root daemon for the signed production path, then approve them in Login Items if requested. Registration is disabled unless the bundle path is exactly `/Applications/HagibisMapping.app`.
2. **TCC permissions** — grant **Accessibility** for event injection and **Input Monitoring** for event taps. The GUI asks the agent to trigger consent prompts and provides direct links to both Privacy & Security settings panes.

TCC belongs to the agent because it runs in the user's Aqua session and performs input injection. The daemon remains root-only and limited to IOKit seizing and raw-report forwarding.

## Device Discovery and Trust

The CLI is a thin client of the agent. Start or register the agent before running it; otherwise the CLI exits with an actionable error and status 2.

Stop the mapping engine, then discover an exact pending configuration entry without seizing it:

```bash
./target/debug/hagibis_hub_mapper discover --config-index N
```

The response includes observed identities and a session-bound, single-use lease. Perform discovery and the trust decision in the same CLI session:

```bash
./target/debug/hagibis_hub_mapper discover --config-index N --pin --identity-index M
./target/debug/hagibis_hub_mapper discover --config-index N --block --identity-index M
```

Pending and legacy observations are informational: they do not auto-pin, dispatch, or normally seize. Only complete pinned entries reach the location/product-constrained runtime path. A successful trust write reports `committed: true`; `apply_pending: true` means the saved runtime set could not yet be applied.

## Validation

Use these checks after setup:

```bash
make check
make daemon-status-dev   # unsigned development daemon only
launchctl print gui/$UID/com.gabrielebaldassarre.override-hub.agent
./target/debug/hagibis_hub_mapper discover --config-index N
```

For a signed production daemon, replace `daemon-status-dev` with `daemon-status`. Do not interpret compilation, launchd status, or discovery output as physical-device validation: capture, suppression, injection behavior, and the trust-constrained seize path still require validation on real hardware.

## Windows Build Checks

Windows currently provides compile and test coverage only. Install the Rust MSVC toolchain and Visual Studio Build Tools with the Desktop development with C++ workload, then run from PowerShell:

```powershell
.\scripts\build.ps1
.\scripts\build.ps1 -Release
.\scripts\test.ps1
.\scripts\test.ps1 -Filter foo
.\scripts\coverage.ps1
```

The scripts wrap `cargo build`, `cargo test`, and library-only `cargo llvm-cov`. Windows binaries deliberately report that the runtime is unsupported and exit nonzero; mapping and suppression are disabled. There is no active Windows agent/daemon transport, GUI, elevation workflow, or working mapping-runtime claim.

## Deferred Work

Release packaging is intentionally disabled: `make dist` exits with an error. Shipping requires Developer ID signing for every Mach-O, hardened runtime, daemon-compatible stable identity, DMG notarization and stapling, and the planned production code-signature admission checks. Production packaging/signing/notarization and physical hardware validation are deferred.

## Project Conventions

- `./configure` is a hand-written POSIX shell script, not generated by Autoconf.
- The Swift GUI and CLI communicate with the user agent; neither owns the mapping engine.
- Only the daemon runs as root. Never run the agent with `sudo`.
- Debug and release profiles use `panic = "unwind"` to preserve cleanup behavior.
- Runtime version precedence is `VERSION`, then an exact Git tag, then the Cargo package version; `configure` also uses the latest tag as a packaging fallback.
- `make clean` removes Cargo and GUI packaging artifacts; `make distclean` additionally removes generated `Makefile` and `gui/Info.plist`.
