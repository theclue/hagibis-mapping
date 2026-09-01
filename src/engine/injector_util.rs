use crate::backend::Injector;
use crate::config::{TargetEvent, combo};
use crate::error::Error;
use crate::log_debug;

/// Execute a [`TargetEvent`] via the given injector.
pub fn fire(event: &TargetEvent, injector: &dyn Injector) -> Result<(), Error> {
    log_debug!("inject", "{:?}", event);
    match event {
        TargetEvent::Keyboard { binding, .. } => {
            let parsed = combo::parse_combo(binding)
                .ok_or_else(|| Error::Config(format!("invalid binding: {}", binding)))?;
            if parsed.modifiers != 0 {
                injector.inject_key_combo(parsed.vk, parsed.modifiers)?;
            } else {
                injector.inject_key(parsed.vk, true)?;
                injector.inject_key(parsed.vk, false)?;
            }
        }
        TargetEvent::MediaKey { key_type, .. } => {
            injector.inject_media_key(*key_type)?;
        }
        TargetEvent::SystemEvent { subtype, data, .. } => {
            injector.inject_system_event(*subtype, *data)?;
        }
        TargetEvent::MouseMove { dx, dy, .. } => {
            injector.inject_mouse_move(*dx, *dy)?;
        }
        TargetEvent::MouseClick { button, x, y, .. } => {
            injector.inject_mouse_click(*button, *x, *y)?;
        }
        TargetEvent::MouseScroll { dx, dy, .. } => {
            injector.inject_mouse_scroll(*dx, *dy)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TargetEvent;
    use crate::config::combo::parse_combo;
    use crate::engine::test_util::{Call, MockInjector};

    #[test]
    fn fire_keyboard_single_key_presses_and_releases() {
        let injector = MockInjector::new();
        let event = TargetEvent::Keyboard {
            binding: "A".into(),
            label: "".into(),
        };
        fire(&event, &injector).unwrap();

        let vk = parse_combo("A").unwrap().vk;
        assert_eq!(
            injector.calls(),
            vec![Call::Key { vk, down: true }, Call::Key { vk, down: false }]
        );
    }

    #[test]
    fn fire_keyboard_combo_uses_inject_key_combo() {
        let injector = MockInjector::new();
        let event = TargetEvent::Keyboard {
            binding: "Ctrl+Q".into(),
            label: "".into(),
        };
        fire(&event, &injector).unwrap();

        let vk = parse_combo("Ctrl+Q").unwrap().vk;
        assert_eq!(injector.calls(), vec![Call::Combo { vk, modifiers: 1 }]);
    }

    #[test]
    fn fire_media_key() {
        let injector = MockInjector::new();
        let event = TargetEvent::MediaKey {
            key_type: 16,
            label: "".into(),
        };
        fire(&event, &injector).unwrap();

        assert_eq!(injector.calls(), vec![Call::Media { key_type: 16 }]);
    }

    #[test]
    fn fire_system_event() {
        let injector = MockInjector::new();
        let event = TargetEvent::SystemEvent {
            subtype: 11,
            data: 0,
            label: "".into(),
        };
        fire(&event, &injector).unwrap();

        assert_eq!(
            injector.calls(),
            vec![Call::System {
                subtype: 11,
                data: 0
            }]
        );
    }

    #[test]
    fn fire_mouse_move() {
        let injector = MockInjector::new();
        let event = TargetEvent::MouseMove {
            dx: 10.0,
            dy: -5.0,
            label: "".into(),
        };
        fire(&event, &injector).unwrap();

        assert_eq!(
            injector.calls(),
            vec![Call::MouseMove { dx: 10.0, dy: -5.0 }]
        );
    }

    #[test]
    fn fire_mouse_click_with_coordinates() {
        let injector = MockInjector::new();
        let event = TargetEvent::MouseClick {
            button: 1,
            x: Some(200.0),
            y: Some(300.0),
            label: "".into(),
        };
        fire(&event, &injector).unwrap();

        assert_eq!(
            injector.calls(),
            vec![Call::MouseClick {
                button: 1,
                x: Some(200.0),
                y: Some(300.0)
            }]
        );
    }

    #[test]
    fn fire_mouse_scroll() {
        let injector = MockInjector::new();
        let event = TargetEvent::MouseScroll {
            dx: 0.0,
            dy: 3.0,
            label: "".into(),
        };
        fire(&event, &injector).unwrap();

        assert_eq!(
            injector.calls(),
            vec![Call::MouseScroll { dx: 0.0, dy: 3.0 }]
        );
    }

    #[test]
    fn fire_invalid_binding_returns_config_error() {
        let injector = MockInjector::new();
        let event = TargetEvent::Keyboard {
            binding: "BogusKey".into(),
            label: "".into(),
        };
        let result = fire(&event, &injector);

        assert!(matches!(result, Err(Error::Config(_))));
        assert!(injector.calls().is_empty());
    }
}
