//! CD/DVD media eject on Windows (SystemEvent subtype 10).
//!
//! Enumerates drive letters via `GetLogicalDrives` + `GetDriveTypeW`
//! (DRIVE_CDROM), maps the letter to its device name with
//! `QueryDosDeviceW` ("D:" → "\Device\CdRom0"), opens `\\.\CdromN` and
//! sends `IOCTL_STORAGE_EJECT_MEDIA`. The first CD-ROM drive with a
//! reachable device handle wins.

use crate::error::Error;

use super::ffi;

/// Encode an ASCII/UTF-16 NUL-terminated Win32 wide string.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Turn a `QueryDosDeviceW` result like `\Device\CdRom0` into the object-
/// namespace path `\\.\CdRom0`. Returns `None` if the name's `CdRom` segment
/// is missing or lacks a numeric index.
pub(crate) fn cdrom_path_from_target(target: &str) -> Option<String> {
    const TAG: &str = "CdRom";
    let idx = target.rfind(TAG)?;
    let digits = &target[idx + TAG.len()..];
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .then(|| format!("\\\\.\\{}", &target[idx..]))
}

/// Eject the media of the first CD-ROM drive found.
pub fn eject_media() -> Result<(), Error> {
    let mask = unsafe { ffi::GetLogicalDrives() };
    if mask == 0 {
        return Err(Error::Inject(format!(
            "eject: GetLogicalDrives failed (GetLastError={})",
            unsafe { ffi::GetLastError() }
        )));
    }

    let mut cdroms_seen = 0usize;
    let mut last_failure = String::new();

    for bit in 0..26 {
        if mask & (1 << bit) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let root = wide(&format!("{letter}:\\"));
        if unsafe { ffi::GetDriveTypeW(root.as_ptr()) } != ffi::DRIVE_CDROM {
            continue;
        }
        cdroms_seen += 1;

        // Letter → device name (\\Device\\CdRomN) → \\.\CdRomN
        let query_name = wide(&format!("{letter}:"));
        let mut buf = [0u16; 256];
        let n = unsafe {
            ffi::QueryDosDeviceW(
                query_name.as_ptr(),
                buf.as_mut_ptr(),
                buf.len() as ffi::DWORD,
            )
        };
        if n == 0 {
            last_failure = format!(
                "drive {letter}: QueryDosDeviceW failed (GetLastError={})",
                unsafe { ffi::GetLastError() }
            );
            continue;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let target = String::from_utf16_lossy(&buf[..end]);
        let Some(device_path) = cdrom_path_from_target(&target) else {
            last_failure = format!("drive {letter}: unexpected device mapping '{target}'");
            continue;
        };

        let path_w = wide(&device_path);
        let h = unsafe {
            ffi::CreateFileW(
                path_w.as_ptr(),
                ffi::GENERIC_READ | ffi::GENERIC_WRITE,
                ffi::FILE_SHARE_READ | ffi::FILE_SHARE_WRITE,
                std::ptr::null_mut(),
                ffi::OPEN_EXISTING,
                0u32,
                std::ptr::null_mut(),
            )
        };
        if h == ffi::INVALID_HANDLE_VALUE {
            last_failure = format!(
                "{device_path}: CreateFileW failed (GetLastError={})",
                unsafe { ffi::GetLastError() }
            );
            continue;
        }

        let mut returned: ffi::DWORD = 0;
        let ok = unsafe {
            ffi::DeviceIoControl(
                h,
                ffi::IOCTL_STORAGE_EJECT_MEDIA,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        let err = unsafe { ffi::GetLastError() };
        unsafe { ffi::CloseHandle(h) };
        if ok != 0 {
            crate::logging::info_log(
                "eject",
                &format!("media ejected via {letter}: {device_path}"),
            );
            return Ok(());
        }
        last_failure = format!("ioctl failed (GetLastError={err})");
        if err == 111 /* ERROR_NO_MEDIA_IN_DRIVE */ || err == 1208 || err == 31 {
            crate::logging::debug("eject", "no media in drive — trying next CD-ROM drive");
        }
    }

    if cdroms_seen == 0 {
        return Err(Error::Inject(
            "eject: no CD-ROM drive found (GetDriveTypeW matched no volume)".into(),
        ));
    }
    Err(Error::Inject(format!(
        "eject: no drive could be opened/ejected — last error: {last_failure}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_cdrom_device_names() {
        assert_eq!(
            cdrom_path_from_target("\\Device\\CdRom0").as_deref(),
            Some("\\\\.\\CdRom0")
        );
        assert_eq!(
            cdrom_path_from_target("\\Device\\CdRom12").as_deref(),
            Some("\\\\.\\CdRom12")
        );
    }

    #[test]
    fn rejects_non_cdrom_or_malformed_targets() {
        assert_eq!(cdrom_path_from_target("\\Device\\HarddiskVolume3"), None);
        assert_eq!(cdrom_path_from_target("\\Device\\CdRomX"), None);
        assert_eq!(cdrom_path_from_target(""), None);
    }
}
