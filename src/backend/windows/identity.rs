//! Windows device identity for the seized hub.
//!
//! Enumerates present devices of the HID class (`GUID_DEVCLASS_HIDCLASS`)
//! with SetupAPI, gates on the hub's known VID/PID taken from the
//! `SPDRP_HARDWAREID` REG_MULTI_SZ value (the same pairs the raw-input
//! wndproc matches on), and then reads
//!
//! * `DEVPKEY_Device_ContainerId` — the stable container-level GUID shared
//!   by all HID interfaces of the physical device, and
//! * the device instance id.
//!
//! Everything is best-effort: failures yield `None` fields with a debug log,
//! never an error, matching the rest of the seize path.

use super::ffi;

/// Identity of the physical hub device (SetupAPI, container level).
#[derive(Debug, Default, Clone)]
pub struct DeviceIdentity {
    /// Canonical lowercase GUID string of `DEVPKEY_Device_ContainerId`.
    pub container_id: Option<String>,
    /// SetupAPI device instance path, e.g. `HID\VID_05AC&...`.
    pub instance_id: Option<String>,
}

impl DeviceIdentity {
    pub fn container_id(&self) -> Option<&str> {
        self.container_id.as_deref()
    }
}

/// Complete identity required before Windows input may be suppressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedIdentity {
    pub vid: u16,
    pub pid: u16,
    pub usage_page: u16,
    pub usage: u16,
    pub container_id: String,
    pub interface_id: String,
}

impl PinnedIdentity {
    pub fn validate(&self) -> bool {
        self.vid != 0
            && self.pid != 0
            && self.usage_page != 0
            && self.usage != 0
            && !self.container_id.trim().is_empty()
            && !self.interface_id.trim().is_empty()
    }
}

/// Identity observed for one Raw Input interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedIdentity {
    pub vid: u16,
    pub pid: u16,
    pub usage_page: u16,
    pub usage: u16,
    pub container_id: Option<String>,
    pub interface_id: Option<String>,
}

pub(crate) fn pinned_matches(pinned: &PinnedIdentity, observed: &ObservedIdentity) -> bool {
    pinned.validate()
        && observed.vid == pinned.vid
        && observed.pid == pinned.pid
        && observed.usage_page == pinned.usage_page
        && observed.usage == pinned.usage
        && observed.container_id.as_deref() == Some(pinned.container_id.as_str())
        && observed.interface_id.as_deref() == Some(pinned.interface_id.as_str())
}

/// Known Hagibis hub VID/PID pairs — must stay in sync with the raw-input
/// device filter in `seize.rs`.
const KNOWN_HUBS: [(u16, u16); 2] = [(0x05AC, 0x029C), (0x0C76, 0x1710)];
/// SetupAPI returns hardware IDs in bytes and instance IDs in WCHARs.
const MAX_HARDWARE_ID_BYTES: usize = 1024;
const MAX_INSTANCE_ID_CHARS: usize = 4096;

/// Extract the (VID, PID) embedded in one hardware-id token such as
/// `HID\VID_05AC&PID_029C&MI_00` (case-insensitive). Returns `None` when
/// either tag is missing or not valid hex.
pub(crate) fn vid_pid_from_hardware_id(hw: &str) -> Option<(u16, u16)> {
    let upper = hw.to_ascii_uppercase();
    let take = |tag: &str| {
        upper
            .split('&')
            .find_map(|tok| tok.find(tag).map(|i| &tok[i + tag.len()..]))
            .and_then(|hex| u16::from_str_radix(hex, 16).ok())
    };
    Some((take("VID_")?, take("PID_")?))
}

/// Whether the pair matches a known hub (same gate as the wndproc filter).
pub(crate) fn is_known_hub(vid: u16, pid: u16) -> bool {
    KNOWN_HUBS.contains(&(vid, pid))
}

/// Render a raw 16-byte GUID buffer (little-endian first three fields, as
/// returned by `SetupDiGetDevicePropertyW`) as the canonical lowercase
/// `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` string.
pub(crate) fn guid_to_string(b: &[u8; 16]) -> String {
    let data1 = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let data2 = u16::from_le_bytes([b[4], b[5]]);
    let data3 = u16::from_le_bytes([b[6], b[7]]);
    format!(
        "{data1:08x}-{data2:04x}-{data3:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// Decode the first NUL-terminated UTF-16 string in `buf`.
fn utf16_first_nul(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn valid_utf16_bytes(required: u32, capacity: usize) -> Option<usize> {
    let bytes = required as usize;
    (bytes > 0 && bytes <= capacity && bytes % 2 == 0).then_some(bytes / 2)
}

fn valid_instance_length(required: u32) -> Option<usize> {
    let chars = required as usize;
    (chars > 0 && chars <= MAX_INSTANCE_ID_CHARS).then_some(chars)
}

/// Query the container/instance identity of the first present device whose
/// hardware ID matches a known hub VID/PID. Best-effort: `Default` whenever
/// SetupAPI fails.
pub fn query_hub_identity() -> DeviceIdentity {
    unsafe {
        let set = ffi::SetupDiGetClassDevsW(
            &ffi::GUID_DEVCLASS_HIDCLASS,
            std::ptr::null(),
            std::ptr::null_mut(),
            ffi::DIGCF_PRESENT,
        );
        if set == ffi::INVALID_HANDLE_VALUE {
            crate::logging::debug(
                "identity",
                &format!(
                    "SetupDiGetClassDevsW failed (GetLastError={})",
                    ffi::GetLastError()
                ),
            );
            return DeviceIdentity::default();
        }

        let mut identity = DeviceIdentity::default();
        let mut index = 0u32;
        loop {
            let mut data = ffi::SP_DEVINFO_DATA {
                cbSize: std::mem::size_of::<ffi::SP_DEVINFO_DATA>() as ffi::DWORD,
                ClassGuid: ffi::GUID {
                    data1: 0,
                    data2: 0,
                    data3: 0,
                    data4: [0; 8],
                },
                DevInst: 0,
                Reserved: 0,
            };
            // ERROR_NO_MORE_ITEMS ends the enumeration.
            if ffi::SetupDiEnumDeviceInfo(set, index, &mut data) == 0 {
                break;
            }
            index += 1;

            if !hardware_id_matches_known_hub(set, &mut data) {
                continue;
            }

            let mut prop_type: ffi::DEVPROPTYPE = 0;
            let mut guid_buf = [0u8; 16];
            let mut required = 0u32;
            let got = ffi::SetupDiGetDevicePropertyW(
                set,
                &mut data,
                &ffi::DEVPKEY_Device_ContainerId,
                &mut prop_type,
                guid_buf.as_mut_ptr(),
                guid_buf.len() as ffi::DWORD,
                &mut required,
                0,
            );
            if got != 0 && required == 16 && required as usize <= guid_buf.len() {
                identity.container_id = Some(guid_to_string(&guid_buf));
            } else {
                crate::logging::debug("identity", "DEVPKEY_Device_ContainerId unavailable");
            }

            // Two-pass read; size is in WCHARs INCLUDING the NUL, so a 1-char
            // probe (instead of NULL) is portable across SetupDi quirks.
            let mut probe = [0u16; 1];
            let mut required = 0u32;
            if ffi::SetupDiGetDeviceInstanceIdW(
                set,
                &mut data,
                probe.as_mut_ptr(),
                probe.len() as ffi::DWORD,
                &mut required,
            ) == 0
                && valid_instance_length(required).is_some()
            {
                let mut buf = vec![0u16; required as usize];
                if ffi::SetupDiGetDeviceInstanceIdW(
                    set,
                    &mut data,
                    buf.as_mut_ptr(),
                    buf.len() as ffi::DWORD,
                    &mut required,
                ) != 0
                    && required > 0
                    && (required as usize) <= buf.len()
                {
                    identity.instance_id = Some(utf16_first_nul(&buf[..required as usize]));
                }
            }
            break;
        }

        ffi::SetupDiDestroyDeviceInfoList(set);

        if identity.container_id.is_none() {
            crate::logging::debug(
                "identity",
                "no present HID device matched a known hub VID/PID",
            );
        }
        identity
    }
}

/// TRUE when any token of the device's SPDRP_HARDWAREID REG_MULTI_SZ carries
/// a (VID, PID) pair matching `KNOWN_HUBS`.
fn hardware_id_matches_known_hub(set: ffi::HDEVINFO, data: &mut ffi::SP_DEVINFO_DATA) -> bool {
    // 1 KiB: hardware ID lists are small; an oversized/too-small read is
    // simply skipped (FALSE) and the device is passed over.
    let mut buf = [0u8; MAX_HARDWARE_ID_BYTES];
    let mut reg_type = 0u32;
    let mut required = 0u32;
    let got = unsafe {
        ffi::SetupDiGetDeviceRegistryPropertyW(
            set,
            data,
            ffi::SPDRP_HARDWAREID,
            &mut reg_type,
            buf.as_mut_ptr(),
            buf.len() as ffi::DWORD,
            &mut required,
        )
    };
    if got == 0 {
        return false;
    }
    let Some(usable) = valid_utf16_bytes(required, buf.len()) else {
        return false;
    };
    let units: Vec<u16> = buf[..usable]
        .chunks_exact(2)
        .map(|w| u16::from_le_bytes([w[0], w[1]]))
        .collect();

    for token in units.split(|&c| c == 0) {
        if token.is_empty() {
            continue;
        }
        let hw = String::from_utf16_lossy(token);
        if let Some((vid, pid)) = vid_pid_from_hardware_id(&hw) {
            if is_known_hub(vid, pid) {
                return true;
            }
        }
    }
    false
}

/// Discover the present hub's RawInput interfaces matching
/// `(vid, pid, usage_page, usage)` and return a complete
/// [`PinnedIdentity`] for each (container id from SetupAPI + exact RawInput
/// interface path). Empty when no hub is attached or the selector does not
/// match any present interface.
pub fn discover_hub_interfaces(
    vid: u16,
    pid: u16,
    usage_page: u16,
    usage: u16,
) -> Vec<PinnedIdentity> {
    unsafe {
        let hub = query_hub_identity();
        let Some(container_id) = hub.container_id.clone() else {
            crate::logging::debug("identity", "discover: hub not present (no container id)");
            return Vec::new();
        };

        let cb = std::mem::size_of::<ffi::RAWINPUTDEVICELIST>() as u32;
        let mut count = 0u32;
        let r = ffi::GetRawInputDeviceListW(std::ptr::null_mut(), &mut count, cb);
        if r == u32::MAX || count == 0 {
            return Vec::new();
        }
        let mut list = vec![
            ffi::RAWINPUTDEVICELIST {
                hDevice: std::ptr::null_mut(),
                dwType: 0,
            };
            count as usize
        ];
        let got = ffi::GetRawInputDeviceListW(list.as_mut_ptr(), &mut count, cb);
        if got == u32::MAX {
            return Vec::new();
        }

        let mut out = Vec::new();
        for dev in list.iter().take(count as usize) {
            if dev.dwType != ffi::RIM_TYPEHID {
                continue;
            }
            let Some(name) = super::seize::raw_input_device_name(dev.hDevice) else {
                continue;
            };
            let Some((dvid, dpid)) = vid_pid_from_hardware_id(&name) else {
                continue;
            };
            if (dvid, dpid) != (vid, pid) {
                continue;
            }
            // Usage page/usage from the preparsed HID caps.
            let mut size = 0u32;
            if ffi::GetRawInputDeviceInfoW(
                dev.hDevice,
                ffi::RIDI_PREPARSEDDATA,
                std::ptr::null_mut(),
                &mut size,
            ) == u32::MAX
                || size == 0
            {
                continue;
            }
            let mut preparsed = vec![0u8; size as usize];
            let got = ffi::GetRawInputDeviceInfoW(
                dev.hDevice,
                ffi::RIDI_PREPARSEDDATA,
                preparsed.as_mut_ptr() as *mut std::ffi::c_void,
                &mut size,
            );
            if got == u32::MAX || size as usize > preparsed.len() {
                continue;
            }
            let mut caps = ffi::HIDP_CAPS {
                Usage: 0,
                UsagePage: 0,
                InputReportByteLength: 0,
                OutputReportByteLength: 0,
                FeatureReportByteLength: 0,
                NumberLinkCollectionNodes: 0,
                NumberInputButtonCaps: 0,
                NumberInputValueCaps: 0,
                NumberInputDataIndices: 0,
                NumberOutputButtonCaps: 0,
                NumberOutputValueCaps: 0,
                NumberOutputDataIndices: 0,
                NumberFeatureButtonCaps: 0,
                NumberFeatureValueCaps: 0,
                NumberFeatureDataIndices: 0,
            };
            if ffi::HidP_GetCaps(preparsed.as_ptr() as *const std::ffi::c_void, &mut caps) != 0 {
                continue;
            }
            if caps.UsagePage != usage_page || caps.Usage != usage {
                continue;
            }
            out.push(PinnedIdentity {
                vid,
                pid,
                usage_page: caps.UsagePage,
                usage: caps.Usage,
                container_id: container_id.clone(),
                interface_id: name,
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hub_hardware_id() {
        assert_eq!(
            vid_pid_from_hardware_id("HID\\VID_05AC&PID_029C"),
            Some((0x05AC, 0x029C))
        );
        assert!(is_known_hub(0x05AC, 0x029C));
        // Lowercase input normalises too.
        assert_eq!(
            vid_pid_from_hardware_id("hid\\vid_0c76&pid_1710&mi_00"),
            Some((0x0C76, 0x1710))
        );
        assert!(is_known_hub(0x0C76, 0x1710));
    }

    #[test]
    fn rejects_unknown_or_malformed_hardware_ids() {
        assert_eq!(
            vid_pid_from_hardware_id("HID\\VID_1234&PID_5678&COL01"),
            Some((0x1234, 0x5678))
        );
        assert!(!is_known_hub(0x1234, 0x5678));
        assert_eq!(vid_pid_from_hardware_id("HID\\VID_05AC"), None); // no PID
        assert_eq!(vid_pid_from_hardware_id("HID\\PID_029C"), None); // no VID
        assert_eq!(vid_pid_from_hardware_id("HID\\VID_ZZZZ&PID_029C"), None); // bad hex
        assert_eq!(vid_pid_from_hardware_id("keyboard"), None);
    }

    #[test]
    fn formats_container_guid_mixed_endian() {
        // {44332211-6655-8877-99AA-BBCCDDEEFF00} in on-disk byte order.
        let bytes = [
            0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE,
            0xFF, 0x00,
        ];
        assert_eq!(
            guid_to_string(&bytes),
            "44332211-6655-8877-99aa-bbccddeeff00"
        );
    }

    #[test]
    fn validates_setupapi_lengths() {
        for (required, capacity, expected) in [
            (0, 1024, None),
            (1, 1024, None),
            (1023, 1024, None),
            (1024, 1024, Some(512)),
            (1025, 1024, None),
        ] {
            assert_eq!(valid_utf16_bytes(required, capacity), expected);
        }
        for (required, expected) in [
            (0, None),
            (1, Some(1)),
            (MAX_INSTANCE_ID_CHARS as u32, Some(MAX_INSTANCE_ID_CHARS)),
            (MAX_INSTANCE_ID_CHARS as u32 + 1, None),
        ] {
            assert_eq!(valid_instance_length(required), expected);
        }
    }

    #[test]
    fn rejects_odd_utf16_and_truncated_lengths() {
        assert_eq!(valid_utf16_bytes(3, 4), None);
        assert_eq!(valid_utf16_bytes(6, 4), None);
    }

    #[test]
    fn pinned_identity_requires_exact_container_and_interface() {
        let pinned = PinnedIdentity {
            vid: 0x05ac,
            pid: 0x029c,
            usage_page: 1,
            usage: 6,
            container_id: "container-a".into(),
            interface_id: "HID\\A&MI_00".into(),
        };
        let observed = |container_id: &str, interface_id: &str| ObservedIdentity {
            vid: pinned.vid,
            pid: pinned.pid,
            usage_page: pinned.usage_page,
            usage: pinned.usage,
            container_id: Some(container_id.into()),
            interface_id: Some(interface_id.into()),
        };
        assert!(pinned_matches(
            &pinned,
            &observed("container-a", "HID\\A&MI_00")
        ));
        assert!(!pinned_matches(
            &pinned,
            &observed("container-b", "HID\\A&MI_00")
        ));
        assert!(!pinned_matches(
            &pinned,
            &observed("container-a", "HID\\A&MI_01")
        ));
    }
}
