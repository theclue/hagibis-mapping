---
title: "Configuration Security"
description: "Filesystem, IPC, validation, and transaction controls for the per-user agent configuration"
category: "concepts"
source_files:
  - "src/config/manager.rs"
  - "src/config/types.rs"
  - "src/agent/fs_security.rs"
  - "src/agent/rpc.rs"
  - "src/agent/tofu.rs"
  - "src/logging.rs"
  - "src/ffi.rs"
created: "2026-06-25"
last_updated: "2026-09-02"
---

# Configuration Security

## Threat Model

The [daemon-agent architecture](../components/daemon-agent.md) assigns the per-user control plane to an unprivileged agent. That agent owns the configuration, Unix socket, instance lock, logs, live configuration, and device-trust decisions. The security boundary is therefore the logged-in user's agent state, not a root configuration engine or an in-process GUI FFI API.

The controls defend against:

- another local user reading or replacing agent-owned files;
- symlink, special-file, and path-component substitution;
- stale-socket races and accidental concurrent agent instances;
- malformed, future-schema, overlapping, or unsafe configuration;
- unauthorized reuse of a discovery lease across RPC sessions or daemon generations;
- resource exhaustion through connections, requests, notifications, leases, or runtime bookkeeping;
- partial configuration writes and inconsistent trust commits.

The mode-`0600` socket authorizes processes running as its owning user. It does not attempt to isolate mutually hostile processes already executing under that same account.

## Filesystem Boundary

### Validated directory chain

`ensure_agent_dir` creates missing path components under `umask(0077)`, validates the existing parent chain with `validate_secure_directory`, and requires the final agent directory to be owned by the effective user and mode `0700`.

The parent-chain validator uses `symlink_metadata`, so it inspects components without following symlinks. Every component must be a directory, must be owned by the effective user or root, and must not be group- or world-writable. Root-owned sticky directories are accepted as trusted ancestors. Foreign-owned components, symlinks, non-directories, and unsafe modes fail closed.

### Config ownership, modes, and no-follow opens

The [config module](../modules/config.md) opens a Unix config for reading with `O_NOFOLLOW`. It then validates the opened descriptor and reads from that same descriptor. The target must be a regular file, must not be group- or world-writable, and must be owned by the effective user. When the effective user is root, the real UID is also accepted for the compatibility case represented in `is_safe_file`.

An unsafe file is not read or overwritten; `load_or_default` returns built-in defaults. Non-Unix builds retain the parse and atomic-write behavior but do not apply Unix ownership, mode, no-follow, or `flock` checks.

### Atomic config writes

`save` validates the typed configuration before serializing it. On Unix, `write_config_file` then:

1. creates a sibling temporary file with `O_NOFOLLOW | O_EXCL`;
2. writes, flushes, and `fsync`s the complete TOML;
3. applies mode `0600` through the open descriptor;
4. closes the descriptor and atomically renames the temporary file over the target;
5. removes the temporary file if any step fails.

Readers consequently observe either the old complete file or the new complete file, never an intermediate truncation. `O_EXCL` prevents reuse of an attacker-planted temporary path, while descriptor-based permission changes avoid a separate path race.

## Single-Instance and Socket Safety

The agent holds an independent `agent.lock` descriptor for its lifetime. The lock file is opened with `O_NOFOLLOW`, verified as an effective-user-owned regular file, forced to mode `0600`, and locked with non-blocking exclusive `flock`. A second agent fails immediately.

The [IPC socket](../api/ipc-protocol.md) is bound only after its parent directory chain is validated. After binding, the agent sets and verifies all of these properties:

- the path is a Unix socket;
- its owner is the effective user;
- its mode is exactly `0600`.

Startup first probes a pre-existing socket. A successful connection means a live listener and aborts the bind. If the probe fails, cleanup is inode-safe: the agent records the socket's device and inode, opens the parent directory with `O_DIRECTORY | O_NOFOLLOW`, rechecks the entry with `fstatat(..., AT_SYMLINK_NOFOLLOW)`, and calls `unlinkat` only if type, owner, mode, device, and inode still match. Shutdown uses the device and inode recorded immediately after this process bound the socket, so it cannot unlink a replacement.

## IPC Resource Limits

The RPC server limits work before allocating per-client session state. `ConnectionPermit` rejects connections above `MAX_RPC_CONNECTIONS`, and handshake, idle, and write timeouts prevent indefinitely stalled peers.

Each accepted connection has bounded channels:

- the shared outbound response/notification queue uses `RPC_OUTBOUND_QUEUE_CAPACITY`;
- the request-worker queue has capacity one;
- enqueue uses non-blocking `try_send`, so a full queue disconnects or rejects work rather than blocking the agent pipeline.

Session identifiers are nonzero 128-bit values minted from `/dev/urandom`. Allocation checks active-session uniqueness and retries at most eight times; unavailable randomness or repeated collision fails the connection. Discovery lease tokens use the same CSPRNG source and collision discipline.

TOFU state also has explicit memory bounds: runtime maps and global leases are capped at 1,024 entries, each session may own at most 64 leases, and lease maintenance scans at most 64 entries per pass. Available leases may be evicted oldest-first, but reserved or persisting transactions are not evicted to make room.

## Configuration and Migration Validation

Configuration arriving through `ConfigSave` is deserialized into the typed [configuration schema](../config/config-toml.md), migrated, checked for runtime-safe mappings, and only then persisted. The checks cover:

- schema versions newer than the current version are rejected;
- legacy entries receive a `pending` identity and old or incomplete trust values normalize to `pending`;
- explicit saves require the current schema version, valid vendor/product IDs, non-overlapping selectors, and complete pinned identities;
- keyboard bindings must parse;
- sleep, restart, and shutdown bindings require `allow_destructive = true`.

Load-time migration is idempotent and does not rewrite the source file. A migrated identity block reaches disk only through an explicit save. Parse or migration failure regenerates defaults; an unsafe file instead remains untouched and defaults are used only in memory.

## Session-Bound Trust Transaction

A discovery result creates a lease bound to its RPC session, daemon generation, config-entry index, exact selector, expiry, and observed identities. A pin or block request must present the lease token from that same session and identify one of those observations.

The persistence path is a stateful transaction:

1. `begin_reservation` verifies every binding and moves `Available` to `Reserved`.
2. The handler clones the current config, rechecks that the selector and trust state have not become stale, installs the observed pins, and validates the result.
3. `start_persistence` rechecks owner, cancellation, expiry, and state, then moves `Reserved` to `Persisting`.
4. The config is atomically saved and then swapped into live agent state.
5. `commit_reservation` consumes the exact persisting lease. Expiry or disconnect after the disk write begins cannot invalidate the already-linearized durable commit.

Before `Persisting`, disconnect, cancellation, expiry, validation failure, or stale state rolls back or removes the reservation. A failed disk save returns a still-valid transaction to `Available`; otherwise it discards it. Session disconnect also sends `CancelSession` to the engine and revokes that session's leases, preventing token transfer between clients.

## Logging Hardening

The [logging module](../modules/logging.md) creates log directories under `umask(0077)`, opens the active log with `O_NOFOLLOW`, obtains a non-blocking exclusive file lock, and sets mode `0600` through the descriptor. It strips control characters from categories and messages to prevent forged log lines. Rotation retains at most the current log and one old file and triggers at 10 MiB, bounding normal log storage growth.

## `real_home` Scope

`real_home` in `src/ffi.rs` is only a path-resolution helper. On macOS it returns nonempty `$HOME` for a non-root effective user. In a root-owned launch context, it resolves the `/dev/console` owner's home with `getpwuid_r`, using bounded buffer growth, then falls back to `$HOME` or `.`. It does not save configuration, expose a C ABI, authorize IPC clients, or implement an engine boundary.
