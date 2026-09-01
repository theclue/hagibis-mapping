---
title: "CLI Entry Point"
description: "Supported terminal client for agent status, explicit non-seizing discovery, and session-bound trust decisions"
category: "modules"
source_files:
  - "src/cli.rs"
created: "2026-06-25"
last_updated: "2026-09-02"
---

# CLI Entry Point

## Purpose

The CLI is a thin NDJSON 1.0 client of the per-user agent. The agent owns
configuration, the engine, the macOS daemon connection, and injection; the CLI
does not instantiate a backend or seize devices. It is the supported workflow
for explicit, non-seizing discovery and trust decisions.

## Key Files

| File | Role |
|------|------|
| `src/cli.rs` | Contains the public `run()` function and the private `running()` guard for Ctrl+C handling and the `config_dir()`/`log_dir()` path helpers |

## Public API

### `pub fn run() -> Result<(), Error>`

The sole public entry point. Called from the library root (`lib::run()`). It does not return until the user sends SIGINT (Ctrl+C). On success it returns `Ok(())`; on failure it returns a crate-level [`Error`](../modules/error.md).

### Private helpers

| Helper | Description |
|--------|-------------|
| `config_dir() -> Option<PathBuf>` | Resolves the platform-specific configuration directory. On macOS uses [`crate::ffi::real_home()`](../modules/ffi.md) (resolves the real user's home even when running as root) to build `~/Library/Application Support/override-hub`. On Windows uses `%APPDATA%/override-hub`. Other platforms return `None` (current directory fallback). |
| `log_dir() -> PathBuf` | Resolves the log directory. On macOS uses [`crate::ffi::real_home()`](../modules/ffi.md) to build `~/Library/Logs/override-hub`. On Windows uses `%LOCALAPPDATA%/override-hub/logs`. Other platforms return the current directory. |
| `running() -> bool` | Atomic flag guarded by a `Once`-installed Ctrl+C handler; returns `true` until SIGINT is received |

## Interactive lifecycle

The `run()` function follows a strict sequence of phases:

1. Connect to the agent socket and send `Hello` (NDJSON 1.0).
2. Request logs, status, and config snapshots for the TUI.
3. Reconnect with backoff and repeat the handshake after EOF.
4. Send `EngineStart`/`EngineStop` only as agent commands; the CLI never owns
   the seize lifecycle directly.

## Explicit discovery workflow

Discovery requires the engine to be stopped and an exact pending config entry.
It observes matching interfaces without seizing them:

```bash
./target/debug/hagibis_hub_mapper discover --config-index N
```

The complete result includes `status`, `discovery_id`, `lease_token`,
`expires_in_ms`, and nonempty identities. On the same socket session, choose
one identity and commit the decision in one command:

```bash
./target/debug/hagibis_hub_mapper discover --config-index N --pin --identity-index M
./target/debug/hagibis_hub_mapper discover --config-index N --block --identity-index M
```

The lease token is single-use, session-bound, daemon-generation-bound, and
TTL-bound. Reconnect, rediscovery, or expiry requires a new token. Trust
success returns `committed: true`; `apply_pending: true` means the durable
config commit succeeded but runtime reconciliation is pending. Only complete
Pinned entries are eligible for runtime seize.

## Main Loop

The core loop runs while `running()` returns `true`:

```
loop (at ~50 ms intervals):
  resolve focused app from FocusQuery
  lock config → resolve active ConfigKeyMapper mapping
  update TUI labels (button mappings, knob mappings, focused app name)
  call seize_backend.run_once(50)
  match report:
    Some(report):
      update TUI state from report
      lock config → call dispatcher.dispatch(report, config, app_id, injector)
      log dispatch errors as warnings
    None: (no event this poll cycle)
  write TUI render to stdout
  flush stdout
```

The poll interval is 50 ms, yielding approximately 20 iterations per second. Each iteration re-resolves the focused application and re-reads the configuration, so mapping changes take effect without a restart.

## Ctrl+C Handler

The `running()` function installs a Ctrl+C handler exactly once via `std::sync::Once`:

```rust
static FLAG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static ONCE: std::sync::Once = std::sync::Once::new();
ONCE.call_once(|| {
    if let Err(e) =
        ctrlc::set_handler(|| FLAG.store(false, std::sync::atomic::Ordering::Relaxed))
    {
        log_warn!("cli", "could not install Ctrl+C handler: {} (use kill to stop)", e);
    }
});
FLAG.load(std::sync::atomic::Ordering::Relaxed)
```

Key properties:

- The handler is registered only on the first call to `running()`; subsequent calls are no-ops.
- The `FLAG` atomic bool is set to `false` on SIGINT; the main loop exits on the next poll cycle.
- If the handler cannot be installed (e.g., non-interactive terminal), a warning is logged and the process must be stopped via `kill`/SIGTERM.
- The [`IOKitManager`'s `Drop` implementation](../concepts/anti-zombie.md) still releases the device on abnormal exit, so a missing Ctrl+C handler is non-fatal.

## Backend Instantiation

Backend objects are created via `#[cfg]` conditional compilation, guaranteeing that only the current platform's types are compiled:

### macOS

```rust
#[cfg(target_os = "macos")]
let (mut seize_backend, injector, focus_query) = {
    use crate::backend::macos;
    (macos::IOKitManager::new(), macos::CGEventInjector::new(), macos::NSWorkspaceFocus::new())
};
```

- `IOKitManager` is not instantiated by this client; the root daemon seizes
  only complete Pinned entries after the agent sends `seize_set`.
- `CGEventInjector` — injects input events via Core Graphics.
- `NSWorkspaceFocus` — queries the currently focused application via NSWorkspace.

### Windows

```rust
#[cfg(target_os = "windows")]
let (mut seize_backend, injector, focus_query) = {
    use crate::backend::windows;
    (windows::WinHIDManager::new(), windows::SendInputInjector::new(), windows::Win32Focus::new())
};
```

- Windows runtime is disabled/experimental; the shipped agent/daemon stubs do
  not provide mapping. A future pinned container/interface integration and
  runtime owner are required before enabling it.
- `SendInputInjector` — injects input events via `SendInput`.
- `Win32Focus` — queries the focused window via the Win32 API.

### Other platforms

Unsupported platforms do not compile; there is no fallback implementation.

## Dependencies

```
cli → backend     (HIDBackend trait, FocusQuery trait, platform-specific structs)
cli → config      (manager::load_or_default, resolved config)
cli → engine      (ConfigKeyMapper, Dispatcher)
cli → tui         (TuiState, HIDE/SHOW escape codes)
cli → logging     (init, LogLevel, log_info/log_debug/log_warn macros)
cli → error       (Error type)
```

- **Internal**: backend (`crate::backend`), config (`crate::config`), engine (`crate::engine`), tui (`crate::tui`), logging (`crate::logging`), error (`crate::error`)
- **External**: `ctrlc` (signal handler installation), `std::sync::atomic` (AtomicBool for shutdown flag), `std::sync::{Arc, Mutex, Once}` (shared config and one-shot initialisation)

## Usage Example

The CLI entry point is invoked from the library root:

```rust
// in lib.rs (conceptual)
pub fn run() -> Result<(), crate::error::Error> {
    cli::run()
}
```

With no arguments the binary runs the interactive client. The `discover`
subcommand is the explicit one-shot trust workflow.
