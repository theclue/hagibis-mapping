---
title: "CLI Agent Client"
description: "NDJSON 1.0 terminal client, live status panel, and session-bound device discovery workflow"
category: "modules"
source_files:
  - "src/cli.rs"
  - "src/protocol.rs"
  - "src/lib.rs"
  - "src/tui.rs"
created: "2026-06-25"
last_updated: "2026-09-02"
---

# CLI Agent Client

## Purpose

The CLI is a thin NDJSON 1.0 client for the per-user agent. It sends control requests, receives responses and notifications, and renders agent-owned engine state. It does not construct a HID backend, run the dispatch engine, poll devices, or use the former GUI FFI bridge. The agent and privileged daemon retain those responsibilities; see [Daemon and Agent](../components/daemon-agent.md).

The library-level `run()` in `src/lib.rs` delegates directly to `cli::run()`.

## Key Files

| File | Role |
|------|------|
| `src/cli.rs` | Commands, argument parsing, socket sessions, state merging, reconnection, one-shot discovery, and the live panel |
| `src/protocol.rs` | Shared request, response, notification, identity, and NDJSON transport types |
| `src/lib.rs` | Exposes the crate-level `run()` entry point |
| `src/tui.rs` | Supplies cursor and color constants used by the CLI; its legacy HID-report `TuiState` is not instantiated by the agent client |

## Client Structure

```mermaid
graph LR
    CLI["CLI run()"] --> Session["Unix socket Session"]
    Session --> Agent["Per-user agent"]
    CLI --> State["UiState and pending requests"]
    Reader["Reader thread"] --> State
    State --> Panel["ANSI terminal panel"]
    CLI --> Protocol["NDJSON 1.0 protocol"]
    Protocol --> Agent
```

The current client transport is a Unix-domain socket. Non-Unix builds return an unsupported-transport error; the code makes no claim that an active Windows client transport exists.

## NDJSON 1.0 Session

Every request has a monotonically increasing session-local ID. `Session::send()` serializes the request as one JSON object, writes a newline, flushes the writer, and returns the ID. Responses contain exactly one of `result` or `error`; notifications carry an `event` and optional `payload`. Protocol framing and method shapes are described in [IPC Protocol](../api/ipc-protocol.md).

### Handshake

`open_session()` performs a synchronous, five-second-bounded setup before starting its reader thread:

1. Connect to the per-user agent socket.
2. Send `Hello { version: "1.0" }` as the first request.
3. Accept only an agent version with the same major number.
4. Send `LogTail { follow: true }` and merge the initial lines.
5. Clear the read timeout, split the connection into a writer transport and a blocking reader thread, then continue request IDs after the two handshake calls.

After connection, `refresh()` asynchronously requests `EngineStatus`, `ConfigGet`, and `TccStatus`. The panel also requests `EngineStatus` approximately once per second.

### Reader, writer, and state handling

- The writer owns request encoding and newline-delimited sends.
- The reader thread parses frames in arrival order and forwards them through a channel. EOF or a read failure produces one `Closed` message.
- A `HashMap<u64, Command>` records pending requests. A response ID selects the command-specific merge logic; unmatched responses are ignored.
- Notifications update engine state, recent device/TCC/config events, or the bounded log display independently of pending requests.
- `UiState` retains at most 12 log lines and six feed events while tracking the total log count.
- Agent RPC errors become a panel status message rather than terminating the interactive client.

Protocol lines are bounded to 64 KiB by `UnixLineTransport`. Blank lines are skipped. In the asynchronous reader, malformed frames are ignored; transport failure or EOF closes the session.

### Reconnection

An EOF or failed write drops the session, marks the UI disconnected, and clears pending IDs because IDs restart on a new session. The client reconnects with capped exponential delays beginning at 500 ms and reaching at most eight seconds. Each successful reconnect repeats `Hello` and `LogTail`, resets the backoff, preserves the last mapping and TCC display until refresh responses arrive, and issues the normal status/config/TCC refresh.

Failure to connect at initial startup is different: the CLI prints agent and LaunchAgent startup guidance and exits with code 2 instead of entering the reconnect loop.

## Interactive TUI

Running the binary without arguments opens the live panel. The panel reports the agent connection, engine and daemon state, known and blocked device counts, default mapping labels, TCC status, the latest log line, recent push events, and command acknowledgements.

| Key | Agent command |
|-----|---------------|
| `s` | `EngineStart` |
| `x` | `EngineStop` |
| `r` | `ConfigReload` |
| `c` | `ConfigGet` |
| `t` | `TccStatus` |
| `q` or Ctrl+C | Local quit; no RPC is sent |

The CLI uses non-canonical, no-echo terminal input when available, redraws with ANSI clear/home sequences, hides the cursor during operation, and restores terminal attributes and the cursor on exit. If raw mode cannot be enabled, the display and signal-based Ctrl+C path remain available. A closed stdout is treated as a clean exit.

## One-Shot Discovery and Trust

Discovery addresses an entry by its zero-based index in `device.seize` from `ConfigGet`. The selected entry must have `identity.trust = "pending"`; this is the Pending config index. The CLI reads its hexadecimal `vendor_id` and `product_id` plus numeric `usage_page` and `usage`, validates that all four selector components are nonzero, and then asks the agent to discover matching interfaces. Configuration loading and structure are covered in the [Config Module](./config.md) and [Configuration Reference](../config/config-toml.md).

Use the actual debug binary:

```bash
./target/debug/hagibis_hub_mapper discover --config-index N
./target/debug/hagibis_hub_mapper discover --config-index N --pin --identity-index M
./target/debug/hagibis_hub_mapper discover --config-index N --block --identity-index M
```

`--index` is accepted as an alias for `--config-index`. `--identity-index` is required with `--pin` or `--block` and rejected without either action.

### Ordering and lease scope

Each one-shot invocation opens one socket and performs this order:

1. `Hello` and major-version validation.
2. `ConfigGet`, Pending-entry lookup, and selector validation.
3. `EngineStatus`.
4. If the engine was `running` or `starting`, `EngineStop`; require `state = "stopped"` and `daemon.seize_active != true`.
5. `DeviceDiscover`.
6. For `--pin` or `--block`, select an identity and send `TrustPin` or `TrustBlock` with the discovery lease token on the same socket session.
7. If the engine was previously active and trust succeeded, send `EngineStart` and require `state = "running"`.

The pin/block forms deliberately perform discovery and trust in the same invocation. Although discover-only output includes the lease token, a later CLI invocation cannot reuse it: it opens another session and the CLI has no standalone token argument. Discover-only returns immediately after printing its result; if it stopped an active engine, it does not restart it. The trust forms restart only after a successful trust response.

### Identity and output

Before trust, the selected `DeviceIdentity` must have nonzero VID, PID, usage page, usage, and location; a nonempty bounded product; and a `device_id` equal to the uppercase eight-digit location form. The CLI then derives the canonical five-component trust identity:

```text
0xVVVV:0xPPPP:0xUUUU:0xUUUU:0xLLLLLLLL
```

The components are VID, PID, usage page, usage, and location, rendered as fixed-width lowercase hexadecimal. For example, source tests derive `0x0c76:0x1710:0x0001:0x0080:0x1234abcd`.

Discover-only writes one JSON object containing `status: "complete"`, `config_index`, `identities`, `lease_token`, and `expires_in_ms`. Trust success writes `status: "trusted"`, `action`, `config_index`, `identity_index`, and `engine_restarted`. The CLI consumes but does not print the protocol's `discovery_id`, nor does it expose trust-result fields in its final success object.

## Errors and Exit Behavior

One-shot commands print machine-readable JSON errors to stdout and use stage-specific exit codes:

| Code | Meaning |
|------|---------|
| `2` | Agent socket unavailable |
| `64` | Invalid command, options, Pending config index, selector, or identity selection |
| `65` | Discovery request or result failed |
| `66` | Pin/block trust request failed |
| `67` | Handshake, config/status, stop, or restart protocol failure |

Successful commands return normally. The interactive client exits cleanly on `q`, Ctrl+C, or terminal output loss. Other I/O failures propagate through the crate `Error` returned by `run()`.

## Usage

Build and startup instructions are in [Getting Started](../getting-started.md). With no arguments, `./target/debug/hagibis_hub_mapper` starts the panel; with `discover`, it runs the non-interactive workflow above.
