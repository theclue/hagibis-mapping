use super::keycode::{ConsumerBits, KeyCode};
use super::report::{ConsumerReport, KeyboardReport, MediaKeysReport, Report};

/// A keycode slot is usable only when it is non-zero and not one of the HID
/// keyboard-page error indicators: 0x01 = ErrorRollOver (too many keys),
/// 0x02 = POSTFail, 0x03 = ErrorUndefined. These are status codes, not keys,
/// and must never reach the key mapper.
fn is_valid_keycode(b: u8) -> bool {
    b != 0 && !(0x01..=0x03).contains(&b)
}

/// Parse a raw HID input report buffer into a typed [`Report`].
///
/// The buffer includes the report ID byte when present (Interface 2).
/// Interfaces 0 and 1 have no report ID.
pub fn parse(data: &[u8], report_id: u32, _report_len: usize) -> Report {
    if data.is_empty() {
        return Report::Unknown;
    }

    match report_id {
        // ── Vendor data (0x3F) ───────────────────────────────────────────
        0x3F => Report::Vendor,

        // ── Interface 2 media keys (0x52) ─────────────────────────────────
        0x52 => {
            if data.len() >= 2 {
                let b = data[1];
                Report::MediaKeys(MediaKeysReport {
                    play: b & 0x01 != 0,
                    fast_forward: b & 0x02 != 0,
                    rewind: b & 0x04 != 0,
                    next_track: b & 0x08 != 0,
                    prev_track: b & 0x10 != 0,
                })
            } else {
                Report::Unknown
            }
        }

        // ── Interface 2 composite keyboard (0x01) ─────────────────────────
        0x01 => {
            if data.len() >= 9 {
                let modifier = data[1];
                let keycodes: Vec<KeyCode> = data[3..9]
                    .iter()
                    .copied()
                    .filter(|&b| is_valid_keycode(b))
                    .map(KeyCode)
                    .collect();
                Report::Keyboard(KeyboardReport { modifier, keycodes })
            } else {
                Report::Unknown
            }
        }

        // ── No report ID — distinguish by byte length ─────────────────────
        0 => {
            if data.len() >= 8 {
                // Interface 0 keyboard (8 bytes)
                let modifier = data[0];
                let keycodes: Vec<KeyCode> = data[2..8]
                    .iter()
                    .copied()
                    .filter(|&b| is_valid_keycode(b))
                    .map(KeyCode)
                    .collect();
                Report::Keyboard(KeyboardReport { modifier, keycodes })
            } else if data.len() >= 4 {
                // Interface 1 / audio chip consumer (4 bytes)
                Report::Consumer(ConsumerReport {
                    bits: ConsumerBits(data[0]),
                })
            } else {
                Report::Unknown
            }
        }

        _ => Report::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_buffer() {
        assert_eq!(parse(&[], 0, 0), Report::Unknown);
    }

    #[test]
    fn report_id_vendor() {
        assert_eq!(parse(&[0x3F], 0x3F, 1), Report::Vendor);
    }

    #[test]
    fn report_id_unknown() {
        assert_eq!(parse(&[0x99], 0x99, 1), Report::Unknown);
    }

    #[test]
    fn if0_keyboard_no_modifiers() {
        // Interface 0: 8 bytes, no report ID
        // Byte 0 = modifier, bytes 2-7 = keycodes
        let data = [0x00, 0x00, 0x0F, 0x00, 0x00, 0x00, 0x00, 0x00];
        if let Report::Keyboard(kb) = parse(&data, 0, 8) {
            assert_eq!(kb.modifier, 0);
            assert_eq!(kb.keycodes.len(), 1);
            assert_eq!(kb.keycodes[0].0, 0x0F);
        } else {
            panic!("expected Keyboard");
        }
    }

    #[test]
    fn if0_keyboard_with_modifiers() {
        let data = [0x09, 0x00, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00];
        if let Report::Keyboard(kb) = parse(&data, 0, 8) {
            assert_eq!(kb.modifier, 0x09);
            assert_eq!(kb.keycodes[0].0, 0x14);
        } else {
            panic!("expected Keyboard");
        }
    }

    #[test]
    fn if0_keyboard_no_keys_pressed() {
        let data = [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        if let Report::Keyboard(kb) = parse(&data, 0, 8) {
            assert_eq!(kb.modifier, 0);
            assert!(kb.keycodes.is_empty());
        } else {
            panic!("expected Keyboard");
        }
    }

    #[test]
    fn if1_consumer_vol_up() {
        let data = [ConsumerBits::VOL_UP, 0x00, 0x00, 0x00];
        if let Report::Consumer(c) = parse(&data, 0, 4) {
            assert!(c.bits.has_vol_up());
            assert!(!c.bits.has_vol_down());
        } else {
            panic!("expected Consumer");
        }
    }

    #[test]
    fn if1_consumer_mute() {
        let data = [ConsumerBits::MUTE, 0x00, 0x00, 0x00];
        if let Report::Consumer(c) = parse(&data, 0, 4) {
            assert!(c.bits.has_mute());
        } else {
            panic!("expected Consumer");
        }
    }

    #[test]
    fn if1_consumer_play_pause() {
        let data = [ConsumerBits::PLAY, 0x00, 0x00, 0x00];
        if let Report::Consumer(c) = parse(&data, 0, 4) {
            assert!(c.bits.has_play_pause());
        } else {
            panic!("expected Consumer");
        }
    }

    #[test]
    fn if2_media_keys_play() {
        let data = [0x52, 0x01];
        if let Report::MediaKeys(mk) = parse(&data, 0x52, 2) {
            assert!(mk.play);
            assert!(!mk.fast_forward);
        } else {
            panic!("expected MediaKeys");
        }
    }

    #[test]
    fn if2_media_keys_next_prev() {
        let data = [0x52, 0x18];
        if let Report::MediaKeys(mk) = parse(&data, 0x52, 2) {
            assert!(mk.next_track);
            assert!(mk.prev_track);
            assert!(!mk.play);
        } else {
            panic!("expected MediaKeys");
        }
    }

    #[test]
    fn if2_keyboard_composite() {
        // Report ID 0x01, 10 bytes
        // Byte 1 = modifier, bytes 3-9 = keycodes
        let data = [0x01, 0x08, 0x00, 0x46, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        if let Report::Keyboard(kb) = parse(&data, 0x01, 10) {
            assert_eq!(kb.modifier, 0x08);
            assert_eq!(kb.keycodes.len(), 1);
            assert_eq!(kb.keycodes[0].0, 0x46);
        } else {
            panic!("expected Keyboard in interface 2");
        }
    }

    // ── Truncated buffers ────────────────────────────────────────────────

    #[test]
    fn media_keys_truncated_buffer_is_unknown() {
        // Report ID 0x52 needs ≥2 bytes (report id + flag byte).
        assert_eq!(parse(&[0x52], 0x52, 2), Report::Unknown);
    }

    #[test]
    fn composite_keyboard_truncated_buffer_is_unknown() {
        // Report ID 0x01 needs ≥9 bytes.
        assert_eq!(parse(&[0x01, 0x08, 0x00, 0x46], 0x01, 9), Report::Unknown);
    }

    // ── Boundary lengths ─────────────────────────────────────────────────

    #[test]
    fn media_keys_exact_boundary_length() {
        // Exactly 2 bytes is the boundary for report ID 0x52.
        let data = [0x52, 0x02];
        if let Report::MediaKeys(mk) = parse(&data, 0x52, 2) {
            assert!(mk.fast_forward);
            assert!(!mk.play);
        } else {
            panic!("expected MediaKeys at exact boundary");
        }
    }

    #[test]
    fn composite_keyboard_exact_boundary_length() {
        // Exactly 9 bytes is the boundary for report ID 0x01.
        let data = [0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        if let Report::Keyboard(kb) = parse(&data, 0x01, 9) {
            assert_eq!(kb.modifier, 0);
            assert!(kb.keycodes.is_empty());
        } else {
            panic!("expected Keyboard at exact boundary");
        }
    }

    // ── Rollover (6 simultaneous keys) ───────────────────────────────────

    #[test]
    fn if0_keyboard_rollover_six_keys() {
        let data = [0x00, 0x00, 0x0F, 0x14, 0x46, 0x20, 0x0A, 0x0B];
        if let Report::Keyboard(kb) = parse(&data, 0, 8) {
            assert_eq!(kb.keycodes.len(), 6);
        } else {
            panic!("expected Keyboard with 6 keys");
        }
    }

    // ── HID error/status codes are filtered out ──────────────────────────

    #[test]
    fn if0_keyboard_error_rollover_code_filtered() {
        // All six slots filled with 0x01 (ErrorRollOver) → no keycodes.
        let data = [0x00, 0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01];
        if let Report::Keyboard(kb) = parse(&data, 0, 8) {
            assert!(kb.keycodes.is_empty());
        } else {
            panic!("expected Keyboard");
        }
    }

    #[test]
    fn if0_keyboard_postfail_and_undefined_filtered() {
        // 0x02 (POSTFail) and 0x03 (ErrorUndefined) are status codes too.
        let data = [0x00, 0x00, 0x02, 0x03, 0x0F, 0x00, 0x00, 0x00];
        if let Report::Keyboard(kb) = parse(&data, 0, 8) {
            assert_eq!(kb.keycodes, vec![KeyCode(0x0F)]);
        } else {
            panic!("expected Keyboard");
        }
    }

    #[test]
    fn if2_composite_error_codes_filtered() {
        let data = [0x01, 0x00, 0x00, 0x01, 0x02, 0x03, 0x46, 0x00, 0x00, 0x00];
        if let Report::Keyboard(kb) = parse(&data, 0x01, 10) {
            assert_eq!(kb.keycodes, vec![KeyCode(0x46)]);
        } else {
            panic!("expected Keyboard");
        }
    }

    // ── data.len() != report_len (length heuristic for report ID 0) ─────

    #[test]
    fn report_id_zero_length_heuristic() {
        // 8+ bytes → keyboard; 4..7 bytes → consumer; <4 → unknown.
        // The _report_len parameter is intentionally unused by the parser.
        assert!(matches!(parse(&[0x00; 8], 0, 999), Report::Keyboard(_)));
        assert!(matches!(
            parse(&[0x01, 0x00, 0x00, 0x00], 0, 999),
            Report::Consumer(_)
        ));
        assert!(matches!(
            parse(&[0x01, 0x00, 0x00, 0x00, 0x00], 0, 999),
            Report::Consumer(_)
        ));
        assert_eq!(parse(&[0x01, 0x00, 0x00], 0, 999), Report::Unknown);
    }
}
