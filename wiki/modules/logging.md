---
title: "Logging"
description: "Secure single-writer file logging and bounded agent log streaming"
category: "modules"
source_files:
  - "src/logging.rs"
  - "src/agent/logs.rs"
  - "src/agent/mod.rs"
  - "src/agent/rpc.rs"
created: "2026-06-25"
last_updated: "2026-09-02"
---

# Logging

## Purpose

The logging subsystem writes level-filtered structured lines to `hagibis.log`. In the steady-state [daemon-agent architecture](../components/daemon-agent.md), the unprivileged agent owns this file and is its single writer. The agent also retains a bounded subset of its annotated lines for clients using the [IPC protocol](../api/ipc-protocol.md); lower-level subsystem traces written directly to the file are not copied into memory.

## Key Files

| File | Role |
|------|------|
| `src/logging.rs` | File initialization, security controls, rotation, formatting, sanitization, and logging macros |
| `src/agent/logs.rs` | Bounded in-memory ring and best-effort notification fan-out |
| `src/agent/mod.rs` | Agent ownership, initialization, and combined file/ring/push logging through `Shared::alog` |
| `src/agent/rpc.rs` | `LogTail` handling and per-client queue, writer, and connection lifecycle |

## Logging Flow

```mermaid
graph LR
    Agent["Agent Shared::alog"] --> File["hagibis.log"]
    Agent --> Ring["LogRing (500 lines)"]
    Agent --> Bus["PushBus"]
    Client["CLI or GUI"] -->|"LogTail"| RPC["Agent RPC"]
    Ring --> RPC
    Bus -->|"LogLine"| Queue["Bounded subscriber queue"]
    Queue --> Writer["Sole socket writer"]
    RPC --> Writer
    Writer --> Client
```

`Shared::alog` is the only path that duplicates an annotated agent message across the file, ring, and live `LogLine` stream. Calls made directly to `crate::logging` remain file-only.

## Public API

### Log levels and initialization

`LogLevel` orders `Error`, `Warn`, `Info`, and `Debug` from least to most verbose. `init(level, dir)` creates the directory, rotates an oversized log, opens and locks the current file, stores the process-global `LogState`, and records startup and rotation messages.

The level-specific functions are `error_log`, `warn_log`, `info_log`, and `debug`. The exported `log_error!`, `log_warn!`, `log_info!`, and `log_debug!` macros provide formatted calls; `debug_fmt` backs the debug macro.

### Agent logging

`Shared::alog(level, cat, msg)` writes through the file logger, appends the rendered `"category: message"` value to `LogRing`, and publishes an `Event::LogLine` notification:

```rust
pub fn alog(&self, level: LogLevel, cat: &str, msg: &str) {
    let (name, line) = logs::render(level, cat, msg);
    match level {
        LogLevel::Error => crate::logging::error_log(cat, msg),
        LogLevel::Warn => crate::logging::warn_log(cat, msg),
        LogLevel::Info => crate::logging::info_log(cat, msg),
        LogLevel::Debug => crate::logging::debug(cat, msg),
    }
    self.ring.push(name, line.clone());
    self.bus.publish(
        Event::LogLine,
        Some(serde_json::json!({"level": name, "line": line})),
    );
}
```

## Ownership and Concurrency

The agent initializes the same log path formerly used by the in-process CLI/GUI fallback. Its non-blocking exclusive file lock makes ownership explicit: if another process already holds `hagibis.log`, agent startup fails and launchd can retry. While running normally, the agent is therefore the sole process writing the log.

Within the process, `LOG_STATE: Mutex<Option<LogState>>` serializes level checks, formatting, writes, and flushes. The file handle retains the advisory lock for the lifetime of `LogState`. Replacing or dropping that state closes the handle and releases the lock.

## Filesystem Security

Logs may contain keystroke and state information, so Unix initialization applies controls consistent with [configuration security](../concepts/config-security.md):

1. `libc::umask(0o077)` surrounds `create_dir_all`, then the previous umask is restored. Newly created log directories and parents are owner-only (`0700`).
2. The file is opened in append/create mode with `O_NOFOLLOW`, rejecting a symlink at `hagibis.log`.
3. `libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB)` acquires the non-blocking exclusive advisory lock.
4. `fchmod(fd, 0o600)` restricts the file to owner read/write. Failure to tighten this mode is currently ignored.

The umask and locking calls use the `libc` crate. The module declares only `fchmod` locally for the final mode change; it does not implement locking or umask through inline C declarations. Windows uses standard append/create file opening without the Unix-only controls.

## Formatting and Sanitization

Each file line records elapsed time since initialization rather than wall-clock time:

```text
   0.000 [INFO ] logging: log started — level=Info
```

Before interpolation, `sanitize` replaces every Unicode control character in both category and message with a space. This includes carriage returns, newlines, and terminal escape characters, preventing a caller from forging additional records or injecting terminal controls.

The logger writes each complete line with `write_all` and immediately calls `flush`. I/O failures during line writing and flushing are deliberately ignored.

## Rotation and Storage Bounds

At initialization, a current file of at least `MAX_LOG_BYTES` (10 MiB) is renamed to `hagibis.log.old`; an existing archive is replaced where the platform permits, and a fresh current file is opened. The policy keeps at most the current file and one archive. Rotation occurs only during initialization, so a running current file can grow beyond 10 MiB until the next start.

Agent memory and outbound traffic are bounded independently:

- `LogRing` stores at most 500 `RingLine` entries in a `VecDeque`; pushing at capacity evicts the oldest line.
- Every RPC connection uses a `sync_channel` sized by `RPC_OUTBOUND_QUEUE_CAPACITY` for both responses and notifications.
- A separate capacity-one request queue prevents an unbounded request backlog per client.
- `MAX_RPC_CONNECTIONS` bounds simultaneous RPC sessions before per-client threads are created.

## LogTail and LogLine Streaming

`Method::LogTail { follow }` updates the subscriber's follow flag and returns a snapshot of the retained ring in oldest-to-newest order. Each returned string has the form `"[level] category: message"`, together with the effective `follow` value.

When `follow` is true, subsequent annotated agent lines arrive as `LogLine` notifications carrying separate `level` and `line` fields. When false, the bus keeps the subscriber but skips `LogLine` delivery. A call can toggle following for an existing connection.

Delivery is best-effort and non-blocking:

- If a following client's queue is full, that `LogLine` is dropped while the subscriber remains connected.
- If the queue is full for a non-log notification, the subscriber is removed.
- A disconnected queue also removes the subscriber.
- A response that cannot be enqueued because the queue is full or closed terminates the request worker rather than blocking the engine.

## RPC Lifecycle

Each accepted connection receives a bounded outbound queue and a `PushBus` subscription with log following initially disabled. A reader decodes NDJSON requests, a request worker handles them, and one writer thread is the only code that writes responses and notifications to the socket, preserving queue order.

The socket has handshake, idle, and write timeouts. A failed socket write marks the connection disconnected and revokes its TOFU session. EOF, read failure, or teardown unsubscribes the bus entry, revokes and cancels the session, closes the request and outbound channels, joins worker and writer threads, releases the session identifier, and finally releases the global connection permit.

## Dependencies

- Internal: [configuration security](../concepts/config-security.md), [daemon-agent architecture](../components/daemon-agent.md), and the [IPC protocol](../api/ipc-protocol.md).
- External: `libc` for Unix `umask`, `flock`, lock constants, and effective-user checks in socket setup; `serde_json` for notification payloads.
- Standard library: filesystem and Unix socket APIs, `Mutex`, atomics, bounded synchronous channels, threads, and `VecDeque`.
