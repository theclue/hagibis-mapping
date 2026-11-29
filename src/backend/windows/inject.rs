use crate::backend::traits::inject::Injector;
use crate::error::Error;

use super::ffi;

pub struct SendInputInjector;

impl SendInputInjector {
    pub fn new() -> Self {
        Self
    }
}

fn send_key(vk: u16, flags: u32) -> Result<(), Error> {
    let input = ffi::INPUT {
        type_: ffi::INPUT_KEYBOARD,
        u: ffi::INPUT_UNION {
            ki: ffi::KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let sent = unsafe { ffi::SendInput(1, &input, std::mem::size_of::<ffi::INPUT>() as i32) };
    if sent == 0 {
        return Err(Error::Inject(format!(
            "SendInput failed (key vk=0x{:04X} flags=0x{:08X})",
            vk, flags
        )));
    }
    Ok(())
}

/// NX_KEYTYPE → Windows VK mapping (codes verified against Microsoft's
/// "Virtual-Key Codes" table, Winuser.h, 2026-08-31):
///
/// ```text
///    0 SOUND_UP      → VK_VOLUME_UP        0xAF
///    1 SOUND_DOWN    → VK_VOLUME_DOWN      0xAE
///    7 MUTE          → VK_VOLUME_MUTE      0xAD
///   16 PLAY          → VK_MEDIA_PLAY_PAUSE 0xB3
///   17 NEXT          → VK_MEDIA_NEXT_TRACK 0xB0
///   18 PREVIOUS      → VK_MEDIA_PREV_TRACK 0xB1
/// ```
///
/// VK_MEDIA_STOP (0xB2), the browser keys (0xA6–0xAC: Back, Forward, Refresh,
/// Stop, Search, Favorites, Home) and the launch keys (0xB4–0xB7: Mail,
/// MediaSelect, App1, App2) are real Windows VKs declared in `ffi`, but no
/// NX_KEYTYPE value maps onto them — the config `key_type` space is Apple's.
///
/// Without a Windows VK (rejected with an explicit error): 2/3 brightness
/// (use SystemEvent subtype 53 — DXVA2), 4 caps-lock, 5 help, 6 power, 8/9
/// undefined, 10–12 contrast, 13 launch panel, 14 eject (use subtype 10),
/// 15 vid-mirror, 19/20 fast/rewind transport, 21–23 keyboard illumination.
pub(crate) fn media_vk(key_type: u8) -> Option<u16> {
    match key_type {
        0 => Some(ffi::VK_VOLUME_UP),
        1 => Some(ffi::VK_VOLUME_DOWN),
        7 => Some(ffi::VK_VOLUME_MUTE),
        16 => Some(ffi::VK_MEDIA_PLAY_PAUSE),
        17 => Some(ffi::VK_MEDIA_NEXT_TRACK),
        18 => Some(ffi::VK_MEDIA_PREV_TRACK),
        _ => None,
    }
}

impl Injector for SendInputInjector {
    fn inject_key(&self, vk: u16, down: bool) -> Result<(), Error> {
        let flags = if down { 0 } else { ffi::KEYEVENTF_KEYUP };
        send_key(vk, flags)
    }

    fn inject_key_combo(&self, vk: u16, modifiers: u8) -> Result<(), Error> {
        // 1. Press modifiers
        if modifiers & 1 != 0 {
            send_key(ffi::VK_CONTROL, 0)?;
        }
        if modifiers & 2 != 0 {
            send_key(ffi::VK_SHIFT, 0)?;
        }
        if modifiers & 4 != 0 {
            send_key(ffi::VK_MENU, 0)?;
        }
        if modifiers & 8 != 0 {
            send_key(ffi::VK_LWIN, 0)?;
        }

        // 2. Press and release main key
        send_key(vk, 0)?;
        send_key(vk, ffi::KEYEVENTF_KEYUP)?;

        // 3. Release modifiers (reverse order)
        if modifiers & 8 != 0 {
            send_key(ffi::VK_LWIN, ffi::KEYEVENTF_KEYUP)?;
        }
        if modifiers & 4 != 0 {
            send_key(ffi::VK_MENU, ffi::KEYEVENTF_KEYUP)?;
        }
        if modifiers & 2 != 0 {
            send_key(ffi::VK_SHIFT, ffi::KEYEVENTF_KEYUP)?;
        }
        if modifiers & 1 != 0 {
            send_key(ffi::VK_CONTROL, ffi::KEYEVENTF_KEYUP)?;
        }

        Ok(())
    }

    fn inject_media_key(&self, key_type: u8) -> Result<(), Error> {
        let Some(vk) = media_vk(key_type) else {
            return Err(Error::Inject(format!(
                "media key_type {key_type} has no Windows virtual-key \
                 equivalent (unsupported NX_KEYTYPE; brightness belongs to \
                 SystemEvent subtype 53, eject to subtype 10)"
            )));
        };
        send_key(vk, 0)?;
        send_key(vk, ffi::KEYEVENTF_KEYUP)?;
        Ok(())
    }

    fn inject_system_event(&self, subtype: u16, data: i32) -> Result<(), Error> {
        match subtype {
            // Brightness — WMI cascade (WmiMonitorBrightnessMethods, needed
            // for built-in laptop panels) deliberately NOT implemented: it
            // requires an IWbemServices COM client for a single code path,
            // out of proportion for this wave. TODO "WMI cascade: follow-up".
            // The DXVA2/DDC/CI path below covers external monitors.
            53 => super::brightness::adjust(data)?,
            // Eject — IOCTL_STORAGE_EJECT_MEDIA over the first CD-ROM drive.
            10 => super::eject::eject_media()?,
            // Sleep(11) / Restart(12) / Shutdown(13) all require
            // SE_SHUTDOWN_PRIVILEGE; reject explicitly rather than letting
            // the Win32 call fail silently.
            11 | 12 | 13 => {
                if !super::seize::ensure_shutdown_privilege() {
                    return Err(Error::Inject(format!(
                        "system event {subtype} requires SE_SHUTDOWN_PRIVILEGE, \
                         which this token does not hold — the binary embeds an \
                         asInvoker manifest, so run it elevated to allow \
                         sleep/restart/shutdown"
                    )));
                }
                match subtype {
                    11 => {
                        if !unsafe { ffi::SetSuspendState(false, false, false) } {
                            return Err(Error::Inject(format!(
                                "SetSuspendState failed (GetLastError={})",
                                unsafe { ffi::GetLastError() }
                            )));
                        }
                    }
                    _ => {
                        let flags = if subtype == 12 {
                            ffi::EWX_REBOOT | ffi::EWX_FORCE
                        } else {
                            ffi::EWX_SHUTDOWN | ffi::EWX_FORCE
                        };
                        let reason = ffi::SHTDN_REASON_MAJOR_OTHER
                            | ffi::SHTDN_REASON_MINOR_OTHER
                            | ffi::SHTDN_REASON_FLAG_PLANNED;
                        if unsafe { ffi::ExitWindowsEx(flags, reason) } == 0 {
                            return Err(Error::Inject(format!(
                                "ExitWindowsEx failed (GetLastError={})",
                                unsafe { ffi::GetLastError() }
                            )));
                        }
                    }
                }
            }
            _ => {
                return Err(Error::Inject(format!(
                    "system event subtype {} not supported on Windows",
                    subtype
                )));
            }
        }
        Ok(())
    }

    fn inject_mouse_move(&self, dx: f64, dy: f64) -> Result<(), Error> {
        let input = ffi::INPUT {
            type_: ffi::INPUT_MOUSE,
            u: ffi::INPUT_UNION {
                mi: ffi::MOUSEINPUT {
                    dx: dx as i32,
                    dy: dy as i32,
                    mouseData: 0,
                    dwFlags: ffi::MOUSEEVENTF_MOVE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let sent = unsafe { ffi::SendInput(1, &input, std::mem::size_of::<ffi::INPUT>() as i32) };
        if sent == 0 {
            return Err(Error::Inject("SendInput failed (mouse move)".into()));
        }
        Ok(())
    }

    fn inject_mouse_click(&self, btn: u8, _x: Option<f64>, _y: Option<f64>) -> Result<(), Error> {
        let (down_flag, up_flag) = match btn {
            1 => (ffi::MOUSEEVENTF_LEFTDOWN, ffi::MOUSEEVENTF_LEFTUP),
            2 => (ffi::MOUSEEVENTF_RIGHTDOWN, ffi::MOUSEEVENTF_RIGHTUP),
            3 => (ffi::MOUSEEVENTF_MIDDLEDOWN, ffi::MOUSEEVENTF_MIDDLEUP),
            _ => return Err(Error::Inject(format!("unknown mouse button: {}", btn))),
        };

        let input_down = ffi::INPUT {
            type_: ffi::INPUT_MOUSE,
            u: ffi::INPUT_UNION {
                mi: ffi::MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: down_flag,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let sent_down =
            unsafe { ffi::SendInput(1, &input_down, std::mem::size_of::<ffi::INPUT>() as i32) };
        if sent_down == 0 {
            return Err(Error::Inject("SendInput failed (mouse down)".into()));
        }

        let input_up = ffi::INPUT {
            type_: ffi::INPUT_MOUSE,
            u: ffi::INPUT_UNION {
                mi: ffi::MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: up_flag,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let sent_up =
            unsafe { ffi::SendInput(1, &input_up, std::mem::size_of::<ffi::INPUT>() as i32) };
        if sent_up == 0 {
            return Err(Error::Inject("SendInput failed (mouse up)".into()));
        }

        Ok(())
    }

    fn inject_mouse_scroll(&self, dx: f64, dy: f64) -> Result<(), Error> {
        // Vertical scroll (WHEEL)
        if dy != 0.0 {
            let input = ffi::INPUT {
                type_: ffi::INPUT_MOUSE,
                u: ffi::INPUT_UNION {
                    mi: ffi::MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        // Cast through i32 first: `(dy * 120.0) as u32` would
                        // saturate to 0 for negative deltas, breaking scroll
                        // down. The i32 cast preserves the two's-complement
                        // bit pattern that MOUSEEVENTF_WHEEL expects.
                        mouseData: (dy * 120.0) as i32 as u32, // WHEEL_DELTA = 120
                        dwFlags: ffi::MOUSEEVENTF_WHEEL,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            let sent =
                unsafe { ffi::SendInput(1, &input, std::mem::size_of::<ffi::INPUT>() as i32) };
            if sent == 0 {
                return Err(Error::Inject("SendInput failed (wheel)".into()));
            }
        }
        // Horizontal scroll (HWHEEL) — Vista+
        if dx != 0.0 {
            let input = ffi::INPUT {
                type_: ffi::INPUT_MOUSE,
                u: ffi::INPUT_UNION {
                    mi: ffi::MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: (dx * 120.0) as i32 as u32,
                        dwFlags: ffi::MOUSEEVENTF_HWHEEL,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            let sent =
                unsafe { ffi::SendInput(1, &input, std::mem::size_of::<ffi::INPUT>() as i32) };
            if sent == 0 {
                return Err(Error::Inject("SendInput failed (hwheel)".into()));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::windows::brightness;

    #[test]
    fn media_vk_matches_windows_virtual_key_codes() {
        // Codes verified against Microsoft Winuser.h "Virtual-Key Codes".
        assert_eq!(media_vk(0), Some(0xAF)); // VK_VOLUME_UP
        assert_eq!(media_vk(1), Some(0xAE)); // VK_VOLUME_DOWN
        assert_eq!(media_vk(7), Some(0xAD)); // VK_VOLUME_MUTE
        assert_eq!(media_vk(16), Some(0xB3)); // VK_MEDIA_PLAY_PAUSE
        assert_eq!(media_vk(17), Some(0xB0)); // VK_MEDIA_NEXT_TRACK
        assert_eq!(media_vk(18), Some(0xB1)); // VK_MEDIA_PREV_TRACK
    }

    #[test]
    fn media_vk_rejects_types_without_windows_equivalent() {
        // Brightness (handled via SystemEvent 53), eject (subtype 10),
        // transport (19/20), illumination (21–23), contrast (10–12), etc.
        for kt in [
            2usize, 3, 4, 5, 6, 8, 9, 10, 11, 12, 13, 14, 15, 19, 20, 21, 22, 23,
        ] {
            assert_eq!(media_vk(kt as u8), None, "key_type {kt} must be rejected");
        }
    }

    #[test]
    fn brightness_step_is_ten_percent_of_range() {
        assert_eq!(brightness::next_brightness(0, 50, 100, true), Some(60));
        assert_eq!(brightness::next_brightness(0, 50, 100, false), Some(40));
        assert_eq!(brightness::next_brightness(0, 100, 100, true), None);
        assert_eq!(brightness::next_brightness(0, 0, 100, false), None);
        // Narrow ranges still move by at least one unit.
        assert_eq!(brightness::next_brightness(0, 5, 10, true), Some(6));
    }
}
