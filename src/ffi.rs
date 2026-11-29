//! Real-user home-directory resolution.
//!
//! Formerly the C FFI bridge for the native GUI; the Swift app no longer
//! links the staticlib, so every `hagibis_*` export is gone. What remains is
//! `real_home`, shared with the per-user agent so config/log paths resolve
//! the same way even when it runs in a root-owned context.

#[cfg(target_os = "macos")]
pub(crate) fn real_home() -> std::path::PathBuf {
    use std::os::unix::fs::MetadataExt;

    if unsafe { libc::geteuid() } != 0 {
        if let Ok(h) = std::env::var("HOME") {
            if !h.is_empty() {
                return std::path::PathBuf::from(h);
            }
        }
    }

    if let Ok(meta) = std::fs::metadata("/dev/console") {
        let uid = meta.uid();
        if uid != 0 {
            if let Some(home) = home_for_uid(uid) {
                return home;
            }
        }
    }

    std::env::var("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
}

/// Look up a user's home directory via the reentrant passwd lookup.
///
/// The string buffer for the entry is sized from the system recommendation
/// (`sysconf(_SC_GETPW_R_SIZE_MAX)`, fallback 4096) and doubled on ERANGE up
/// to a sanity cap; EINTR causes a plain retry.
#[cfg(target_os = "macos")]
fn home_for_uid(uid: u32) -> Option<std::path::PathBuf> {
    const MAX_BUF: usize = 1 << 20; // 1 MiB sanity cap
    let sysconf_size = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
    let mut cap = if sysconf_size > 0 {
        sysconf_size as usize
    } else {
        4096
    };

    loop {
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut buf = vec![0 as std::ffi::c_char; cap];
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let rc =
            unsafe { libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut result) };
        if rc == libc::EINTR {
            continue;
        }
        if rc == libc::ERANGE {
            if cap >= MAX_BUF {
                return None;
            }
            cap = (cap * 2).min(MAX_BUF);
            continue;
        }
        if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
            return None;
        }
        let dir = unsafe { std::ffi::CStr::from_ptr(pwd.pw_dir) }
            .to_string_lossy()
            .into_owned();
        return if dir.is_empty() {
            None
        } else {
            Some(std::path::PathBuf::from(dir))
        };
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::home_for_uid;

    #[test]
    fn home_for_uid_resolves_current_uid() {
        let uid = unsafe { libc::geteuid() };
        let home = home_for_uid(uid).expect("passwd entry for current euid must exist");
        assert!(
            home.is_absolute(),
            "pw_dir should be absolute, got {:?}",
            home
        );
        assert!(!home.as_os_str().is_empty());
        // For a non-root login the passwd entry and $HOME must agree.
        if uid != 0 {
            if let Ok(env_home) = std::env::var("HOME") {
                if !env_home.is_empty() {
                    assert_eq!(home, std::path::PathBuf::from(env_home));
                }
            }
        }
    }

    #[test]
    fn home_for_uid_unknown_uid_returns_none() {
        assert!(home_for_uid(999_999).is_none());
    }
}
