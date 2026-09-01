# Hagibis Mapping

Cross-platform application that remaps Hagibis UC-1102AG USB hub buttons
to arbitrary keyboard shortcuts, media keys, and mouse gestures.

## Features

- **Seize & remap** the hub's physical controls (2 buttons, rotary knob, Play/Pause)
- **macOS GUI** — menu-bar app with live monitor overlay and editor; Pending is informational only
- **CLI + TUI** — thin terminal client of the agent, for remote monitoring (and because it's nice!)
- **Per-app profiles** — different mappings for different foreground applications

## Architecture (macOS)

Four cooperating processes — nobody is root except the one piece that must be:

| Process | Runs as | Responsibility |
|---|---|---|
| `hagibis-daemon` | root (LaunchDaemon, system domain) | Exclusive **IOKit seize** of the hub; forwards raw HID reports verbatim over the Mach XPC service `com.gabrielebaldassarre.override-hub.daemon`. Refuses to seize anything outside its compiled allowlist and never holds the interfaces before the per-user agent asks (first-use-seize gate). |
| `hagibis-agent` | console user (LaunchAgent, Aqua session) | Receives `raw_report` frames, runs the **TOFU** device-identity gate, parses/dispatches HID, injects via CGEvent/NSEvent (media keys). Owns the config, the log file, and the control socket `~/Library/Application Support/override-hub/agent.sock` (0600, JSON-RPC NDJSON — see [docs/protocol.md](docs/protocol.md)). |
| `HagibisMapping` (Swift GUI) | console user | Pure socket client: menus, live monitor, binding editor, and the first-run **onboarding** (service registration + TCC approvals). No engine, no elevation, no IOKit. |
| `hagibis_hub_mapper` (CLI/TUI) | console user | Same socket, terminal side: status panel, start/stop/reload, trust list. |

Why split: `kIOHIDOptionsTypeSeizeDevice` needs root, but a root process loses
WindowServer/TCC access needed for injection and prompts. The daemon keeps root
to the smallest possible job; everything session-bound runs as the user.

## Onboarding (first launch on macOS)

The GUI Setup window walks you through it:

1. **Install first, then register services** — run `make daemon-bootout-dev`
   before normal registration, and verify with `make daemon-status-dev` only
   if needed (it must report no loaded service). Then run `make install` so the app
   is copied to `/Applications/HagibisMapping.app`, then launch that installed
   app. The "Register" buttons call `SMAppService` for the
   bundled LaunchAgent (`Contents/Library/LaunchAgents/…`) and LaunchDaemon
   (`Contents/Library/LaunchDaemons/…`). Registration is refused when the GUI
   is launched from `gui/`, a build directory, or a mounted DMG. Then **approve** both in
   System Settings → Login Items.
2. **Grant TCC permissions** to the *agent* (it is the one injecting):
   Accessibility (key injection) and Input Monitoring. Use "Prompt…" /
   "Settings…" deep-links in the window.
3. **Discover and trust the hub explicitly** — Pending and Legacy observations
   never autopin, dispatch, or normally seize. The supported workflow is the
   CLI discovery command below; the GUI displays Pending informationally but
   does not trust or block devices.

   > **Signature gate:** SMAppService registration of a *daemon* requires a
   > **Developer ID** signature (+ notarization for distribution). Ad-hoc/dev
   > builds cannot use the Register buttons — fall back to the manual development
   > flow below. Never use the normal default-off production plist for unsigned
   > agent admission; production signing remains deferred.

## Developer fallback (unsigned builds)

Load the services manually with the exclusive Make targets below, or run the
agent in the foreground (no launchd at all) while iterating — the GUI/CLI
connect to the same socket either way. The normal and development daemons
share one Mach service and **must never be loaded simultaneously**. Each
bootstrap first boots out the other exact label and then verifies that it is
gone; bootstrap refuses to continue if the other label remains loaded.
Unsigned agent admission uses only
`com.gabrielebaldassarre.override-hub.daemon.dev.plist`, whose
`com.gabrielebaldassarre.override-hub.daemon.dev` label enables the explicit
development flag. The normal default-off production plist is not a fallback.

```bash
# Build and install the development bundle first:
make install

# Agent (per-user — run as YOU, not via sudo):
launchctl bootstrap gui/$UID /Applications/HagibisMapping.app/Contents/Library/LaunchAgents/com.gabrielebaldassarre.override-hub.agent.plist

# Daemon (root, development fallback only; never use SMAppService):
sudo mkdir -p /var/log/override-hub
make daemon-bootstrap-dev

# Development daemon status / unload (exact development label):
make daemon-status-dev
make daemon-bootout-dev

# Foreground agent (fastest dev loop — skip the LaunchAgent entirely):
RUST_LOG=debug cargo run --bin hagibis-agent
```

Unload the agent with `launchctl bootout gui/$UID/com.gabrielebaldassarre.override-hub.agent`.
For the daemon use `make daemon-bootout-dev`; do not use the normal label.

For a signed production registration, use `make install` first and then
`make daemon-bootstrap` / `make daemon-status` / `make daemon-bootout`.
Installation boots out and verifies the development label before copying the
bundle. The unsigned development admission remains explicit and production
signed admission is deferred.

## Quick build (macOS)

(pre-compiled packages for both macOS and Windows will follow)

```bash
./configure
make install          # builds the dev bundle, then copies it to /Applications
open /Applications/HagibisMapping.app
```

`make dist-dev` builds `hagibis-agent` / `hagibis-daemon` with
`cargo build --release --bins`, drops them in `Contents/Helpers/` together
with the two plists, and ad-hoc-signs everything (see the signature gate
above before expecting onboarding to work on your Mac — or use the fallback).

Unsigned development admission is default-off and requires the exact compiled
agent path plus the explicit development plist flag. It validates root-owned,
non-writable path components without following symlinks. This is path-based
development identity, not cryptographic signing; production SecCode/Developer
ID validation remains deferred.

## CLI / TUI

```bash
make build
./target/debug/hagibis_hub_mapper   # TUI client of the agent
```

The CLI no longer runs an engine in-process: it talks to the agent socket.
If the agent is not up you get an actionable error (exit code 2). Run with
logging:

```bash
RUST_LOG=debug ./target/debug/hagibis_hub_mapper
```

### Explicit discovery and trust

Stop the engine, then discover one exact pending config entry without seizing:

```bash
./target/debug/hagibis_hub_mapper discover --config-index N
```

The response contains observed identities, a session-bound single-use
`lease_token`, and `expires_in_ms`. Pin or block one identity on the same
session (the command performs discovery and the trust decision together):

```bash
./target/debug/hagibis_hub_mapper discover --config-index N --pin --identity-index M
./target/debug/hagibis_hub_mapper discover --config-index N --block --identity-index M
```

The lease is bound to the socket session and daemon generation, expires at its
TTL, and is consumed once. Reconnects, daemon generations, or a new discovery
require a fresh token. A successful response reports `committed: true`; a
temporary inability to apply the new runtime set reports `apply_pending: true`.
Only complete `Pinned` entries are sent to the runtime's location/product-
constrained seize path. Physical hardware validation remains deferred.

## Configuration

The agent owns `~/Library/Application Support/override-hub/config.toml`
(it is the only config writer). The file is generated automatically on first
run. Edit it directly, or use the GUI editor (click any pill in the Show
Monitor window).

```toml
[default.button_top_left]
type = "Keyboard"
binding = "Shift+Cmd+N"
label = "New Window"

[default.knob_cw]
type = "MediaKey"
key_type = 0   # Vol+

[[profiles]]
app_id = "com.apple.Terminal"
app_name = "Terminal"

[profiles.mappings]
button_top_left = { type = "Keyboard", binding = "Cmd+N" }
```

It's safe to edit the configuration file directly if you feel comfortable with Toml syntax.
Just follow the instructions on the file.

## Building from source

Dependencies: Rust toolchain, Xcode Command Line Tools (macOS), GNU autotools.

```bash
./configure
make          # Rust crate only
make gui      # macOS GUI (requires swiftc)
make dist-dev # development-only ad-hoc .app bundle + DMG
```

`make dist` is intentionally unavailable at this development checkpoint. It
does not delete quarantine attributes or reset TCC permissions. If those
resets are needed while debugging, run the macOS tools explicitly.

All available targets

```bash
make help
```

## Windows runtime status

Windows support is **disabled/experimental at this checkpoint**. The Windows
backend remains compile-tested code, but no shipped agent or daemon drives it:
both Windows binaries start, print a deterministic unsupported message, and
exit nonzero. Windows mapping and suppression must not be treated as working
or release-ready.

The generic Windows `HIDBackend::seize` path is fail-closed and always rejects
activation. The internal future-only path requires an explicitly pinned
container and interface identity; it is unreachable from the shipped runtime.
No coarse VID/PID-only suppression is supported. A future implementation must
first provide safe pinned container/interface integration, a runtime owner and
transport, then validate capture and suppression on real hardware.

## Build su Windows

Prerequisiti minimi:

- **Rust toolchain** con target MSVC: installa via [rustup](https://rustup.rs)
  e seleziona il toolchain `stable-x86_64-pc-windows-msvc`.
- **Visual Studio Build Tools** (o Visual Studio) con il workload
  "Sviluppo desktop in C++" — serve il linker MSVC (`link.exe`) e gli
  header Windows SDK.

Comandi (da PowerShell, nella root del progetto):

```powershell
.\scripts\build.ps1            # cargo build (debug)
.\scripts\build.ps1 -Release   # cargo build --release
.\scripts\test.ps1             # cargo test --lib
.\scripts\test.ps1 -Filter foo # test che matchano "foo"
.\scripts\coverage.ps1         # cargo llvm-cov --lib --lcov
```

`cargo check`/`cargo test` keep the Windows backend and future identity tests
meaningful, but passing compilation is not a runtime feature claim. The
Windows agent/daemon stubs deliberately do not provide mapping; the named-pipe
transport, native runtime owner, and GUI are future work.

Future Windows integration must first add config container/interface identity,
define the runtime owner, wire only the exact pinned-identity path, and verify
the behavior on real hub hardware before enabling any shipped entry point.

## Deferred release requirements (macOS)

To ship a signed build:

- Sign every Mach-O (GUI + `hagibis-agent` + `hagibis-daemon`) with a
  **Developer ID Application** certificate, hardened runtime on;
  **notarize + staple** the DMG.
- The app-bundle copy of the LaunchDaemon (`Contents/Library/LaunchDaemons/`)
  is registered via `SMAppService` — that API (and third-party daemons in
  general) only accepts Developer ID binaries; the same daemon must keep a
  stable designated requirement, or root-owned TCC/registration breaks across
  updates.
- With Developer ID in place, also enable the planned same-uid `SecCode`
  check in the daemon XPC admission (currently: uid floor + single-slot-per-uid).

## License

MIT — see [LICENSE](LICENSE).
