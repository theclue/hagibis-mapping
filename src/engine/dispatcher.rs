use crate::backend::Injector;
use crate::config::Config;
use crate::engine::consumer::ConsumerHandler;
use crate::engine::key_mapper::ConfigKeyMapper;
use crate::engine::keyboard::KeyboardHandler;
use crate::error::Error;
use crate::hid::{MediaKeysReport, Report};
use crate::log_debug;

/// Top-level dispatcher: routes a parsed [`Report`] to the appropriate
/// handler and injects remapped keys.
pub struct Dispatcher {
    keyboard: KeyboardHandler,
    consumer: ConsumerHandler,
    /// Last-seen Interface 2 media-key state, for rising-edge detection.
    media_last: MediaKeysReport,
}

impl Dispatcher {
    pub fn new() -> Self {
        Self {
            keyboard: KeyboardHandler::new(),
            consumer: ConsumerHandler::new(),
            media_last: MediaKeysReport::default(),
        }
    }

    pub fn dispatch(
        &mut self,
        report: &Report,
        config: &Config,
        focused_app_id: Option<&str>,
        injector: &dyn Injector,
    ) -> Result<(), Error> {
        let mapping = ConfigKeyMapper::resolve(config, focused_app_id);

        match report {
            Report::Keyboard(kb) => {
                log_debug!(
                    "dispatch",
                    "keyboard mod=0x{:02X} keys={:?}",
                    kb.modifier,
                    kb.keycodes
                );
                self.keyboard.handle(kb, &mapping, injector)?
            }
            Report::Consumer(c) => {
                log_debug!("dispatch", "consumer bits=0x{:02X}", c.bits.0);
                self.consumer.handle(c, &mapping, injector)?
            }
            Report::MediaKeys(mk) => {
                log_debug!(
                    "dispatch",
                    "media keys play={} ff={} rw={} next={} prev={}",
                    mk.play,
                    mk.fast_forward,
                    mk.rewind,
                    mk.next_track,
                    mk.prev_track
                );
                // Interface 2 media keys (report ID 0x52) — treat the play
                // flag like the consumer 0x40 play/pause bit: fire the
                // play_pause mapping on the rising edge.
                if mk.play && !self.media_last.play {
                    if let Some(event) = &mapping.play_pause {
                        crate::engine::injector_util::fire(event, injector)?;
                    }
                }
                self.media_last = *mk;
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::types::{DeviceConfig, LoggingConfig};
    use crate::config::{ButtonMappingSet, TargetEvent};
    use crate::engine::test_util::{Call, MockInjector};
    use crate::hid::KeyCode;
    use crate::hid::keycode::ConsumerBits;

    fn media(key_type: u8) -> TargetEvent {
        TargetEvent::MediaKey {
            key_type,
            label: "".into(),
        }
    }

    fn config_with_default(default: ButtonMappingSet) -> Config {
        Config {
            schema_version: Config::CURRENT_SCHEMA_VERSION,
            device: DeviceConfig { seize: vec![] },
            default,
            profiles: vec![],
            logging: LoggingConfig {
                loglevel: "info".into(),
            },
            allow_destructive: false,
        }
    }

    fn default_with(patch: impl FnOnce(&mut ButtonMappingSet)) -> ButtonMappingSet {
        let mut m = ButtonMappingSet::default();
        patch(&mut m);
        m
    }

    #[test]
    fn routes_keyboard_report() {
        let injector = MockInjector::new();
        let config = config_with_default(default_with(|m| {
            m.button_top_left = Some(media(0));
        }));
        let mut dispatcher = Dispatcher::new();

        let report = Report::Keyboard(crate::hid::KeyboardReport {
            modifier: 0,
            keycodes: vec![KeyCode::BTN_TOP_LEFT],
        });
        dispatcher
            .dispatch(&report, &config, None, &injector)
            .unwrap();

        assert_eq!(injector.calls(), vec![Call::Media { key_type: 0 }]);
    }

    #[test]
    fn routes_consumer_report() {
        let injector = MockInjector::new();
        let config = config_with_default(default_with(|m| {
            m.knob_cw = Some(media(0));
        }));
        let mut dispatcher = Dispatcher::new();

        let report = Report::Consumer(crate::hid::ConsumerReport {
            bits: ConsumerBits(0x01),
        });
        dispatcher
            .dispatch(&report, &config, None, &injector)
            .unwrap();

        assert_eq!(injector.calls(), vec![Call::Media { key_type: 0 }]);
    }

    #[test]
    fn routes_media_keys_to_play_pause_on_rising_edge() {
        let injector = MockInjector::new();
        let config = config_with_default(default_with(|m| {
            m.play_pause = Some(media(16));
        }));
        let mut dispatcher = Dispatcher::new();

        let play = Report::MediaKeys(MediaKeysReport {
            play: true,
            ..Default::default()
        });
        let release = Report::MediaKeys(MediaKeysReport {
            play: false,
            ..Default::default()
        });

        dispatcher
            .dispatch(&play, &config, None, &injector)
            .unwrap();
        assert_eq!(injector.calls(), vec![Call::Media { key_type: 16 }]);

        // Held play flag → no re-fire.
        dispatcher
            .dispatch(&play, &config, None, &injector)
            .unwrap();
        assert_eq!(injector.calls().len(), 1);

        // Released.
        dispatcher
            .dispatch(&release, &config, None, &injector)
            .unwrap();
        assert_eq!(injector.calls().len(), 1);

        // Pressed again → fires again.
        dispatcher
            .dispatch(&play, &config, None, &injector)
            .unwrap();
        assert_eq!(injector.calls().len(), 2);
    }

    #[test]
    fn vendor_and_unknown_are_noop() {
        let injector = MockInjector::new();
        let config = config_with_default(ButtonMappingSet::default());
        let mut dispatcher = Dispatcher::new();

        dispatcher
            .dispatch(&Report::Vendor, &config, None, &injector)
            .unwrap();
        dispatcher
            .dispatch(&Report::Unknown, &config, None, &injector)
            .unwrap();

        assert!(injector.calls().is_empty());
    }

    #[test]
    fn propagates_injector_error_from_media_keys() {
        let injector = MockInjector::new();
        injector.set_fail(true);
        let config = config_with_default(default_with(|m| {
            m.play_pause = Some(media(16));
        }));
        let mut dispatcher = Dispatcher::new();

        let play = Report::MediaKeys(MediaKeysReport {
            play: true,
            ..Default::default()
        });
        let result = dispatcher.dispatch(&play, &config, None, &injector);

        assert!(result.is_err());
    }
}
