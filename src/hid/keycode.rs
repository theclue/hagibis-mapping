/// USB HID keyboard keycodes (keyboard page 0x07).
///
/// Only the codes emitted by our specific hub are listed here.
/// Full table: https://www.usb.org/sites/default/files/hut1_21.pdf
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyCode(pub u8);

impl KeyCode {
    /// Top-left button, short press
    pub const BTN_TOP_LEFT: Self = Self(0x0F);
    /// Top-left button, hold (>500ms)
    pub const BTN_TOP_LEFT_HOLD: Self = Self(0x14);
    /// Bottom-right button, short press
    pub const BTN_BOTTOM_RIGHT: Self = Self(0x46);
    /// Bottom-right button, hold (>500ms)
    pub const BTN_BOTTOM_RIGHT_HOLD: Self = Self(0x20);
}

/// Consumer page bits (page 0x0C) — used by knob and audio chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsumerBits(pub u8);

impl ConsumerBits {
    /// Named bit masks for the consumer controls the hub emits.
    pub const VOL_UP: u8 = 0x01;
    pub const VOL_DOWN: u8 = 0x02;
    pub const MUTE: u8 = 0x04;
    pub const PLAY: u8 = 0x40;

    pub fn has_vol_up(&self) -> bool {
        self.0 & Self::VOL_UP != 0
    }
    pub fn has_vol_down(&self) -> bool {
        self.0 & Self::VOL_DOWN != 0
    }
    pub fn has_mute(&self) -> bool {
        self.0 & Self::MUTE != 0
    }
    pub fn has_play_pause(&self) -> bool {
        self.0 & Self::PLAY != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn consumer_bits_vol_up() {
        assert!(ConsumerBits(0x01).has_vol_up());
        assert!(!ConsumerBits(0x01).has_vol_down());
        assert!(!ConsumerBits(0x01).has_mute());
        assert!(!ConsumerBits(0x01).has_play_pause());
    }

    #[test]
    fn consumer_bits_vol_down() {
        assert!(ConsumerBits(0x02).has_vol_down());
        assert!(!ConsumerBits(0x02).has_vol_up());
    }

    #[test]
    fn consumer_bits_mute() {
        assert!(ConsumerBits(0x04).has_mute());
        assert!(!ConsumerBits(0x04).has_play_pause());
    }

    #[test]
    fn consumer_bits_play_pause() {
        assert!(ConsumerBits(0x40).has_play_pause());
        assert!(!ConsumerBits(0x40).has_mute());
    }

    #[test]
    fn consumer_bits_combined() {
        let bits = ConsumerBits(0x01 | 0x02 | 0x04 | 0x40);
        assert!(bits.has_vol_up());
        assert!(bits.has_vol_down());
        assert!(bits.has_mute());
        assert!(bits.has_play_pause());
    }

    #[test]
    fn consumer_bits_zero_all_false() {
        let bits = ConsumerBits(0x00);
        assert!(!bits.has_vol_up());
        assert!(!bits.has_vol_down());
        assert!(!bits.has_mute());
        assert!(!bits.has_play_pause());
    }

    #[test]
    fn consumer_bit_masks_have_expected_values() {
        assert_eq!(ConsumerBits::VOL_UP, 0x01);
        assert_eq!(ConsumerBits::VOL_DOWN, 0x02);
        assert_eq!(ConsumerBits::MUTE, 0x04);
        assert_eq!(ConsumerBits::PLAY, 0x40);
        // Masks are single bits and disjoint.
        let all = ConsumerBits::VOL_UP
            | ConsumerBits::VOL_DOWN
            | ConsumerBits::MUTE
            | ConsumerBits::PLAY;
        assert_eq!(all.count_ones(), 4);
    }

    #[test]
    fn keycode_constants_have_expected_values() {
        assert_eq!(KeyCode::BTN_TOP_LEFT.0, 0x0F);
        assert_eq!(KeyCode::BTN_TOP_LEFT_HOLD.0, 0x14);
        assert_eq!(KeyCode::BTN_BOTTOM_RIGHT.0, 0x46);
        assert_eq!(KeyCode::BTN_BOTTOM_RIGHT_HOLD.0, 0x20);
    }

    #[test]
    fn keycode_is_hashable_and_eq() {
        let mut set = HashSet::new();
        set.insert(KeyCode::BTN_TOP_LEFT);
        // Equal keycodes dedupe.
        set.insert(KeyCode(0x0F));
        assert_eq!(set.len(), 1);
        assert!(set.contains(&KeyCode::BTN_TOP_LEFT));
        // A distinct code is a separate entry.
        set.insert(KeyCode::BTN_BOTTOM_RIGHT);
        assert_eq!(set.len(), 2);
    }
}
