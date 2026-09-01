use super::keycode::{ConsumerBits, KeyCode};

/// A parsed keyboard report from Interface 0 or Interface 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyboardReport {
    /// HID modifier byte (bitmask: Ctrl, Shift, Alt, GUI)
    pub modifier: u8,
    /// Currently pressed keycodes (up to 6 simultaneous, 0x00 = no key)
    pub keycodes: Vec<KeyCode>,
}

/// A parsed consumer report from Interface 1 (knob) or audio chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsumerReport {
    pub bits: ConsumerBits,
}

/// Media key flags from report ID 0x52.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaKeysReport {
    pub play: bool,
    pub fast_forward: bool,
    pub rewind: bool,
    pub next_track: bool,
    pub prev_track: bool,
}

/// All possible HID input report types received from the hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Report {
    Keyboard(KeyboardReport),
    Consumer(ConsumerReport),
    MediaKeys(MediaKeysReport),
    /// Vendor-defined (report ID 0x3F) — ignored.
    Vendor,
    /// Unsupported or unknown format.
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_report_eq() {
        let a = KeyboardReport {
            modifier: 0,
            keycodes: vec![KeyCode(0x0F)],
        };
        let b = KeyboardReport {
            modifier: 0,
            keycodes: vec![KeyCode(0x0F)],
        };
        let c = KeyboardReport {
            modifier: 0,
            keycodes: vec![KeyCode(0x14)],
        };
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn consumer_report_eq() {
        assert_eq!(
            ConsumerReport {
                bits: ConsumerBits(0x01)
            },
            ConsumerReport {
                bits: ConsumerBits(0x01)
            }
        );
        assert_ne!(
            ConsumerReport {
                bits: ConsumerBits(0x01)
            },
            ConsumerReport {
                bits: ConsumerBits(0x02)
            }
        );
    }

    #[test]
    fn media_keys_report_default_all_false() {
        let mk = MediaKeysReport::default();
        assert!(!mk.play);
        assert!(!mk.fast_forward);
        assert!(!mk.rewind);
        assert!(!mk.next_track);
        assert!(!mk.prev_track);
    }

    #[test]
    fn media_keys_report_eq() {
        let a = MediaKeysReport {
            play: true,
            ..Default::default()
        };
        let b = MediaKeysReport {
            play: true,
            ..Default::default()
        };
        let c = MediaKeysReport {
            play: false,
            ..Default::default()
        };
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn report_variants_eq() {
        assert_eq!(Report::Vendor, Report::Vendor);
        assert_eq!(Report::Unknown, Report::Unknown);
        assert_ne!(Report::Vendor, Report::Unknown);

        let kb = Report::Keyboard(KeyboardReport {
            modifier: 0,
            keycodes: vec![],
        });
        let cons = Report::Consumer(ConsumerReport {
            bits: ConsumerBits(0x01),
        });
        assert_ne!(kb, cons);
    }
}
