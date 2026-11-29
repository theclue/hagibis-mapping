use std::collections::HashSet;

use crate::backend::Injector;
use crate::config::ButtonMappingSet;
use crate::engine::injector_util;
use crate::engine::key_mapper::ConfigKeyMapper;
use crate::error::Error;
use crate::hid::{KeyCode, KeyboardReport};
use crate::log_debug;
use crate::log_warn;

/// Tracks keyboard state and dispatches key-down / key-up events.
pub struct KeyboardHandler {
    pressed: HashSet<KeyCode>,
}

impl KeyboardHandler {
    pub fn new() -> Self {
        Self {
            pressed: HashSet::new(),
        }
    }

    pub fn handle(
        &mut self,
        report: &KeyboardReport,
        mapping: &ButtonMappingSet,
        injector: &dyn Injector,
    ) -> Result<(), Error> {
        let new_keys: HashSet<KeyCode> = report.keycodes.iter().copied().collect();

        log_debug!(
            "keyboard",
            "mod=0x{:02X} prev={:?} now={:?}",
            report.modifier,
            self.pressed,
            new_keys
        );

        for kc in new_keys.difference(&self.pressed) {
            if let Some(event) = ConfigKeyMapper::map_keycode(*kc, mapping) {
                if let Err(e) = injector_util::fire(event, injector) {
                    log_warn!("keyboard", "fire error for {:?}: {}", kc, e);
                }
            }
        }

        self.pressed = new_keys;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ButtonMappingSet, TargetEvent};
    use crate::engine::test_util::{Call, MockInjector};
    use crate::hid::KeyCode;

    fn media(key_type: u8) -> TargetEvent {
        TargetEvent::MediaKey {
            key_type,
            label: "".into(),
        }
    }

    fn mapping() -> ButtonMappingSet {
        ButtonMappingSet {
            button_top_left: Some(media(0)),
            button_top_left_hold: Some(media(1)),
            button_bottom_right: Some(media(2)),
            button_bottom_right_hold: Some(media(3)),
            play_pause: None,
            knob_cw: None,
            knob_ccw: None,
            knob_click: None,
        }
    }

    fn report(keycodes: &[KeyCode]) -> KeyboardReport {
        KeyboardReport {
            modifier: 0,
            keycodes: keycodes.to_vec(),
        }
    }

    #[test]
    fn key_down_fires_once_and_hold_does_not_refire() {
        let injector = MockInjector::new();
        let mapping = mapping();
        let mut handler = KeyboardHandler::new();

        handler
            .handle(&report(&[KeyCode::BTN_TOP_LEFT]), &mapping, &injector)
            .unwrap();
        assert_eq!(injector.calls(), vec![Call::Media { key_type: 0 }]);

        // Hold: same key still reported → no re-fire.
        handler
            .handle(&report(&[KeyCode::BTN_TOP_LEFT]), &mapping, &injector)
            .unwrap();
        assert_eq!(injector.calls().len(), 1);
    }

    #[test]
    fn key_up_does_not_fire() {
        let injector = MockInjector::new();
        let mapping = mapping();
        let mut handler = KeyboardHandler::new();

        handler
            .handle(&report(&[KeyCode::BTN_TOP_LEFT]), &mapping, &injector)
            .unwrap();
        assert_eq!(injector.calls().len(), 1);

        // Key-up: empty keycode set.
        handler.handle(&report(&[]), &mapping, &injector).unwrap();
        assert_eq!(injector.calls().len(), 1);
    }

    #[test]
    fn rollover_fires_only_newly_pressed_key() {
        let injector = MockInjector::new();
        let mapping = mapping();
        let mut handler = KeyboardHandler::new();

        // Press the top-left button.
        handler
            .handle(&report(&[KeyCode::BTN_TOP_LEFT]), &mapping, &injector)
            .unwrap();
        assert_eq!(injector.calls(), vec![Call::Media { key_type: 0 }]);

        // While holding top-left, also press top-left-hold: only the new key fires.
        handler
            .handle(
                &report(&[KeyCode::BTN_TOP_LEFT, KeyCode::BTN_TOP_LEFT_HOLD]),
                &mapping,
                &injector,
            )
            .unwrap();
        assert_eq!(
            injector.calls(),
            vec![Call::Media { key_type: 0 }, Call::Media { key_type: 1 },]
        );
    }

    #[test]
    fn unknown_keycode_ignored() {
        let injector = MockInjector::new();
        let mapping = mapping();
        let mut handler = KeyboardHandler::new();

        handler
            .handle(&report(&[KeyCode(0x99)]), &mapping, &injector)
            .unwrap();
        assert!(injector.calls().is_empty());
    }
}
