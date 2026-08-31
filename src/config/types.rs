use serde::{Deserialize, Serialize};

/// Target event to inject for a hub button.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum TargetEvent {
    /// A keyboard event: either a single key (`"A"`, `"Space"`) or a
    /// combo with modifiers (`"Ctrl+Q"`, `"Shift+Cmd+4"`).
    ///
    /// The binding string is parsed at runtime — modifiers are optional.
    /// This replaces the old `Combo`, `Key`, and `KeyWithMods` variants.
    Keyboard {
        /// Human-readable binding like `"Ctrl+Q"` or just `"A"`.
        binding: String,
        /// Optional display label. When set and non-empty, the GUI/TUI show
        /// this instead of the raw binding string.
        #[serde(default)]
        label: String,
    },
    /// A system media key (shows OSD on macOS, nothing on Windows).
    MediaKey {
        /// NX_KEYTYPE_* value (0=VolUp, 1=VolDown, 7=Mute, 16=Play, etc.)
        key_type: u8,
        #[serde(default)]
        label: String,
    },
    /// A system-level event (sleep, restart, shutdown, brightness, eject…).
    SystemEvent {
        subtype: u16,
        data: i32,
        #[serde(default)]
        label: String,
    },
    /// Move the mouse cursor relative to its current position.
    MouseMove {
        dx: f64,
        dy: f64,
        #[serde(default)]
        label: String,
    },
    /// Mouse button click.
    MouseClick {
        /// 1 = left, 2 = right, 3 = middle.
        button: u8,
        /// Absolute screen coordinates (optional).
        #[serde(default)]
        x: Option<f64>,
        #[serde(default)]
        y: Option<f64>,
        #[serde(default)]
        label: String,
    },
    /// Scroll wheel event.
    MouseScroll {
        dx: f64,
        dy: f64,
        #[serde(default)]
        label: String,
    },
}

impl TargetEvent {
    pub fn label(&self) -> &str {
        match self {
            TargetEvent::Keyboard { binding, label } => {
                if !label.is_empty() { label } else { binding }
            }
            TargetEvent::MediaKey { key_type, label } => {
                if !label.is_empty() { label }
                else {
                    match key_type {
                        0 => "Vol+", 1 => "Vol-", 7 => "Mute",
                        16 => "Play/Pause", 17 => "Next", 18 => "Prev",
                        _ => "MediaKey",
                    }
                }
            }
            TargetEvent::SystemEvent { subtype, label, .. } => {
                if !label.is_empty() { label }
                else {
                    match subtype {
                        10 => "Eject", 11 => "Sleep", 12 => "Restart",
                        13 => "Shutdown", 53 => "Brightness",
                        _ => "SystemEvent",
                    }
                }
            }
            TargetEvent::MouseMove { label, .. }
            | TargetEvent::MouseClick { label, .. }
            | TargetEvent::MouseScroll { label, .. } => {
                if !label.is_empty() { label } else { "Mouse" }
            }
        }
    }
}

impl Default for TargetEvent {
    fn default() -> Self {
        TargetEvent::Keyboard { binding: String::new(), label: String::new() }
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
// NX_SUBTYPE_* constants (from IOLLEvent.h)
// ═══════════════════════════════════════════════════════════════════════════════

impl TargetEvent {
    /// Returns true for system events that could result in data loss or
    /// unexpected shutdown (Sleep, Restart, Shutdown).
    ///
    /// Used to warn users when such bindings are configured and, optionally,
    /// to gate execution behind an `allow_destructive` config flag.
    pub fn is_destructive(&self) -> bool {
        match self {
            TargetEvent::SystemEvent { subtype, .. } => {
                matches!(subtype, 11 | 12 | 13) // Sleep, Restart, Shutdown
            }
            _ => false,
        }
    }

    pub const SUBTYPE_POWER_KEY: u16      = 1;
    pub const SUBTYPE_EJECT_KEY: u16      = 10;
    pub const SUBTYPE_SLEEP: u16          = 11;
    pub const SUBTYPE_RESTART: u16        = 12;
    pub const SUBTYPE_SHUTDOWN: u16       = 13;
    pub const SUBTYPE_BRIGHTNESS: u16     = 53; // synthetic — dispatched as key_type 2/3
}

// ═══════════════════════════════════════════════════════════════════════════════
// NX_KEYTYPE_* constants (from ev_keymap.h)
// ═══════════════════════════════════════════════════════════════════════════════

impl TargetEvent {
    pub const KEYTYPE_SOUND_UP: u8         = 0;
    pub const KEYTYPE_SOUND_DOWN: u8       = 1;
    pub const KEYTYPE_BRIGHTNESS_UP: u8    = 2;
    pub const KEYTYPE_BRIGHTNESS_DOWN: u8  = 3;
    pub const KEYTYPE_CAPS_LOCK: u8        = 4;
    pub const KEYTYPE_HELP: u8             = 5;
    pub const KEYTYPE_POWER: u8            = 6;
    pub const KEYTYPE_MUTE: u8             = 7;
    pub const KEYTYPE_CONTRAST_UP: u8      = 11;
    pub const KEYTYPE_CONTRAST_DOWN: u8    = 12;
    pub const KEYTYPE_LAUNCH_PANEL: u8     = 13;
    pub const KEYTYPE_EJECT: u8            = 14;
    pub const KEYTYPE_VIDMIRROR: u8        = 15;
    pub const KEYTYPE_PLAY: u8             = 16;
    pub const KEYTYPE_NEXT: u8             = 17;
    pub const KEYTYPE_PREVIOUS: u8         = 18;
    pub const KEYTYPE_FAST: u8             = 19;
    pub const KEYTYPE_REWIND: u8           = 20;
    pub const KEYTYPE_ILLUM_UP: u8         = 21;
    pub const KEYTYPE_ILLUM_DOWN: u8       = 22;
    pub const KEYTYPE_ILLUM_TOGGLE: u8     = 23;
}

// ═══════════════════════════════════════════════════════════════════════════════
// Config data types
// ═══════════════════════════════════════════════════════════════════════════════

/// USB HID device matching criteria.
///
/// Used to identify which physical devices to seize.
/// All fields are ANDed together (must ALL match).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceMatch {
    /// USB Vendor ID as a hex string, e.g. `"0x05AC"`.
    pub vendor_id: String,
    /// USB Product ID as a hex string, e.g. `"0x029C"`.
    pub product_id: String,
    /// HID Usage Page (optional — if omitted, matches any usage).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_page: Option<u16>,
    /// HID Usage (optional — if omitted, matches any usage).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<u16>,
}

impl DeviceMatch {
    /// Parse the hex vendor ID into a u16.
    pub fn vendor_id_u16(&self) -> Option<u16> {
        parse_hex_u16(&self.vendor_id)
    }

    /// Parse the hex product ID into a u16.
    pub fn product_id_u16(&self) -> Option<u16> {
        parse_hex_u16(&self.product_id)
    }
}

fn parse_hex_u16(s: &str) -> Option<u16> {
    let s = s.trim();
    let s = s.strip_prefix("0x").unwrap_or(s);
    u16::from_str_radix(s, 16).ok()
}

/// Device identification configuration.
///
/// Defines which HID devices/interfaces the application seizes.
/// Whitelist-only: only devices matching a `seize` entry are targeted.
/// No other device is ever touched.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceConfig {
    /// Criteria for devices/interfaces to seize.
    /// Multiple entries use OR logic.
    #[serde(default)]
    pub seize: Vec<DeviceMatch>,
}

/// Mapping set for all hub controls.
///
/// In the `[default]` section all fields are mandatory (the app needs a complete
/// fallback).  In `[[profiles]]` sections every field is optional — missing
/// fields inherit the default mapping automatically.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ButtonMappingSet {
    #[serde(default)]
    pub button_bottom_right:      Option<TargetEvent>,
    #[serde(default)]
    pub button_bottom_right_hold: Option<TargetEvent>,
    #[serde(default)]
    pub button_top_left:          Option<TargetEvent>,
    #[serde(default)]
    pub button_top_left_hold:     Option<TargetEvent>,
    #[serde(default)]
    pub play_pause:               Option<TargetEvent>,
    #[serde(default)]
    pub knob_cw:                  Option<TargetEvent>,
    #[serde(default)]
    pub knob_ccw:                 Option<TargetEvent>,
    #[serde(default)]
    pub knob_click:               Option<TargetEvent>,
}

impl Default for ButtonMappingSet {
    fn default() -> Self {
        Self {
            button_bottom_right: None,
            button_bottom_right_hold: None,
            button_top_left: None,
            button_top_left_hold: None,
            play_pause: None,
            knob_cw: None,
            knob_ccw: None,
            knob_click: None,
        }
    }
}

impl ButtonMappingSet {
    /// Fill every `None` field from `fallback`, returning a complete set.
    pub fn merge(&self, fallback: &ButtonMappingSet) -> ButtonMappingSet {
        ButtonMappingSet {
            button_bottom_right:      self.button_bottom_right.clone().or_else(|| fallback.button_bottom_right.clone()),
            button_bottom_right_hold: self.button_bottom_right_hold.clone().or_else(|| fallback.button_bottom_right_hold.clone()),
            button_top_left:          self.button_top_left.clone().or_else(|| fallback.button_top_left.clone()),
            button_top_left_hold:     self.button_top_left_hold.clone().or_else(|| fallback.button_top_left_hold.clone()),
            play_pause:               self.play_pause.clone().or_else(|| fallback.play_pause.clone()),
            knob_cw:                  self.knob_cw.clone().or_else(|| fallback.knob_cw.clone()),
            knob_ccw:                 self.knob_ccw.clone().or_else(|| fallback.knob_ccw.clone()),
            knob_click:               self.knob_click.clone().or_else(|| fallback.knob_click.clone()),
        }
    }
}

/// Per-app remapping profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub app_id: String,
    pub app_name: String,
    pub mappings: ButtonMappingSet,
}

/// Logging configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoggingConfig {
    /// Minimum log level: `"debug"` or `"info"`.
    #[serde(default = "default_loglevel")]
    pub loglevel: String,
}

fn default_loglevel() -> String { "info".into() }

impl Default for LoggingConfig {
    fn default() -> Self {
        Self { loglevel: default_loglevel() }
    }
}

/// Top-level configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Device identification (which USB HID devices to seize).
    pub device: DeviceConfig,
    /// Mapping used when no per-app profile matches.
    pub default: ButtonMappingSet,
    /// Application-specific overrides (checked in order).
    #[serde(default)]
    pub profiles: Vec<Profile>,
    /// Logging control.
    #[serde(default)]
    pub logging: LoggingConfig,
    /// When false (default), destructive system events (Sleep, Restart,
    /// Shutdown) are rejected at bind time and a warning is logged.
    /// Set to true to enable binding these events.
    #[serde(default)]
    pub allow_destructive: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            device: DeviceConfig { seize: vec![] },
            default: ButtonMappingSet::default(),
            profiles: vec![],
            logging: LoggingConfig::default(),
            allow_destructive: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── TargetEvent::label() ────────────────────────────────────────────

    #[test]
    fn label_keyboard_uses_binding_when_no_label() {
        let evt = TargetEvent::Keyboard { binding: "Ctrl+Q".into(), label: "".into() };
        assert_eq!(evt.label(), "Ctrl+Q");
    }

    #[test]
    fn label_keyboard_uses_label_when_present() {
        let evt = TargetEvent::Keyboard { binding: "Ctrl+Q".into(), label: "Quit".into() };
        assert_eq!(evt.label(), "Quit");
    }

    #[test]
    fn label_mediakey_fallback() {
        let evt = TargetEvent::MediaKey { key_type: 0, label: "".into() };
        assert_eq!(evt.label(), "Vol+");
        let evt = TargetEvent::MediaKey { key_type: 7, label: "".into() };
        assert_eq!(evt.label(), "Mute");
        let evt = TargetEvent::MediaKey { key_type: 16, label: "".into() };
        assert_eq!(evt.label(), "Play/Pause");
        let evt = TargetEvent::MediaKey { key_type: 0, label: "Louder".into() };
        assert_eq!(evt.label(), "Louder");
    }

    #[test]
    fn label_systemevent_fallback() {
        let evt = TargetEvent::SystemEvent { subtype: 11, data: 0, label: "".into() };
        assert_eq!(evt.label(), "Sleep");
        let evt = TargetEvent::SystemEvent { subtype: 11, data: 0, label: "Zzz".into() };
        assert_eq!(evt.label(), "Zzz");
    }

    #[test]
    fn label_systemevent_eject() {
        let evt = TargetEvent::SystemEvent { subtype: 10, data: 0, label: "".into() };
        assert_eq!(evt.label(), "Eject");
    }

    #[test]
    fn label_systemevent_brightness() {
        let evt = TargetEvent::SystemEvent { subtype: 53, data: 0, label: "".into() };
        assert_eq!(evt.label(), "Brightness");
    }

    #[test]
    fn label_mouse_fallback() {
        let evt = TargetEvent::MouseClick { button: 1, x: None, y: None, label: "".into() };
        assert_eq!(evt.label(), "Mouse");
        let evt = TargetEvent::MouseClick { button: 1, x: None, y: None, label: "Fire".into() };
        assert_eq!(evt.label(), "Fire");
    }

    // ── ButtonMappingSet::merge() ────────────────────────────────────────

    fn default_set() -> ButtonMappingSet {
        ButtonMappingSet {
            button_top_left: Some(TargetEvent::Keyboard { binding: "A".into(), label: "".into() }),
            button_top_left_hold: Some(TargetEvent::Keyboard { binding: "B".into(), label: "".into() }),
            button_bottom_right: None,
            button_bottom_right_hold: None,
            play_pause: None,
            knob_cw: None,
            knob_ccw: None,
            knob_click: None,
        }
    }

    #[test]
    fn merge_override_replaces_default() {
        let default = default_set();
        let profile = ButtonMappingSet {
            button_top_left: Some(TargetEvent::Keyboard { binding: "X".into(), label: "".into() }),
            button_top_left_hold: None,
            button_bottom_right: None,
            button_bottom_right_hold: None,
            play_pause: None,
            knob_cw: None,
            knob_ccw: None,
            knob_click: None,
        };
        let merged = profile.merge(&default);
        assert_eq!(merged.button_top_left.unwrap().label(), "X");
    }

    #[test]
    fn merge_missing_field_inherits() {
        let default = default_set();
        let all_none = ButtonMappingSet {
            button_top_left: None,
            button_top_left_hold: None,
            button_bottom_right: None,
            button_bottom_right_hold: None,
            play_pause: None,
            knob_cw: None,
            knob_ccw: None,
            knob_click: None,
        };
        let merged = all_none.merge(&default);
        assert_eq!(merged.button_top_left.unwrap().label(), "A");
        assert_eq!(merged.button_top_left_hold.unwrap().label(), "B");
    }

    #[test]
    fn merge_empty_default_is_fine() {
        let empty = ButtonMappingSet {
            button_top_left: None, button_top_left_hold: None,
            button_bottom_right: None, button_bottom_right_hold: None,
            play_pause: None, knob_cw: None, knob_ccw: None, knob_click: None,
        };
        let profile = ButtonMappingSet {
            button_top_left: Some(TargetEvent::Keyboard { binding: "Z".into(), label: "".into() }),
            button_top_left_hold: None, button_bottom_right: None, button_bottom_right_hold: None,
            play_pause: None, knob_cw: None, knob_ccw: None, knob_click: None,
        };
        let merged = profile.merge(&empty);
        assert_eq!(merged.button_top_left.unwrap().label(), "Z");
    }

    #[test]
    fn merge_none_preserved_when_both_none() {
        let a = ButtonMappingSet {
            button_top_left: None, button_top_left_hold: None,
            button_bottom_right: None, button_bottom_right_hold: None,
            play_pause: None, knob_cw: None, knob_ccw: None, knob_click: None,
        };
        let b = a.clone();
        let merged = a.merge(&b);
        assert!(merged.button_top_left.is_none());
    }

    // ── DeviceMatch parsing ──────────────────────────────────────────────

    #[test]
    fn parse_hex_vid_pid() {
        let m = DeviceMatch {
            vendor_id: "0x05AC".into(),
            product_id: "0x029C".into(),
            usage_page: None,
            usage: None,
        };
        assert_eq!(m.vendor_id_u16(), Some(0x05AC));
        assert_eq!(m.product_id_u16(), Some(0x029C));
    }

    #[test]
    fn parse_hex_without_prefix() {
        let m = DeviceMatch {
            vendor_id: "05AC".into(),
            product_id: "029C".into(),
            usage_page: None,
            usage: None,
        };
        assert_eq!(m.vendor_id_u16(), Some(0x05AC));
    }

    #[test]
    fn parse_hex_invalid_returns_none() {
        let m = DeviceMatch {
            vendor_id: "0xGGGG".into(),
            product_id: "0x029C".into(),
            usage_page: None,
            usage: None,
        };
        assert_eq!(m.vendor_id_u16(), None);
    }

    // ── Config serde roundtrip ───────────────────────────────────────────

    #[test]
    fn config_toml_roundtrip() {
        let config = Config {
            device: DeviceConfig {
                seize: vec![DeviceMatch {
                    vendor_id: "0x05AC".into(),
                    product_id: "0x029C".into(),
                    usage_page: Some(1),
                    usage: Some(6),
                }],
            },
            default: ButtonMappingSet {
                button_top_left: Some(TargetEvent::Keyboard {
                    binding: "Cmd+N".into(),
                    label: "New".into(),
                }),
                button_top_left_hold: None,
                button_bottom_right: None,
                button_bottom_right_hold: None,
                play_pause: None,
                knob_cw: None,
                knob_ccw: None,
                knob_click: None,
            },
            profiles: vec![],
            logging: LoggingConfig { loglevel: "debug".into() },
            allow_destructive: false,
        };
        let toml_str = toml::to_string_pretty(&config).unwrap();
        let parsed: Config = toml::from_str(&toml_str).unwrap();
        assert_eq!(parsed.default.button_top_left.unwrap().label(), "New");
        assert_eq!(parsed.logging.loglevel, "debug");
    }

    // ── is_destructive() ──────────────────────────────────────────────

    #[test]
    fn is_destructive_sleep() {
        assert!(TargetEvent::SystemEvent { subtype: 11, data: 0, label: "".into() }.is_destructive());
    }

    #[test]
    fn is_destructive_restart() {
        assert!(TargetEvent::SystemEvent { subtype: 12, data: 0, label: "".into() }.is_destructive());
    }

    #[test]
    fn is_destructive_shutdown() {
        assert!(TargetEvent::SystemEvent { subtype: 13, data: 0, label: "".into() }.is_destructive());
    }

    #[test]
    fn is_destructive_eject_is_false() {
        assert!(!TargetEvent::SystemEvent { subtype: 10, data: 0, label: "".into() }.is_destructive());
    }

    #[test]
    fn is_destructive_brightness_is_false() {
        assert!(!TargetEvent::SystemEvent { subtype: 53, data: 0, label: "".into() }.is_destructive());
    }

    #[test]
    fn is_destructive_non_system_events_are_false() {
        assert!(!TargetEvent::Keyboard { binding: "Ctrl+Q".into(), label: "".into() }.is_destructive());
        assert!(!TargetEvent::MediaKey { key_type: 0, label: "".into() }.is_destructive());
        assert!(!TargetEvent::MouseMove { dx: 0.0, dy: 0.0, label: "".into() }.is_destructive());
        assert!(!TargetEvent::MouseClick { button: 1, x: None, y: None, label: "".into() }.is_destructive());
        assert!(!TargetEvent::MouseScroll { dx: 0.0, dy: 0.0, label: "".into() }.is_destructive());
    }

    // ── allow_destructive serde roundtrip ──────────────────────────────

    #[test]
    fn allow_destructive_roundtrip_false() {
        let config = Config {
            device: DeviceConfig { seize: vec![] },
            default: ButtonMappingSet {
                button_top_left: None, button_top_left_hold: None,
                button_bottom_right: None, button_bottom_right_hold: None,
                play_pause: None, knob_cw: None, knob_ccw: None, knob_click: None,
            },
            profiles: vec![],
            logging: LoggingConfig { loglevel: "info".into() },
            allow_destructive: false,
        };
        let toml_str = toml::to_string_pretty(&config).unwrap();
        let parsed: Config = toml::from_str(&toml_str).unwrap();
        assert!(!parsed.allow_destructive);
    }

    #[test]
    fn allow_destructive_roundtrip_true() {
        let config = Config {
            device: DeviceConfig { seize: vec![] },
            default: ButtonMappingSet {
                button_top_left: None, button_top_left_hold: None,
                button_bottom_right: None, button_bottom_right_hold: None,
                play_pause: None, knob_cw: None, knob_ccw: None, knob_click: None,
            },
            profiles: vec![],
            logging: LoggingConfig { loglevel: "info".into() },
            allow_destructive: true,
        };
        let toml_str = toml::to_string_pretty(&config).unwrap();
        let parsed: Config = toml::from_str(&toml_str).unwrap();
        assert!(parsed.allow_destructive);
    }

    #[test]
    fn allow_destructive_defaults_to_false() {
        let toml_str = r#"
            [device]
            [[device.seize]]
            vendor_id = "0x0000"
            product_id = "0x0000"

            [default]
        "#;
        let parsed: Config = toml::from_str(toml_str).unwrap();
        assert!(!parsed.allow_destructive, "allow_destructive should default to false");
    }

    #[test]
    fn profile_toml_roundtrip() {
        let config = Config {
            device: DeviceConfig { seize: vec![] },
            default: ButtonMappingSet {
                button_top_left: None, button_top_left_hold: None,
                button_bottom_right: None, button_bottom_right_hold: None,
                play_pause: None, knob_cw: None, knob_ccw: None, knob_click: None,
            },
            profiles: vec![Profile {
                app_id: "com.apple.Terminal".into(),
                app_name: "Terminal".into(),
                mappings: ButtonMappingSet {
                    button_top_left: Some(TargetEvent::MediaKey {
                        key_type: 0,
                        label: "Vol+".into(),
                    }),
                    button_top_left_hold: None,
                    button_bottom_right: None,
                    button_bottom_right_hold: None,
                    play_pause: None,
                    knob_cw: None,
                    knob_ccw: None,
                    knob_click: None,
                },
            }],
            logging: LoggingConfig { loglevel: "info".into() },
            allow_destructive: false,
        };
        let toml_str = toml::to_string_pretty(&config).unwrap();
        let parsed: Config = toml::from_str(&toml_str).unwrap();
        assert_eq!(parsed.profiles.len(), 1);
        assert_eq!(parsed.profiles[0].app_id, "com.apple.Terminal");
    }
}
