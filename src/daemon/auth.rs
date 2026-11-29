//! XPC peer admission for the development daemon.
//!
//! The development exception is deliberately explicit: path admission is
//! disabled unless the explicitly supplied development flag is present. This
//! is not a code-signing check and is only suitable for local development.

use std::path::{Path, PathBuf};

pub const DEV_AGENT_PATH: &str = "/Applications/HagibisMapping.app/Contents/Helpers/hagibis-agent";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerIdentity {
    pub pid: i32,
    pub uid: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessSnapshot {
    pub pid: i32,
    pub uid: u32,
    pub start_time: u64,
    pub audit_pid: i32,
    pub audit_uid: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DescriptorIdentity {
    pub inode: u64,
    pub device: u64,
    pub uid: u32,
    pub mode: u32,
    pub regular_executable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerAdmissionIdentity {
    pub descriptor: DescriptorIdentity,
    pub process: ProcessSnapshot,
}

pub fn process_snapshot_matches(expected: ProcessSnapshot, actual: ProcessSnapshot) -> bool {
    expected == actual
}

/// The two observations must describe the same process instance.  Checking
/// the complete snapshot, rather than just pid/euid, closes the pid-reuse
/// window around descriptor validation.
pub fn validate_process_snapshots(
    before: ProcessSnapshot,
    after: ProcessSnapshot,
    expected_pid: i32,
    expected_uid: u32,
) -> Result<(), String> {
    if before.pid != expected_pid
        || before.uid != expected_uid
        || before.audit_pid != expected_pid
        || before.audit_uid != expected_uid
        || !process_snapshot_matches(before, after)
    {
        return Err("peer process identity changed during admission".into());
    }
    Ok(())
}

pub fn validate_descriptor_identity(
    identity: DescriptorIdentity,
    expected: DescriptorIdentity,
) -> Result<(), String> {
    if identity != expected {
        return Err("peer executable descriptor changed during admission".into());
    }
    if identity.uid != 0 || identity.mode & 0o022 != 0 || !identity.regular_executable {
        return Err("peer executable descriptor is insecure".into());
    }
    Ok(())
}

/// Snapshot the peer before and after descriptor validation.  Callers must
/// retain the returned snapshot as the admission identity for the lifetime of
/// the pending connection.
pub fn validate_peer_admission(
    pid: i32,
    uid: u32,
    audit_pid: i32,
    audit_uid: u32,
    path: &Path,
    enabled: bool,
) -> Result<PeerAdmissionIdentity, String> {
    let before = current_process_snapshot(pid, uid, audit_pid, audit_uid)?;
    let descriptor = descriptor_identity(path, enabled)?;
    let after = current_process_snapshot(pid, uid, audit_pid, audit_uid)?;
    validate_process_snapshots(before, after, pid, uid)?;
    Ok(PeerAdmissionIdentity {
        descriptor,
        process: after,
    })
}

/// Pure seam for re-validation: does a freshly captured identity still describe
/// the same admitted peer? Kept separate from the FFI so tests can drive the
/// comparison without a live connection.
pub fn revalidate_identity(
    expected: &PeerAdmissionIdentity,
    actual: &PeerAdmissionIdentity,
) -> Result<(), String> {
    if expected == actual {
        Ok(())
    } else {
        Err("peer executable identity changed since admission".into())
    }
}

/// Re-validate an already-admitted peer before a privileged RPC: the live
/// process must still be the same process instance (pid + start time + audit
/// token) and must still execute the very same (descriptor-identical)
/// executable — a peer that `exec`s another binary between RPCs loses its
/// slot. This is the per-RPC counterpart of [`validate_peer_admission`]; when
/// the deferred SecCode/Developer-ID admission lands in
/// [`validate_peer_admission`], re-validation picks it up automatically.
pub fn revalidate_peer_admission(
    expected: PeerAdmissionIdentity,
    pid: i32,
    uid: u32,
    audit_pid: i32,
    audit_uid: u32,
    path: &Path,
    enabled: bool,
) -> Result<PeerAdmissionIdentity, String> {
    let actual = validate_peer_admission(pid, uid, audit_pid, audit_uid, path, enabled)?;
    revalidate_identity(&expected, &actual)?;
    Ok(actual)
}

#[cfg(not(target_os = "macos"))]
fn current_process_snapshot(
    pid: i32,
    uid: u32,
    audit_pid: i32,
    audit_uid: u32,
) -> Result<ProcessSnapshot, String> {
    Ok(ProcessSnapshot {
        pid,
        uid,
        start_time: 0,
        audit_pid,
        audit_uid,
    })
}

#[cfg(target_os = "macos")]
fn current_process_snapshot(
    pid: i32,
    uid: u32,
    audit_pid: i32,
    audit_uid: u32,
) -> Result<ProcessSnapshot, String> {
    // proc_pidinfo's BSD record supplies a process start timestamp and the
    // kernel-owned pid/uid, which are independent of the XPC connection.
    // This is the public <sys/proc_info.h> layout.  In particular, comm/name
    // occur after the identity fields; they are not the beginning of the
    // record.
    #[repr(C)]
    struct BsdInfo {
        _flags: u32,
        _status: u32,
        _xstatus: u32,
        pid: u32,
        _ppid: u32,
        uid: u32,
        _gid: u32,
        _ruid: u32,
        _rgid: u32,
        _svuid: u32,
        _svgid: u32,
        _reserved: u32,
        _comm: [u8; 16],
        _name: [u8; 32],
        _nfiles: u32,
        _pgid: u32,
        _pjobc: u32,
        _tdev: u32,
        _tpgid: u32,
        _nice: i32,
        start_sec: u64,
        start_usec: u64,
    }
    const PROC_PIDTBSDINFO: i32 = 3;
    const BSDINFO_SIZE: usize = 136;
    const _: () = assert!(std::mem::size_of::<BsdInfo>() == BSDINFO_SIZE);

    let mut bytes = [0u8; BSDINFO_SIZE];
    let size = unsafe {
        libc::proc_pidinfo(
            pid,
            PROC_PIDTBSDINFO,
            0,
            bytes.as_mut_ptr().cast(),
            bytes.len() as i32,
        )
    };
    let info = parse_bsd_info(&bytes, size)?;
    if info.pid != pid as u32 || info.uid != uid {
        return Err("peer process identity does not match connection".into());
    }
    Ok(ProcessSnapshot {
        pid,
        uid,
        start_time: info.start_sec,
        audit_pid,
        audit_uid,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParsedBsdInfo {
    pid: u32,
    uid: u32,
    start_sec: u64,
    start_usec: u64,
}

fn parse_bsd_info(bytes: &[u8], returned: i32) -> Result<ParsedBsdInfo, String> {
    const SIZE: usize = 136;
    if returned < 0 || returned as usize != SIZE || bytes.len() < SIZE {
        return Err("cannot snapshot peer process: inconsistent BSD info size".into());
    }
    let read_u32 = |offset| u32::from_ne_bytes(bytes[offset..offset + 4].try_into().unwrap());
    let read_u64 = |offset| u64::from_ne_bytes(bytes[offset..offset + 8].try_into().unwrap());
    Ok(ParsedBsdInfo {
        pid: read_u32(12),
        uid: read_u32(20),
        start_sec: read_u64(120),
        start_usec: read_u64(128),
    })
}

pub fn unsigned_dev_enabled(value: bool) -> bool {
    value
}

/// Check the configured path without following a symlink in any component.
/// `uid` and `mode` are supplied by the caller so this kernel is deterministic
/// and can be tested without a privileged macOS filesystem.
pub fn validate_path_components<F>(path: &Path, mut stat: F) -> Result<(), String>
where
    F: FnMut(&Path) -> Result<(u32, u32, bool), String>,
{
    let mut current = PathBuf::new();
    let components = path.components().collect::<Vec<_>>();
    for (index, component) in components.iter().enumerate() {
        current.push(component);
        let (uid, mode, symlink) = stat(&current)?;
        if symlink {
            return Err(format!("symlink component: {}", current.display()));
        }
        if index + 1 == components.len() {
            if mode & 0o170000 != 0o100000 {
                return Err(format!(
                    "peer executable is not a regular file: {}",
                    current.display()
                ));
            }
            if mode & 0o111 == 0 {
                return Err(format!(
                    "peer executable is not executable: {}",
                    current.display()
                ));
            }
        } else if mode & 0o170000 != 0o040000 {
            return Err(format!(
                "path component is not a directory: {}",
                current.display()
            ));
        }
        if uid != 0 {
            return Err(format!("non-root owner: {}", current.display()));
        }
        if mode & 0o022 != 0 {
            return Err(format!("writable component: {}", current.display()));
        }
    }
    Ok(())
}

pub fn validate_dev_admission(path: &Path, enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        return validate_dev_admission_fd(path, enabled);
    }
    #[cfg(not(target_os = "macos"))]
    validate_dev_admission_metadata(path, enabled)
}

#[cfg(not(target_os = "macos"))]
fn descriptor_identity(path: &Path, enabled: bool) -> Result<DescriptorIdentity, String> {
    validate_dev_admission_metadata(path, enabled)?;
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|e| format!("cannot inspect {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(DescriptorIdentity {
            inode: metadata.ino(),
            device: metadata.dev(),
            uid: metadata.uid(),
            mode: metadata.mode(),
            regular_executable: metadata.file_type().is_file() && metadata.mode() & 0o111 != 0,
        })
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        Err("path admission requires unix metadata".into())
    }
}

#[cfg(not(target_os = "macos"))]
fn validate_dev_admission_metadata(path: &Path, enabled: bool) -> Result<(), String> {
    if path != Path::new(DEV_AGENT_PATH) {
        return Err("peer executable is not the configured Hagibis agent".into());
    }
    if !unsigned_dev_enabled(enabled) {
        return Err(format!("unsigned development admission is disabled"));
    }
    validate_path_components(path, |component| {
        let metadata = std::fs::symlink_metadata(component)
            .map_err(|e| format!("cannot inspect {}: {e}", component.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Ok((
                metadata.uid(),
                metadata.mode(),
                metadata.file_type().is_symlink(),
            ))
        }
        #[cfg(not(unix))]
        {
            let _ = metadata;
            Err("path admission requires unix metadata".into())
        }
    })
}

/// Validate the live path using descriptor-based, no-follow opens on macOS.
/// The final descriptor is also resolved with `F_GETPATH`, preventing a path
/// replacement between the open and the identity comparison.
#[cfg(target_os = "macos")]
pub fn validate_dev_admission_fd(path: &Path, enabled: bool) -> Result<(), String> {
    descriptor_identity_fd(path, enabled).map(|_| ())
}

#[cfg(target_os = "macos")]
fn descriptor_identity(path: &Path, enabled: bool) -> Result<DescriptorIdentity, String> {
    descriptor_identity_fd(path, enabled)
}

#[cfg(target_os = "macos")]
fn descriptor_identity_fd(path: &Path, enabled: bool) -> Result<DescriptorIdentity, String> {
    use std::ffi::CString;
    use std::os::fd::RawFd;

    if !enabled {
        return Err("unsigned development admission is disabled".into());
    }
    if path != Path::new(DEV_AGENT_PATH) {
        return Err("peer executable is not the configured Hagibis agent".into());
    }
    let root = CString::new("/").unwrap();
    let mut fd: RawFd = unsafe { libc::open(root.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY) };
    if fd < 0 {
        return Err("cannot open root directory".into());
    }
    let mut current = PathBuf::from("/");
    let mut final_stat = unsafe { std::mem::zeroed::<libc::stat>() };
    let components = path.components().skip(1).collect::<Vec<_>>();
    for (index, component) in components.iter().enumerate() {
        use std::os::unix::ffi::OsStrExt;
        let name = CString::new(component.as_os_str().as_bytes())
            .map_err(|_| "invalid path component".to_string())?;
        let flags = libc::O_RDONLY
            | libc::O_NOFOLLOW
            | if index + 1 == components.len() {
                0
            } else {
                libc::O_DIRECTORY
            };
        let next = unsafe { libc::openat(fd, name.as_ptr(), flags) };
        if next < 0 {
            unsafe { libc::close(fd) };
            return Err(format!(
                "cannot open {} without following symlinks",
                component.as_os_str().to_string_lossy()
            ));
        }
        unsafe { libc::close(fd) };
        fd = next;
        current.push(component);
        let mut stat = unsafe { std::mem::zeroed::<libc::stat>() };
        if unsafe { libc::fstat(fd, &mut stat) } != 0
            || stat.st_uid != 0
            || stat.st_mode & 0o022 != 0
        {
            unsafe { libc::close(fd) };
            return Err(format!("insecure ownership or mode: {}", current.display()));
        }
        if index + 1 == components.len() && (stat.st_mode & libc::S_IFMT) != libc::S_IFREG
            || index + 1 != components.len() && (stat.st_mode & libc::S_IFMT) != libc::S_IFDIR
        {
            unsafe { libc::close(fd) };
            return Err(format!("unexpected file type: {}", current.display()));
        }
        if index + 1 == components.len() && stat.st_mode & 0o111 == 0 {
            unsafe { libc::close(fd) };
            return Err("peer executable is not executable".into());
        }
        final_stat = stat;
    }
    let mut resolved = [0i8; libc::PATH_MAX as usize];
    if unsafe { libc::fcntl(fd, libc::F_GETPATH, resolved.as_mut_ptr()) } < 0 {
        unsafe { libc::close(fd) };
        return Err("cannot resolve opened executable path".into());
    }
    let resolved = unsafe { std::ffi::CStr::from_ptr(resolved.as_ptr()) }
        .to_str()
        .map_err(|_| "opened executable path is not UTF-8".to_string())?;
    let identity = DescriptorIdentity {
        inode: final_stat.st_ino,
        device: final_stat.st_dev as u64,
        uid: final_stat.st_uid,
        mode: final_stat.st_mode as u32,
        regular_executable: true,
    };
    unsafe { libc::close(fd) };
    if resolved != DEV_AGENT_PATH {
        return Err("opened executable path does not match configured agent".into());
    }
    Ok(identity)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secure_stat(path: &Path) -> Result<(u32, u32, bool), String> {
        let mode = if path == Path::new(DEV_AGENT_PATH) {
            0o100755
        } else {
            0o040755
        };
        Ok((0, mode, false))
    }

    #[test]
    fn unsigned_opt_in_is_absent_by_default() {
        assert!(!unsigned_dev_enabled(false));
    }

    #[test]
    fn valid_explicit_dev_path_requires_opt_in() {
        assert!(validate_dev_admission(Path::new(DEV_AGENT_PATH), false).is_err());
        assert!(validate_path_components(Path::new(DEV_AGENT_PATH), secure_stat).is_ok());
    }

    #[test]
    fn wrong_path_and_insecure_components_are_rejected() {
        assert!(validate_dev_admission(Path::new("/tmp/hagibis-agent"), true).is_err());
        for (uid, mode, symlink) in [(501, 0o755, false), (0, 0o775, false), (0, 0o755, true)] {
            assert!(
                validate_path_components(Path::new("/Applications/HagibisMapping.app"), |_| {
                    Ok((uid, mode, symlink))
                })
                .is_err()
            );
        }
    }

    #[test]
    fn snapshot_mismatch_is_rejected() {
        let a = ProcessSnapshot {
            pid: 42,
            uid: 501,
            start_time: 7,
            audit_pid: 42,
            audit_uid: 501,
        };
        let mut b = a;
        b.start_time += 1;
        assert!(validate_process_snapshots(a, b, 42, 501).is_err());
        assert!(validate_process_snapshots(a, a, 43, 501).is_err());
    }

    #[test]
    fn bsd_info_adapter_rejects_short_reads_and_uses_sdk_offsets() {
        let mut bytes = [0u8; 136];
        bytes[12..16].copy_from_slice(&123u32.to_ne_bytes());
        bytes[20..24].copy_from_slice(&501u32.to_ne_bytes());
        bytes[120..128].copy_from_slice(&42u64.to_ne_bytes());
        bytes[128..136].copy_from_slice(&7u64.to_ne_bytes());

        assert_eq!(
            parse_bsd_info(&bytes, 136),
            Ok(ParsedBsdInfo {
                pid: 123,
                uid: 501,
                start_sec: 42,
                start_usec: 7,
            })
        );
        assert!(parse_bsd_info(&bytes, 135).is_err());
        assert!(parse_bsd_info(&bytes, 137).is_err());
        assert!(parse_bsd_info(&bytes[..135], 136).is_err());
    }

    #[test]
    fn descriptor_identity_is_exact_and_secure() {
        let d = DescriptorIdentity {
            inode: 9,
            device: 1,
            uid: 0,
            mode: 0o100755,
            regular_executable: true,
        };
        assert!(validate_descriptor_identity(d, d).is_ok());
        let mut changed = d;
        changed.inode += 1;
        assert!(validate_descriptor_identity(changed, d).is_err());
    }

    fn sample_identity() -> PeerAdmissionIdentity {
        PeerAdmissionIdentity {
            descriptor: DescriptorIdentity {
                inode: 9,
                device: 1,
                uid: 0,
                mode: 0o100755,
                regular_executable: true,
            },
            process: ProcessSnapshot {
                pid: 7,
                uid: 501,
                start_time: 9,
                audit_pid: 7,
                audit_uid: 501,
            },
        }
    }

    #[test]
    fn revalidate_identity_accepts_the_admitted_peer_only() {
        let expected = sample_identity();
        assert!(revalidate_identity(&expected, &expected).is_ok());
        // exec of another binary ⇒ different descriptor (inode) ⇒ reject.
        let mut execed = expected;
        execed.descriptor.inode += 1;
        assert!(revalidate_identity(&expected, &execed).is_err());
        // pid reuse (different process instance) ⇒ reject.
        let mut reused = expected;
        reused.process.start_time += 1;
        assert!(revalidate_identity(&expected, &reused).is_err());
        let mut other_pid = expected;
        other_pid.process.pid += 1;
        other_pid.process.audit_pid += 1;
        assert!(revalidate_identity(&expected, &other_pid).is_err());
    }
}
