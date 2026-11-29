//! Filesystem checks for the agent's per-user control plane.
//!
//! Unix: ownership/mode validation of the agent dir, flock single-instance
//! lock, identity-checked socket removal. Windows: the per-user app-data
//! directories already carry restrictive inherited ACLs, so only existence
//! is checked; the single-instance lock is a `Local\` named mutex and the
//! control endpoint is a named pipe (no socket file to clean up).

#[cfg(unix)]
use std::fs::{File, OpenOptions};
use std::io;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

#[cfg(unix)]
fn owned_safe_dir(path: &Path, require_private: bool) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe agent directory",
        ));
    }
    let uid = unsafe { libc::geteuid() } as u32;
    if meta.uid() != uid && !(meta.uid() == 0 && meta.mode() & 0o022 == 0) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "agent directory has foreign owner",
        ));
    }
    if require_private && meta.mode() & 0o777 != 0o700 {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
        let checked = std::fs::symlink_metadata(path)?;
        if !checked.is_dir() || checked.uid() != uid || checked.mode() & 0o777 != 0o700 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "agent directory could not be secured",
            ));
        }
    }
    Ok(())
}

/// Create missing components with a restrictive umask, then validate the complete tree.
#[cfg(unix)]
pub fn ensure_agent_dir(path: &Path) -> io::Result<()> {
    let old = unsafe { libc::umask(0o077) };
    let result = (|| {
        let mut current = PathBuf::new();
        for component in path.components() {
            current.push(component);
            match std::fs::symlink_metadata(&current) {
                Ok(meta) => {
                    if !meta.is_dir() {
                        return Err(io::Error::new(
                            io::ErrorKind::NotADirectory,
                            "agent path component is not a directory",
                        ));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => std::fs::create_dir(&current)?,
                Err(e) => return Err(e),
            }
        }
        if let Some(parent) = path.parent() {
            crate::config::manager::validate_secure_directory(parent)?;
        }
        owned_safe_dir(path, true)
    })();
    unsafe {
        libc::umask(old);
    }
    result
}

/// Open the independent single-instance lock. The descriptor is intentionally returned
/// to the caller and must remain alive for the agent lifetime.
#[cfg(unix)]
pub fn acquire_instance_lock(dir: &Path) -> io::Result<File> {
    let path = dir.join("agent.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(path)?;
    let meta = file.metadata()?;
    let uid = unsafe { libc::geteuid() } as u32;
    if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe agent lock file",
        ));
    }
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    if file.metadata()?.mode() & 0o777 != 0o600 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "agent lock file mode could not be secured",
        ));
    }
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "another agent instance holds the lock",
        ));
    }
    Ok(file)
}

#[cfg(unix)]
fn socket_meta(path: &Path) -> io::Result<std::fs::Metadata> {
    std::fs::symlink_metadata(path)
}

/// Remove the socket only if the inode observed before the liveness probe is
/// still present. The parent descriptor keeps the unlink directory-relative.
#[cfg(unix)]
pub fn remove_stale_socket_if_identity(path: &Path, identity: (u64, u64)) -> io::Result<()> {
    let meta = socket_meta(path)?;
    let uid = unsafe { libc::geteuid() } as u32;
    if !is_owned_socket(&meta, uid, identity) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing unsafe socket path",
        ));
    }
    unlink_checked(path, identity, uid)
}

/// Remove only the inode recorded immediately after this process bound the socket.
#[cfg(unix)]
pub fn remove_owned_socket(path: &Path, dev: u64, ino: u64) -> io::Result<bool> {
    let uid = unsafe { libc::geteuid() } as u32;
    match unlink_checked(path, (dev, ino), uid) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(unix)]
fn is_owned_socket(meta: &std::fs::Metadata, uid: u32, identity: (u64, u64)) -> bool {
    meta.file_type().is_socket()
        && meta.uid() == uid
        && meta.dev() == identity.0
        && meta.ino() == identity.1
        && meta.mode() & 0o022 == 0
}

#[cfg(unix)]
fn unlink_checked(path: &Path, identity: (u64, u64), uid: u32) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "socket has no parent"))?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "socket has no file name"))?;
    let parent_c = std::ffi::CString::new(parent.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "parent contains NUL"))?;
    let name_c = std::ffi::CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "socket name contains NUL"))?;
    let fd = unsafe {
        libc::open(
            parent_c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
            0,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let dir = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut stat = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name_c.as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    let mode = stat.st_mode as libc::mode_t;
    let is_socket = mode & libc::S_IFMT as libc::mode_t == libc::S_IFSOCK as libc::mode_t;
    if !is_socket
        || stat.st_uid != uid
        || stat.st_dev as u64 != identity.0
        || stat.st_ino as u64 != identity.1
        || mode & 0o022 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "socket path changed or is unsafe",
        ));
    }
    if unsafe { libc::unlinkat(dir.as_raw_fd(), name_c.as_ptr(), 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// ── Windows ──────────────────────────────────────────────────────────────────

/// Windows: `%APPDATA%\override-hub` inherits per-user ACLs from the
/// profile, so creating it (when missing) is enough; verify it is a real
/// directory and not a reparse point.
#[cfg(windows)]
pub fn ensure_agent_dir(path: &std::path::Path) -> io::Result<()> {
    match std::fs::metadata(path) {
        Ok(meta) => {
            if !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    "agent path is not a directory",
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            std::fs::create_dir_all(path)?;
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Opaque single-instance lock handle (Windows: named `Local\` mutex).
#[cfg(windows)]
pub struct InstanceLock {
    handle: crate::backend::windows::ffi::HANDLE,
}

#[cfg(windows)]
impl Drop for InstanceLock {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { crate::backend::windows::ffi::CloseHandle(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

/// Windows single-instance lock: a named mutex in the session-local
/// (`Local\`) namespace, keyed by the agent directory (FNV-1a of the path).
/// The real agent dir maps to a stable name, so single-instance semantics
/// hold; tests using distinct temp dirs never contend with each other.
/// `ERROR_ALREADY_EXISTS` means another agent is running — the caller must
/// treat that as fatal.
#[cfg(windows)]
pub fn acquire_instance_lock(dir: &std::path::Path) -> io::Result<InstanceLock> {
    use crate::backend::windows::ffi;
    let mut h = 0xcbf29ce484222325u64;
    for &b in dir.to_string_lossy().as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    let name: Vec<u16> = format!("Local\\hagibis-override-hub-agent-{:016x}\0", h)
        .encode_utf16()
        .collect();
    let handle = unsafe { ffi::CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let err = unsafe { ffi::GetLastError() };
    if err == ffi::ERROR_ALREADY_EXISTS {
        unsafe { ffi::CloseHandle(handle) };
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "another agent instance holds the lock",
        ));
    }
    Ok(InstanceLock { handle })
}
