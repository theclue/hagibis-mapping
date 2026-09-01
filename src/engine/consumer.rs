use crate::backend::Injector;
use crate::config::ButtonMappingSet;
use crate::engine::injector_util;
use crate::error::Error;
use crate::hid::ConsumerReport;
use crate::log_debug;
use crate::log_warn;

/// Tracks consumer report state and dispatches button events.
pub struct ConsumerHandler {
    last: u8,
}

impl ConsumerHandler {
    pub fn new() -> Self {
        Self { last: 0 }
    }

    pub fn handle(
        &mut self,
        report: &ConsumerReport,
        mapping: &ButtonMappingSet,
        injector: &dyn Injector,
    ) -> Result<(), Error> {
        let curr = report.bits.0;
        let prev = self.last;

        log_debug!("consumer", "bits prev=0x{:02X} curr=0x{:02X}", prev, curr);

        // Vol+ (0x01) — absolute, held while turning
        if Self::edge(prev, curr, 0x01) {
            if let Some(event) = &mapping.knob_cw {
                if let Err(e) = injector_util::fire(event, injector) {
                    log_warn!("consumer", "knob_cw fire error: {}", e);
                }
            }
        }
        // Vol- (0x02) — absolute
        if Self::edge(prev, curr, 0x02) {
            if let Some(event) = &mapping.knob_ccw {
                if let Err(e) = injector_util::fire(event, injector) {
                    log_warn!("consumer", "knob_ccw fire error: {}", e);
                }
            }
        }
        // Mute (0x04) — tap on rising edge
        if Self::edge(prev, curr, 0x04) {
            if let Some(event) = &mapping.knob_click {
                if let Err(e) = injector_util::fire(event, injector) {
                    log_warn!("consumer", "knob_click fire error: {}", e);
                }
            }
        }
        // Play/Pause (0x40) — tap on press
        if Self::edge(prev, curr, 0x40) {
            if let Some(event) = &mapping.play_pause {
                if let Err(e) = injector_util::fire(event, injector) {
                    log_warn!("consumer", "play_pause fire error: {}", e);
                }
            }
        }

        self.last = curr;
        Ok(())
    }

    fn edge(prev: u8, curr: u8, mask: u8) -> bool {
        curr & mask != 0 && prev & mask == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ButtonMappingSet, TargetEvent};
    use crate::engine::test_util::{Call, MockInjector};
    use crate::hid::keycode::ConsumerBits;

    fn media(key_type: u8) -> TargetEvent {
        TargetEvent::MediaKey {
            key_type,
            label: "".into(),
        }
    }

    fn mapping(
        knob_cw: Option<TargetEvent>,
        knob_ccw: Option<TargetEvent>,
        knob_click: Option<TargetEvent>,
        play_pause: Option<TargetEvent>,
    ) -> ButtonMappingSet {
        ButtonMappingSet {
            knob_cw,
            knob_ccw,
            knob_click,
            play_pause,
            button_top_left: None,
            button_top_left_hold: None,
            button_bottom_right: None,
            button_bottom_right_hold: None,
        }
    }

    fn report(bits: u8) -> ConsumerReport {
        ConsumerReport {
            bits: ConsumerBits(bits),
        }
    }

    #[test]
    fn rising_edge_fires_once_then_hold_does_not_refire() {
        let injector = MockInjector::new();
        let mapping = mapping(Some(media(0)), None, None, None);
        let mut handler = ConsumerHandler::new();

        handler.handle(&report(0x01), &mapping, &injector).unwrap();
        assert_eq!(injector.calls(), vec![Call::Media { key_type: 0 }]);

        // Hold: same bit still set → no re-fire.
        handler.handle(&report(0x01), &mapping, &injector).unwrap();
        assert_eq!(injector.calls().len(), 1);

        // Release → still nothing.
        handler.handle(&report(0x00), &mapping, &injector).unwrap();
        assert_eq!(injector.calls().len(), 1);

        // New press → fires again.
        handler.handle(&report(0x01), &mapping, &injector).unwrap();
        assert_eq!(injector.calls().len(), 2);
    }

    #[test]
    fn multiple_bits_fire_respective_mappings() {
        let injector = MockInjector::new();
        let mapping = mapping(
            Some(media(0)),  // knob_cw  → Vol+  (bit 0x01)
            Some(media(1)),  // knob_ccw → Vol-  (bit 0x02)
            Some(media(7)),  // knob_click → Mute (bit 0x04)
            Some(media(16)), // play_pause → Play (bit 0x40)
        );
        let mut handler = ConsumerHandler::new();

        handler
            .handle(&report(0x01 | 0x02 | 0x04 | 0x40), &mapping, &injector)
            .unwrap();

        let mut calls = injector.calls();
        calls.sort_by_key(|c| match c {
            Call::Media { key_type } => *key_type,
            _ => 255,
        });
        assert_eq!(
            calls,
            vec![
                Call::Media { key_type: 0 },
                Call::Media { key_type: 1 },
                Call::Media { key_type: 7 },
                Call::Media { key_type: 16 },
            ]
        );
    }

    #[test]
    fn unknown_bit_ignored() {
        let injector = MockInjector::new();
        let mapping = mapping(Some(media(0)), None, None, None);
        let mut handler = ConsumerHandler::new();

        // 0x10 is not mapped to any consumer action.
        handler.handle(&report(0x10), &mapping, &injector).unwrap();
        assert!(injector.calls().is_empty());
    }

    #[test]
    fn none_mapping_produces_no_call() {
        let injector = MockInjector::new();
        let mapping = mapping(None, None, None, None);
        let mut handler = ConsumerHandler::new();

        handler.handle(&report(0x01), &mapping, &injector).unwrap();
        assert!(injector.calls().is_empty());
    }
}
