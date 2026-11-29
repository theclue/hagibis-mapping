use std::io::Read;
use std::path::Path;

/// Validate every existing component of a config directory without following symlinks.
/// System-owned, non-writable ancestors are trusted; user-controlled components must
/// belong to the effective user and never be group/world writable.
#[cfg(unix)]
pub fn validate_secure_directory(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let uid = unsafe { libc::geteuid() } as u32;
    let mut current = std::path::PathBuf::new();
    for component in path.components() {
        current.push(component);
        let meta = std::fs::symlink_metadata(&current)?;
        let trusted_sticky_root = meta.uid() == 0 && meta.mode() & 0o1000 != 0;
        let system_tmp_alias = meta.uid() == 0
            && meta.mode() & 0o022 == 0
            && (current == Path::new("/tmp") || current == Path::new("/var"));
        if !meta.is_dir()
            || (meta.file_type().is_symlink() && !system_tmp_alias)
            || (meta.mode() & 0o022 != 0 && !trusted_sticky_root)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "config directory tree is unsafe",
            ));
        }
        if meta.uid() != uid && meta.uid() != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "config directory has foreign owner",
            ));
        }
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn validate_secure_directory(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

use crate::error::Error;

use super::defaults;
use super::types::{Config, migrate};

/// Reject a config file that is writable by group or others.
///
/// SECURITY: the engine runs with elevated privileges and injects the key
/// combinations defined in this file. A world- or group-writable config would
/// let an unprivileged local attacker inject arbitrary keystrokes (effectively
/// arbitrary commands) into the privileged session. We refuse such files.
///
/// The check runs on an already-open file descriptor (fstat), and the caller
/// reads from that SAME descriptor — so there is no time-of-check/time-of-use
/// window in which the path could be swapped (e.g. via a symlink) between the
/// permission check and the read.
#[cfg(unix)]
fn is_safe_file(file: &std::fs::File) -> bool {
    use std::os::unix::fs::MetadataExt;
    match file.metadata() {
        Ok(meta) => {
            // Must be a regular file — a device, fifo, socket or directory
            // at the config path is never acceptable.
            if !meta.is_file() {
                return false;
            }
            // Reject if group-writable (0o020) or world-writable (0o002)
            if meta.mode() & 0o022 != 0 {
                return false;
            }
            // If we can determine the current uid, the file must be owned
            // by us — a config owned by another user is suspicious.
            // Exception: when running as root (e.g. via sudo), also accept a
            // file owned by the invoking (real) user — the privileged engine
            // is commonly launched with sudo while the config lives in the
            // console user's home directory.
            let euid = unsafe { libc::geteuid() };
            let uid = meta.uid();
            if uid != euid && !(euid == 0 && uid == unsafe { libc::getuid() }) {
                return false;
            }
            true
        }
        // Can't stat the open fd — be conservative and refuse.
        Err(_) => false,
    }
}

#[cfg(not(unix))]
fn is_safe_file(_file: &std::fs::File) -> bool {
    true
}

/// Acquire an advisory exclusive lock on the config directory.
///
/// The lock file descriptor is held for the duration of the config operation
/// (load or save). If the lock cannot be acquired, another instance is
/// presumed active — callers SHOULD use built-in defaults and refuse to
/// read/write the config file.
///
/// On Windows the lock is a per-directory named mutex (see the `#[cfg(windows)]`
/// variant below) — `File::open` on a directory fails there, so the unix
/// flock cannot be used directly.
#[cfg(unix)]
fn lock_config_dir(path: &Path) -> Result<std::fs::File, std::io::Error> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let dir_file = std::fs::File::open(dir)?;
    use std::os::fd::AsRawFd;
    let fd = dir_file.as_raw_fd();
    if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(dir_file)
}

/// RAII guard for the Windows config-directory lock: a named mutex in the
/// `Local\` namespace keyed by the config directory (FNV-1a of the path),
/// mirroring the unix flock on the directory fd. Opening a directory with
/// `read(true)` fails on Windows, so the lock must not go through
/// `OpenOptions`.
#[cfg(windows)]
struct DirLock {
    handle: crate::backend::windows::ffi::HANDLE,
}

#[cfg(windows)]
impl Drop for DirLock {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { crate::backend::windows::ffi::CloseHandle(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

/// Windows: per-directory named mutex — `ERROR_ALREADY_EXISTS` means another
/// instance holds the lock for this config directory.
#[cfg(windows)]
fn lock_config_dir(path: &Path) -> Result<DirLock, std::io::Error> {
    use crate::backend::windows::ffi;
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut h = 0xcbf29ce484222325u64;
    for &b in dir.to_string_lossy().as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    let name: Vec<u16> = format!("Local\\hagibis-override-hub-config-{:016x}\0", h)
        .encode_utf16()
        .collect();
    let handle = unsafe { ffi::CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr()) };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    if unsafe { ffi::GetLastError() } == ffi::ERROR_ALREADY_EXISTS {
        unsafe { ffi::CloseHandle(handle) };
        return Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            "another agent instance holds the lock",
        ));
    }
    Ok(DirLock { handle })
}

/// Open the config file for reading.
///
/// On unix this uses O_NOFOLLOW (same as the write path) so a symlink at the
/// config path cannot redirect the read to an arbitrary file.
#[cfg(unix)]
fn open_config_read(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

#[cfg(not(unix))]
fn open_config_read(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(path)
}

/// Parse the built-in default config. The TOML is a compile-time constant, so
/// this cannot fail in practice; the fallback is defensive only (no panic on
/// runtime paths).
fn default_config() -> Config {
    toml::from_str::<Config>(&defaults::default_config_toml()).unwrap_or_default()
}

/// Load config from `path`.  If the file doesn't exist, write the
/// documented defaults (with inline comments) and return them.
pub fn load_or_default(path: &Path) -> Config {
    // Try to acquire the config directory lock. If another instance holds it,
    // use built-in defaults without touching the config file at all.
    let _lock = match lock_config_dir(path) {
        Ok(l) => Some(l),
        Err(_) => {
            eprintln!("another override-hub instance is running — using built-in defaults");
            crate::logging::warn_log(
                "config",
                "directory lock held by another instance, using defaults",
            );
            return default_config();
        }
    };

    // Open ONCE; check permissions and read from the same descriptor.
    match open_config_read(path) {
        Ok(mut file) => {
            if !is_safe_file(&file) {
                eprintln!(
                    "SECURITY: config file {} is group/world-writable — refusing to load it. \
                     Run: chmod 600 {}",
                    path.display(),
                    path.display()
                );
                crate::logging::error_log("config", "refusing group/world-writable config");
                // Fall back to built-in defaults WITHOUT reading the untrusted
                // file and WITHOUT overwriting it.
                return default_config();
            }

            let mut content = String::new();
            match file.read_to_string(&mut content) {
                Ok(_) => match toml::from_str::<Config>(&content) {
                    // Up-schema legacy configs (identity blocks etc.) on read;
                    // the file on disk is left untouched until an explicit save.
                    Ok(cfg) => match migrate(cfg) {
                        Ok(cfg) => return cfg,
                        Err(e) => eprintln!("config migration error ({}), regenerating", e),
                    },
                    Err(e) => eprintln!("config parse error ({}), regenerating", e),
                },
                Err(e) => eprintln!("config read error ({}), regenerating", e),
            }
            // The existing file could not be used: preserve it as a .bak before
            // the defaults below overwrite the path.
            backup_existing_config(path, &file);
            // fall through to regenerate defaults below
        }
        // Missing or unreadable — generate defaults below.
        Err(_) => { /* generate below */ }
    }

    // Write the raw default TOML (with comments/docs) to disk.
    // Open with O_NOFOLLOW so a symlink at the config path cannot redirect the
    // write to an arbitrary file — the root-privileged engine must not be
    // tricked into overwriting system files via a symlink swap.
    let raw = defaults::default_config_toml();
    if let Err(e) = write_config_file(path, &raw) {
        // Silently skip — we already have the parsed defaults in memory; the
        // file just remains absent until the user creates it manually.
        eprintln!(
            "failed to write default config ({}), using built-in defaults",
            e
        );
    } else {
        eprintln!("default config written to {}", path.display());
    }

    default_config()
}

/// Preserve an unreadable/invalid config file as `<file>.bak` next to it.
///
/// The rename only happens when the path still refers to the very file we
/// opened and validated (dev/ino comparison against the open fd), closing
/// the swap window between `open_config_read` and the rename; `rename(2)`
/// itself operates on the directory entry, so a symlink at `path` is renamed
/// as a link, never followed. Failures are non-fatal — the caller proceeds to
/// write defaults regardless.
#[cfg(unix)]
fn backup_existing_config(path: &Path, file: &std::fs::File) {
    use std::os::unix::fs::MetadataExt;
    let (Ok(fd_meta), Ok(path_meta)) = (file.metadata(), std::fs::symlink_metadata(path)) else {
        return;
    };
    if fd_meta.dev() != path_meta.dev() || fd_meta.ino() != path_meta.ino() {
        return;
    }
    let bak = path.with_extension("toml.bak");
    if let Err(e) = std::fs::rename(path, &bak) {
        eprintln!(
            "failed to back up invalid config to {} ({}), overwriting anyway",
            bak.display(),
            e
        );
    } else {
        eprintln!("previous config saved to {}", bak.display());
    }
}

#[cfg(not(unix))]
fn backup_existing_config(path: &Path, _file: &std::fs::File) {
    let bak = path.with_extension("toml.bak");
    if path.exists() {
        if let Err(e) = std::fs::rename(path, &bak) {
            eprintln!(
                "failed to back up invalid config to {} ({}), overwriting anyway",
                bak.display(),
                e
            );
        }
    }
}

/// Write `config` to `path` as TOML (used by GUI/config reload).
pub fn save(config: &Config, path: &Path) -> Result<(), Error> {
    config.validate().map_err(Error::Config)?;
    let _lock = lock_config_dir(path).map_err(|e| {
        Error::Io(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            format!("another override-hub instance is running: {}", e),
        ))
    })?;
    let toml_str = toml::to_string_pretty(config).map_err(|e| Error::Config(e.to_string()))?;
    // `write_config_file` opens with O_NOFOLLOW on unix — symlink-safe.
    write_config_file(path, &toml_str).map_err(Error::Io)?;
    Ok(())
}

/// Write `content` to `path` using an atomic write-rename pattern:
/// 1. Write to a temporary file next to `path`
/// 2. fsync + fchmod the temp file
/// 3. Atomically rename the temp file over `path`
///
/// On unix the temp file is opened with O_NOFOLLOW | O_EXCL so a symlink at
/// the temp path cannot redirect the write. The file gets 0o600 permissions
/// via fchmod on the open fd (avoids a separate path-based TOCTOU).
#[cfg(unix)]
fn write_config_file(path: &Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_path = path.with_extension(format!("toml.{:x}.tmp", nanos));

    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_EXCL)
            .open(&tmp_path)?;

        file.write_all(content.as_bytes())?;
        file.flush()?;
        file.sync_all()?;

        // fchmod on the open fd — no path-based TOCTOU.
        let fd = file.as_raw_fd();
        if unsafe { libc::fchmod(fd, 0o600) } == -1 {
            return Err(std::io::Error::last_os_error());
        }
        drop(file);

        std::fs::rename(&tmp_path, path)
    })();

    if result.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    result
}

#[cfg(not(unix))]
fn write_config_file(path: &Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_path = path.with_extension(format!("toml.{:x}.tmp", nanos));

    let result = (|| {
        let mut file = std::fs::File::create(&tmp_path)?;
        file.write_all(content.as_bytes())?;
        file.flush()?;
        file.sync_all()?;
        std::fs::rename(&tmp_path, path)
    })();

    if result.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn load_or_default_creates_file() {
        let dir = std::env::temp_dir().join("override-hub-test-load");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let config = load_or_default(&path);
        // It parsed the built-in defaults
        assert!(!config.default.button_top_left.is_none());
        // File was created
        assert!(path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = std::env::temp_dir().join("override-hub-test-save");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        // Start from defaults
        let mut config = load_or_default(&path);
        config.logging.loglevel = "warn".into();
        save(&config, &path).unwrap();

        let loaded = load_or_default(&path);
        assert_eq!(loaded.logging.loglevel, "warn");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Schema migration on load ─────────────────────────────────────────

    #[test]
    fn load_migrates_legacy_config_without_rewriting_file() {
        use crate::config::types::Trust;

        let dir = std::env::temp_dir().join("override-hub-test-migrate");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        // Pre-identity config: seize entries with no identity block.
        let legacy = r#"
[device]
[[device.seize]]
vendor_id = "0x05AC"
product_id = "0x029C"
usage_page = 1
usage = 6

[default]
"#;
        std::fs::write(&path, legacy).unwrap();

        let config = load_or_default(&path);
        let ident = config.device.seize[0]
            .identity
            .as_ref()
            .expect("load must migrate");
        assert_eq!(ident.trust, Trust::Pending);
        assert_eq!(ident.serial, None);

        // Migration must NOT rewrite the file behind the user's back.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), legacy);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_persists_migrated_identity() {
        use crate::config::types::Trust;

        let dir = std::env::temp_dir().join("override-hub-test-migrate-save");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        std::fs::write(
            &path,
            r#"[device]
[[device.seize]]
vendor_id = "0x05AC"
product_id = "0x029C"

[default]
"#,
        )
        .unwrap();
        let config = load_or_default(&path);
        save(&config, &path).unwrap();

        // Explicit save writes the identity block — still valid for reload.
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(
            content.contains("identity"),
            "saved file should contain identity:\n{}",
            content
        );
        let reloaded = load_or_default(&path);
        assert_eq!(
            reloaded.device.seize[0].identity.as_ref().unwrap().trust,
            Trust::Pending
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_safe_file_rejects_world_writable() {
        let dir = std::env::temp_dir().join("override-hub-test-perm");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bad.toml");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"x").unwrap();
            file.flush().unwrap();
            // Set world-writable
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o622)).unwrap();

            let file = std::fs::File::open(&path).unwrap();
            assert!(!is_safe_file(&file));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_safe_file_accepts_owner_only() {
        let dir = std::env::temp_dir().join("override-hub-test-safe");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("good.toml");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"x").unwrap();
            file.flush().unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();

            let file = std::fs::File::open(&path).unwrap();
            assert!(is_safe_file(&file));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Atomic write: temp file cleanup ──────────────────────────────────

    #[cfg(unix)]
    #[test]
    fn atomic_write_no_temp_leftover() {
        let dir = std::env::temp_dir().join("override-hub-test-atomic");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        let mut config = load_or_default(&path);
        config.logging.loglevel = "info".into();
        save(&config, &path).unwrap();

        // No .tmp files should remain after a successful save.
        for entry in std::fs::read_dir(&dir).unwrap() {
            let e = entry.unwrap();
            assert!(
                !e.file_name().to_string_lossy().ends_with(".tmp"),
                "stale tmp file left behind: {:?}",
                e.file_name()
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Atomic write: rename failure cleans up temp ──────────────────────

    #[cfg(unix)]
    #[test]
    fn atomic_write_rename_failure_cleans_up_temp() {
        let dir = std::env::temp_dir().join("override-hub-test-atomic-fail");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        // Make the destination a directory so rename fails (can't rename
        // a regular file over an existing directory).
        std::fs::create_dir(&path).unwrap();

        let result = write_config_file(&path, "# test\n");
        assert!(
            result.is_err(),
            "write_config_file should fail when rename target is a directory"
        );

        // No .tmp files should linger.
        for entry in std::fs::read_dir(&dir).unwrap() {
            let e = entry.unwrap();
            assert!(
                !e.file_name().to_string_lossy().ends_with(".tmp"),
                "tmp file should be cleaned up on error: {:?}",
                e.file_name()
            );
        }

        // The original directory must still exist (original state preserved).
        assert!(
            path.is_dir(),
            "original path must be intact after failed write"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── fchmod: config file gets mode 0o600 ──────────────────────────────

    #[cfg(unix)]
    #[test]
    fn save_config_sets_mode_600() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join("override-hub-test-fchmod");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        let mut config = load_or_default(&path);
        config.logging.loglevel = "debug".into();
        save(&config, &path).unwrap();

        let meta = std::fs::metadata(&path).unwrap();
        let mode = meta.permissions().mode();
        assert_eq!(
            mode & 0o777,
            0o600,
            "config file should be mode 0600, got {:o}",
            mode & 0o777
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Directory lock: concurrent load falls back to defaults ───────────

    #[cfg(unix)]
    #[test]
    fn dir_lock_prevents_concurrent_config_read() {
        let dir = std::env::temp_dir().join("override-hub-test-dirlock-read");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        // Write a config with a value DIFFERENT from the built-in default.
        // Default loglevel is "debug"; save "warn" so we can detect the fallback.
        let mut config = load_or_default(&path);
        config.logging.loglevel = "warn".into();
        save(&config, &path).unwrap();

        // Hold the advisory directory lock explicitly.
        let _lock = lock_config_dir(&path).expect("should acquire directory lock");

        // load_or_default tries to acquire the lock (LOCK_NB → fails) and must
        // fall back to built-in defaults (which have loglevel = "debug").
        let loaded = load_or_default(&path);
        assert_eq!(
            loaded.logging.loglevel, "debug",
            "should fall back to defaults (loglevel=debug) when lock is held, got {}",
            loaded.logging.loglevel
        );

        drop(_lock);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Directory lock: concurrent save returns error ────────────────────

    #[cfg(unix)]
    #[test]
    fn dir_lock_prevents_concurrent_save() {
        let dir = std::env::temp_dir().join("override-hub-test-dirlock-save");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        let mut config = load_or_default(&path);
        config.logging.loglevel = "warn".into();
        save(&config, &path).unwrap();

        // Hold the directory lock.
        let _lock = lock_config_dir(&path).expect("should acquire directory lock");

        // save() tries to acquire the lock with LOCK_NB → fails.
        config.logging.loglevel = "debug".into();
        let result = save(&config, &path);
        assert!(
            result.is_err(),
            "save should return error when directory lock is held by another fd"
        );

        drop(_lock);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Error paths (security hardening) ─────────────────────────────────

    #[cfg(unix)]
    #[test]
    fn symlink_config_is_not_followed_or_overwritten() {
        let dir = std::env::temp_dir().join("override-hub-test-symlink");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        // Target file: valid TOML whose loglevel differs from the default.
        let mut alt = default_config();
        alt.logging.loglevel = "warn".into();
        let alt_content = toml::to_string_pretty(&alt).unwrap();
        let target = dir.join("real.toml");
        std::fs::write(&target, &alt_content).unwrap();

        // config.toml → real.toml symlink.
        std::os::unix::fs::symlink(&target, &path).unwrap();

        let config = load_or_default(&path);

        // The read path uses O_NOFOLLOW → the symlink target must NOT be
        // read, so we fall back to built-in defaults (loglevel "debug").
        assert_eq!(config.logging.loglevel, "debug");

        // The symlink target must remain untouched (no symlink-follow write).
        assert_eq!(std::fs::read_to_string(&target).unwrap(), alt_content);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn group_writable_config_is_rejected() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join("override-hub-test-groupw");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        let mut alt = default_config();
        alt.logging.loglevel = "warn".into();
        let alt_content = toml::to_string_pretty(&alt).unwrap();
        std::fs::write(&path, &alt_content).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o620)).unwrap();

        let config = load_or_default(&path);

        // Group-writable (0o020) → refused → fall back to defaults.
        assert_eq!(config.logging.loglevel, "debug");
        // And the untrusted file must not have been overwritten.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), alt_content);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_toml_falls_back_to_default_without_panicking() {
        let dir = std::env::temp_dir().join("override-hub-test-badtoml");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        let invalid = "this is {{{ not valid toml";
        std::fs::write(&path, invalid).unwrap();

        // Must not panic; must return a valid default Config.
        let config = load_or_default(&path);
        assert_eq!(config.logging.loglevel, "debug");

        // The invalid file is regenerated with the documented defaults.
        let regenerated = std::fs::read_to_string(&path).unwrap();
        assert!(
            regenerated.contains("[default]"),
            "config should be regenerated with defaults"
        );

        // The original invalid file must be preserved as config.toml.bak.
        let bak = dir.join("config.toml.bak");
        assert!(bak.exists(), "invalid config should be backed up to .bak");
        assert_eq!(
            std::fs::read_to_string(&bak).unwrap(),
            invalid,
            ".bak must contain the original invalid content"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
