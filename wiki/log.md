---
title: "Wiki Log"
description: "Append-only record of Override Hub wiki generation and update operations"
category: "root"
source_files: []
created: "2026-06-25"
last_updated: "2026-09-02"
---

# Wiki Log

## [2026-06-30] incremental-update | Security hardening wiki update — config directory locking, atomic write-rename, O_EXCL, umask patterns documented across cli/config/logging/ffi modules and config-security concept page

- Pages created: 0
- Pages updated: 5 (cli, config, logging, ffi, config-security)
- Pages deprecated: 0
- Depth: existing structure — no structural changes

## [2026-06-25] initial-generation | Initial wiki generation — 23 pages covering architecture, backend (macOS/Windows), engine, HID protocol, config, CLI/TUI, FFI, Swift GUI, and cross-cutting concepts

- Pages created: overview, architecture, getting-started, backend, backend-macos, backend-windows, config, config-combo, engine, engine-consumer, engine-keyboard, hid, cli, tui, logging, error, ffi, swift-gui, hid-protocol, anti-zombie, config-security, config-toml, external-dependencies
- Pages updated: 0
- Pages deprecated: 0
- Depth: 2 (root pages + subdirectories for modules, components, concepts, config, dependencies)
- Commit: 5e1fb4d

## [2026-09-02] incremental-update | Privilege-split wiki refresh; protocols, trust, discovery, and platform status corrected

- Pages created: 1 (`api/ipc-protocol.md`)
- Pages updated: 23 ordinary pages (including cross-reference-only updates)
- Pages deprecated: 1 (the obsolete FFI page was removed during the privilege-split refresh)
- Depth: medium
- Commit: bfb2853835e8c80ae71f99fe1c2f0bbecbbb2c53..e991fc4b818ae479e52c628500963e9f61230350
