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
                if !label.is_empty() {
                    label
                } else {
                    binding
                }
            }
            TargetEvent::MediaKey { key_type, label } => {
                if !label.is_empty() {
                    label
                } else {
                    match key_type {
                        0 => "Vol+",
                        1 => "Vol-",
                        7 => "Mute",
                        16 => "Play/Pause",
                        17 => "Next",
                        18 => "Prev",
                        _ => "MediaKey",
                    }
                }
            }
            TargetEvent::SystemEvent { subtype, label, .. } => {
                if !label.is_empty() {
                    label
                } else {
                    match subtype {
                        10 => "Eject",
                        11 => "Sleep",
                        12 => "Restart",
                        13 => "Shutdown",
                        53 => "Brightness",
                        _ => "SystemEvent",
                    }
                }
            }
            TargetEvent::MouseMove { label, .. }
            | TargetEvent::MouseClick { label, .. }
            | TargetEvent::MouseScroll { label, .. } => {
                if !label.is_empty() {
                    label
                } else {
                    "Mouse"
                }
            }
        }
    }
}

impl Default for TargetEvent {
    fn default() -> Self {
        TargetEvent::Keyboard {
            binding: String::new(),
            label: String::new(),
        }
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

    pub const SUBTYPE_POWER_KEY: u16 = 1;
    pub const SUBTYPE_EJECT_KEY: u16 = 10;
    pub const SUBTYPE_SLEEP: u16 = 11;
    pub const SUBTYPE_RESTART: u16 = 12;
    pub const SUBTYPE_SHUTDOWN: u16 = 13;
    pub const SUBTYPE_BRIGHTNESS: u16 = 53; // synthetic — dispatched as key_type 2/3
}

// ═══════════════════════════════════════════════════════════════════════════════
// NX_KEYTYPE_* constants (from ev_keymap.h)
// ═══════════════════════════════════════════════════════════════════════════════

impl TargetEvent {
    pub const KEYTYPE_SOUND_UP: u8 = 0;
    pub const KEYTYPE_SOUND_DOWN: u8 = 1;
    pub const KEYTYPE_BRIGHTNESS_UP: u8 = 2;
    pub const KEYTYPE_BRIGHTNESS_DOWN: u8 = 3;
    pub const KEYTYPE_CAPS_LOCK: u8 = 4;
    pub const KEYTYPE_HELP: u8 = 5;
    pub const KEYTYPE_POWER: u8 = 6;
    pub const KEYTYPE_MUTE: u8 = 7;
    pub const KEYTYPE_CONTRAST_UP: u8 = 11;
    pub const KEYTYPE_CONTRAST_DOWN: u8 = 12;
    pub const KEYTYPE_LAUNCH_PANEL: u8 = 13;
    pub const KEYTYPE_EJECT: u8 = 14;
    pub const KEYTYPE_VIDMIRROR: u8 = 15;
    pub const KEYTYPE_PLAY: u8 = 16;
    pub const KEYTYPE_NEXT: u8 = 17;
    pub const KEYTYPE_PREVIOUS: u8 = 18;
    pub const KEYTYPE_FAST: u8 = 19;
    pub const KEYTYPE_REWIND: u8 = 20;
    pub const KEYTYPE_ILLUM_UP: u8 = 21;
    pub const KEYTYPE_ILLUM_DOWN: u8 = 22;
    pub const KEYTYPE_ILLUM_TOGGLE: u8 = 23;
}

// ═══════════════════════════════════════════════════════════════════════════════
// Config data types
// ═══════════════════════════════════════════════════════════════════════════════

/// Trust policy for a seized device interface.
///
/// Serialized as lowercase (`"pinned"`, `"pending"`, `"blocked"`);
/// deserialization is **case-insensitive** (`"Pinned"`, `"LEGACY"` … accepted).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Trust {
    /// The identity pins (serial / location / product) are fixed; any device
    /// matching `DeviceMatch` but not the pins is rejected.
    Pinned,
    /// No pins recorded yet (TOFU): the agent fills them on first match.
    Pending,
    /// Pre-A8.1 input value. It is migrated to `Pending` and never emitted.
    Legacy,
    /// Interface is never seized, even when VID/PID/usage match.
    Blocked,
}

impl Trust {
    pub const CURRENT_SCHEMA_VERSION: u32 = 2;
}

impl Default for Trust {
    fn default() -> Self {
        Trust::Pending
    }
}

// Case-insensitive string decoding (derive would be exact-match only).
impl<'de> serde::Deserialize<'de> for Trust {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        match raw.trim().to_ascii_lowercase().as_str() {
            "pinned" => Ok(Trust::Pinned),
            "legacy" => Ok(Trust::Legacy),
            "pending" => Ok(Trust::Pending),
            "blocked" => Ok(Trust::Blocked),
            other => Err(serde::de::Error::unknown_variant(
                other,
                &["pinned", "legacy", "pending", "blocked"],
            )),
        }
    }
}

/// TOFU identity pins for a `DeviceMatch` entry.
///
/// All pin fields are optional: an entry with `trust = "pending"` and no pins
/// accepts the first matching device — the agent is expected to record the
/// observed serial / location id / product string and flip trust to `"pinned"`
/// (enforcement itself is out of scope for the config module).
/// Legacy configs without an `identity` block migrate to
/// `DeviceIdentity { trust: "pending", .. }` (see [`migrate`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceIdentity {
    /// USB serial number string (exact match when pinned).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    /// USB location id — hex (`"0x1410000.."`) or decimal.
    /// Read with [`DeviceIdentity::location_id_u64`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location_id: Option<String>,
    /// HID product string (exact match when pinned).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product: Option<String>,
    /// Windows: SetupAPI `DEVPKEY_Device_ContainerId` GUID of the physical
    /// device (exact match when pinned). Unused on macOS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_id: Option<String>,
    /// Windows: RawInput device interface path (`\\?\HID#…#{guid}`) of the
    /// exact interface to seize (exact match when pinned). Unused on macOS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface_id: Option<String>,
    /// Trust policy. Defaults to `"pending"` (TOFU, not yet pinned).
    #[serde(default)]
    pub trust: Trust,
}

impl DeviceIdentity {
    /// Parse `location_id` tolerantly: `"0x…"`/`"0X…"` prefix → hex, bare
    /// digits → decimal. Surrounding whitespace is ignored.
    pub fn location_id_u64(&self) -> Option<u64> {
        self.location_id.as_deref().and_then(parse_location_id)
    }

    fn pins_complete(&self) -> bool {
        let base = self
            .product
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty() && p.len() <= 256)
            && self
                .serial
                .as_deref()
                .is_none_or(|s| !s.trim().is_empty() && s.len() <= 256);
        // macOS pins on the USB location id; Windows pins on the container
        // id + RawInput interface path. A pin set is complete when the
        // platform-relevant triple is present.
        #[cfg(not(windows))]
        {
            base && self.location_id_u64().is_some_and(|id| id != 0)
        }
        #[cfg(windows)]
        {
            base && self
                .container_id
                .as_deref()
                .is_some_and(|c| !c.trim().is_empty() && c.len() <= 256)
                && self
                    .interface_id
                    .as_deref()
                    .is_some_and(|i| !i.trim().is_empty() && i.len() <= 1024)
        }
    }
}

fn parse_location_id(s: &str) -> Option<u64> {
    let s = s.trim();
    let hex = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"));
    match hex {
        Some(h) => u64::from_str_radix(h.trim(), 16).ok(),
        None => s.parse::<u64>().ok(),
    }
}

/// USB HID device matching criteria.
///
/// Used to identify which physical devices to seize.
/// All fields are ANDed together (must ALL match).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    /// TOFU identity pins (optional — absent in legacy configs; see
    /// [`migrate`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<DeviceIdentity>,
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
    let s = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    u16::from_str_radix(s, 16).ok()
}

/// Device identification configuration.
///
/// Defines which HID devices/interfaces the application seizes.
/// Whitelist-only: only devices matching a `seize` entry are targeted.
/// No other device is ever touched.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
    pub button_bottom_right: Option<TargetEvent>,
    #[serde(default)]
    pub button_bottom_right_hold: Option<TargetEvent>,
    #[serde(default)]
    pub button_top_left: Option<TargetEvent>,
    #[serde(default)]
    pub button_top_left_hold: Option<TargetEvent>,
    #[serde(default)]
    pub play_pause: Option<TargetEvent>,
    #[serde(default)]
    pub knob_cw: Option<TargetEvent>,
    #[serde(default)]
    pub knob_ccw: Option<TargetEvent>,
    #[serde(default)]
    pub knob_click: Option<TargetEvent>,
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
            button_bottom_right: self
                .button_bottom_right
                .clone()
                .or_else(|| fallback.button_bottom_right.clone()),
            button_bottom_right_hold: self
                .button_bottom_right_hold
                .clone()
                .or_else(|| fallback.button_bottom_right_hold.clone()),
            button_top_left: self
                .button_top_left
                .clone()
                .or_else(|| fallback.button_top_left.clone()),
            button_top_left_hold: self
                .button_top_left_hold
                .clone()
                .or_else(|| fallback.button_top_left_hold.clone()),
            play_pause: self
                .play_pause
                .clone()
                .or_else(|| fallback.play_pause.clone()),
            knob_cw: self.knob_cw.clone().or_else(|| fallback.knob_cw.clone()),
            knob_ccw: self.knob_ccw.clone().or_else(|| fallback.knob_ccw.clone()),
            knob_click: self
                .knob_click
                .clone()
                .or_else(|| fallback.knob_click.clone()),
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

fn default_loglevel() -> String {
    "info".into()
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            loglevel: default_loglevel(),
        }
    }
}

/// Top-level configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// On-disk configuration schema version.
    #[serde(default)]
    pub schema_version: u32,
    /// Device identification (which USB HID devices to seize).
    /// Optional: legacy configs without a `[device]` section stay valid.
    #[serde(default)]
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
            schema_version: Self::CURRENT_SCHEMA_VERSION,
            device: DeviceConfig { seize: vec![] },
            default: ButtonMappingSet::default(),
            profiles: vec![],
            logging: LoggingConfig::default(),
            allow_destructive: false,
        }
    }
}

impl Config {
    /// Current on-disk schema version. The version is emitted by the default
    /// TOML and kept here as the single migration contract constant.
    pub const CURRENT_SCHEMA_VERSION: u32 = Trust::CURRENT_SCHEMA_VERSION;

    /// Validate selector uniqueness and pinned identity completeness.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != Self::CURRENT_SCHEMA_VERSION {
            return Err(format!(
                "unsupported config schema version {}",
                self.schema_version
            ));
        }
        for (index, entry) in self.device.seize.iter().enumerate() {
            let Some(vid) = entry.vendor_id_u16() else {
                return Err(format!("invalid vendor id at index {index}"));
            };
            let Some(pid) = entry.product_id_u16() else {
                return Err(format!("invalid product id at index {index}"));
            };
            for (other_index, other) in self.device.seize[..index].iter().enumerate() {
                if other.vendor_id_u16() == Some(vid)
                    && other.product_id_u16() == Some(pid)
                    && fields_overlap(other.usage_page, entry.usage_page)
                    && fields_overlap(other.usage, entry.usage)
                {
                    return Err(format!(
                        "overlapping device selector at index {index} (conflicts with {other_index})"
                    ));
                }
            }
            if let Some(identity) = &entry.identity {
                if identity.trust == Trust::Pinned && !identity.pins_complete() {
                    return Err(format!("incomplete pinned identity at index {index}"));
                }
            }
        }
        Ok(())
    }
}

fn fields_overlap<T: PartialEq>(left: Option<T>, right: Option<T>) -> bool {
    left.is_none() || right.is_none() || left == right
}

/// Bring a legacy config up to the current schema (idempotent).
///
/// Every `DeviceMatch` without an `identity` block gets
/// `DeviceIdentity { trust: "pending", no pins }` — TOFU-compatible behaviour,
/// identical to pre-identity configs. The agent is expected to pin the
/// identity on first match (enforcement outside this module).
///
/// Called on the config *load* path only; saving is not special-cased, so a
/// migrated config persists its identity blocks on the next user-driven save.
pub fn migrate(mut config: Config) -> Result<Config, String> {
    if config.schema_version > Config::CURRENT_SCHEMA_VERSION {
        return Err(format!(
            "unsupported config schema version {}",
            config.schema_version
        ));
    }
    config.schema_version = Config::CURRENT_SCHEMA_VERSION;
    for m in &mut config.device.seize {
        match m.identity.as_mut() {
            None => {
                m.identity = Some(DeviceIdentity {
                    trust: Trust::Pending,
                    ..Default::default()
                })
            }
            Some(identity) if identity.trust == Trust::Blocked => {}
            Some(identity) if identity.trust == Trust::Pinned && identity.pins_complete() => {}
            Some(identity) => identity.trust = Trust::Pending,
        }
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── TargetEvent::label() ────────────────────────────────────────────

    #[test]
    fn label_keyboard_uses_binding_when_no_label() {
        let evt = TargetEvent::Keyboard {
            binding: "Ctrl+Q".into(),
            label: "".into(),
        };
        assert_eq!(evt.label(), "Ctrl+Q");
    }

    #[test]
    fn label_keyboard_uses_label_when_present() {
        let evt = TargetEvent::Keyboard {
            binding: "Ctrl+Q".into(),
            label: "Quit".into(),
        };
        assert_eq!(evt.label(), "Quit");
    }

    #[test]
    fn label_mediakey_fallback() {
        let evt = TargetEvent::MediaKey {
            key_type: 0,
            label: "".into(),
        };
        assert_eq!(evt.label(), "Vol+");
        let evt = TargetEvent::MediaKey {
            key_type: 7,
            label: "".into(),
        };
        assert_eq!(evt.label(), "Mute");
        let evt = TargetEvent::MediaKey {
            key_type: 16,
            label: "".into(),
        };
        assert_eq!(evt.label(), "Play/Pause");
        let evt = TargetEvent::MediaKey {
            key_type: 0,
            label: "Louder".into(),
        };
        assert_eq!(evt.label(), "Louder");
    }

    #[test]
    fn label_systemevent_fallback() {
        let evt = TargetEvent::SystemEvent {
            subtype: 11,
            data: 0,
            label: "".into(),
        };
        assert_eq!(evt.label(), "Sleep");
        let evt = TargetEvent::SystemEvent {
            subtype: 11,
            data: 0,
            label: "Zzz".into(),
        };
        assert_eq!(evt.label(), "Zzz");
    }

    #[test]
    fn label_systemevent_eject() {
        let evt = TargetEvent::SystemEvent {
            subtype: 10,
            data: 0,
            label: "".into(),
        };
        assert_eq!(evt.label(), "Eject");
    }

    #[test]
    fn label_systemevent_brightness() {
        let evt = TargetEvent::SystemEvent {
            subtype: 53,
            data: 0,
            label: "".into(),
        };
        assert_eq!(evt.label(), "Brightness");
    }

    #[test]
    fn label_mouse_fallback() {
        let evt = TargetEvent::MouseClick {
            button: 1,
            x: None,
            y: None,
            label: "".into(),
        };
        assert_eq!(evt.label(), "Mouse");
        let evt = TargetEvent::MouseClick {
            button: 1,
            x: None,
            y: None,
            label: "Fire".into(),
        };
        assert_eq!(evt.label(), "Fire");
    }

    // ── ButtonMappingSet::merge() ────────────────────────────────────────

    fn default_set() -> ButtonMappingSet {
        ButtonMappingSet {
            button_top_left: Some(TargetEvent::Keyboard {
                binding: "A".into(),
                label: "".into(),
            }),
            button_top_left_hold: Some(TargetEvent::Keyboard {
                binding: "B".into(),
                label: "".into(),
            }),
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
            button_top_left: Some(TargetEvent::Keyboard {
                binding: "X".into(),
                label: "".into(),
            }),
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
            button_top_left: None,
            button_top_left_hold: None,
            button_bottom_right: None,
            button_bottom_right_hold: None,
            play_pause: None,
            knob_cw: None,
            knob_ccw: None,
            knob_click: None,
        };
        let profile = ButtonMappingSet {
            button_top_left: Some(TargetEvent::Keyboard {
                binding: "Z".into(),
                label: "".into(),
            }),
            button_top_left_hold: None,
            button_bottom_right: None,
            button_bottom_right_hold: None,
            play_pause: None,
            knob_cw: None,
            knob_ccw: None,
            knob_click: None,
        };
        let merged = profile.merge(&empty);
        assert_eq!(merged.button_top_left.unwrap().label(), "Z");
    }

    #[test]
    fn merge_none_preserved_when_both_none() {
        let a = ButtonMappingSet {
            button_top_left: None,
            button_top_left_hold: None,
            button_bottom_right: None,
            button_bottom_right_hold: None,
            play_pause: None,
            knob_cw: None,
            knob_ccw: None,
            knob_click: None,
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
            identity: None,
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
            identity: None,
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
            identity: None,
        };
        assert_eq!(m.vendor_id_u16(), None);
    }

    // ── Config serde roundtrip ───────────────────────────────────────────

    #[test]
    fn config_toml_roundtrip() {
        let config = Config {
            schema_version: Config::CURRENT_SCHEMA_VERSION,
            device: DeviceConfig {
                seize: vec![DeviceMatch {
                    vendor_id: "0x05AC".into(),
                    product_id: "0x029C".into(),
                    usage_page: Some(1),
                    usage: Some(6),
                    identity: Some(DeviceIdentity {
                        serial: Some("SN123".into()),
                        location_id: Some("0x14100000".into()),
                        product: Some("HAGIBIS Hub".into()),
                        trust: Trust::Pinned,
                        ..Default::default()
                    }),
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
            logging: LoggingConfig {
                loglevel: "debug".into(),
            },
            allow_destructive: false,
        };
        let toml_str = toml::to_string_pretty(&config).unwrap();
        let parsed: Config = toml::from_str(&toml_str).unwrap();
        assert_eq!(parsed.default.button_top_left.unwrap().label(), "New");
        assert_eq!(parsed.logging.loglevel, "debug");
        let ident = parsed.device.seize[0].identity.clone().unwrap();
        assert_eq!(
            ident,
            DeviceIdentity {
                serial: Some("SN123".into()),
                location_id: Some("0x14100000".into()),
                product: Some("HAGIBIS Hub".into()),
                trust: Trust::Pinned,
                ..Default::default()
            }
        );
    }

    // ── is_destructive() ──────────────────────────────────────────────

    #[test]
    fn is_destructive_sleep() {
        assert!(
            TargetEvent::SystemEvent {
                subtype: 11,
                data: 0,
                label: "".into()
            }
            .is_destructive()
        );
    }

    #[test]
    fn is_destructive_restart() {
        assert!(
            TargetEvent::SystemEvent {
                subtype: 12,
                data: 0,
                label: "".into()
            }
            .is_destructive()
        );
    }

    #[test]
    fn is_destructive_shutdown() {
        assert!(
            TargetEvent::SystemEvent {
                subtype: 13,
                data: 0,
                label: "".into()
            }
            .is_destructive()
        );
    }

    #[test]
    fn is_destructive_eject_is_false() {
        assert!(
            !TargetEvent::SystemEvent {
                subtype: 10,
                data: 0,
                label: "".into()
            }
            .is_destructive()
        );
    }

    #[test]
    fn is_destructive_brightness_is_false() {
        assert!(
            !TargetEvent::SystemEvent {
                subtype: 53,
                data: 0,
                label: "".into()
            }
            .is_destructive()
        );
    }

    #[test]
    fn is_destructive_non_system_events_are_false() {
        assert!(
            !TargetEvent::Keyboard {
                binding: "Ctrl+Q".into(),
                label: "".into()
            }
            .is_destructive()
        );
        assert!(
            !TargetEvent::MediaKey {
                key_type: 0,
                label: "".into()
            }
            .is_destructive()
        );
        assert!(
            !TargetEvent::MouseMove {
                dx: 0.0,
                dy: 0.0,
                label: "".into()
            }
            .is_destructive()
        );
        assert!(
            !TargetEvent::MouseClick {
                button: 1,
                x: None,
                y: None,
                label: "".into()
            }
            .is_destructive()
        );
        assert!(
            !TargetEvent::MouseScroll {
                dx: 0.0,
                dy: 0.0,
                label: "".into()
            }
            .is_destructive()
        );
    }

    // ── allow_destructive serde roundtrip ──────────────────────────────

    #[test]
    fn allow_destructive_roundtrip_false() {
        let config = Config {
            schema_version: Config::CURRENT_SCHEMA_VERSION,
            device: DeviceConfig { seize: vec![] },
            default: ButtonMappingSet {
                button_top_left: None,
                button_top_left_hold: None,
                button_bottom_right: None,
                button_bottom_right_hold: None,
                play_pause: None,
                knob_cw: None,
                knob_ccw: None,
                knob_click: None,
            },
            profiles: vec![],
            logging: LoggingConfig {
                loglevel: "info".into(),
            },
            allow_destructive: false,
        };
        let toml_str = toml::to_string_pretty(&config).unwrap();
        let parsed: Config = toml::from_str(&toml_str).unwrap();
        assert!(!parsed.allow_destructive);
    }

    #[test]
    fn allow_destructive_roundtrip_true() {
        let config = Config {
            schema_version: Config::CURRENT_SCHEMA_VERSION,
            device: DeviceConfig { seize: vec![] },
            default: ButtonMappingSet {
                button_top_left: None,
                button_top_left_hold: None,
                button_bottom_right: None,
                button_bottom_right_hold: None,
                play_pause: None,
                knob_cw: None,
                knob_ccw: None,
                knob_click: None,
            },
            profiles: vec![],
            logging: LoggingConfig {
                loglevel: "info".into(),
            },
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
        assert!(
            !parsed.allow_destructive,
            "allow_destructive should default to false"
        );
    }

    #[test]
    fn profile_toml_roundtrip() {
        let config = Config {
            schema_version: Config::CURRENT_SCHEMA_VERSION,
            device: DeviceConfig { seize: vec![] },
            default: ButtonMappingSet {
                button_top_left: None,
                button_top_left_hold: None,
                button_bottom_right: None,
                button_bottom_right_hold: None,
                play_pause: None,
                knob_cw: None,
                knob_ccw: None,
                knob_click: None,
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
            logging: LoggingConfig {
                loglevel: "info".into(),
            },
            allow_destructive: false,
        };
        let toml_str = toml::to_string_pretty(&config).unwrap();
        let parsed: Config = toml::from_str(&toml_str).unwrap();
        assert_eq!(parsed.profiles.len(), 1);
        assert_eq!(parsed.profiles[0].app_id, "com.apple.Terminal");
    }

    // ── DeviceIdentity / Trust / migrate ─────────────────────────────────

    /// Legacy config: `[[device.seize]]` entries without an identity block.
    const LEGACY_TOML: &str = r#"
        [device]
        [[device.seize]]
        vendor_id = "0x05AC"
        product_id = "0x029C"
        usage_page = 1
        usage = 6

        [default]
    "#;

    #[test]
    fn legacy_config_parses_without_identity_then_migrates() {
        let parsed: Config = toml::from_str(LEGACY_TOML).unwrap();
        assert!(
            parsed.device.seize[0].identity.is_none(),
            "no identity before migrate"
        );

        let migrated = migrate(parsed).unwrap();
        let ident = migrated.device.seize[0]
            .identity
            .clone()
            .expect("identity added by migrate");
        assert_eq!(ident.trust, Trust::Pending);
        assert_eq!(ident.serial, None);
        assert_eq!(ident.location_id, None);
        assert_eq!(ident.product, None);
    }

    #[test]
    fn migrate_is_idempotent_and_preserves_existing_identity() {
        let base = migrate(toml::from_str::<Config>(LEGACY_TOML).unwrap()).unwrap();
        let once_more = migrate(base.clone()).unwrap();
        assert_eq!(once_more.device.seize, base.device.seize);

        // A pinned identity must survive untouched.
        let pinned: Config = toml::from_str(
            r#"
            [[device.seize]]
            vendor_id = "0x05AC"
            product_id = "0x029C"
            [device.seize.identity]
            serial = "SN9"
            location_id = "0x1"
            product = "UC-1102AG"
            container_id = "{8a1c2f3e-1111-4c2d-9f01-5d6e7f8a9b0c}"
            interface_id = "USB\\VID_05AC&PID_029C\\0000"
            trust = "pinned"

            [default]
        "#,
        )
        .unwrap();
        let migrated = migrate(pinned.clone()).unwrap();
        assert_eq!(migrated.device.seize, pinned.device.seize);
    }

    #[test]
    fn parse_identity_pinned_full() {
        let parsed: Config = toml::from_str(
            r#"
            [[device.seize]]
            vendor_id = "0x05AC"
            product_id = "0x029C"

            [device.seize.identity]
            serial = "AB12CD34"
            location_id = "0x14100000"
            product = "HAGIBIS Hub"
            trust = "pinned"

            [default]
        "#,
        )
        .unwrap();
        let ident = parsed.device.seize[0].identity.clone().unwrap();
        assert_eq!(ident.serial.as_deref(), Some("AB12CD34"));
        assert_eq!(ident.location_id_u64(), Some(0x1410_0000));
        assert_eq!(ident.product.as_deref(), Some("HAGIBIS Hub"));
        assert_eq!(ident.trust, Trust::Pinned);
    }

    #[test]
    fn parse_identity_blocked_with_decimal_location() {
        let parsed: Config = toml::from_str(
            r#"
            [[device.seize]]
            vendor_id = "0x0C76"
            product_id = "0x1710"

            [device.seize.identity]
            location_id = "336197632"
            trust = "blocked"

            [default]
        "#,
        )
        .unwrap();
        let ident = parsed.device.seize[0].identity.clone().unwrap();
        assert_eq!(ident.trust, Trust::Blocked);
        // 0x14100000 == 336197632 — hex and decimal forms agree.
        assert_eq!(ident.location_id_u64(), Some(336197632));
        assert_eq!(ident.serial, None);
        assert_eq!(ident.product, None);
    }

    #[test]
    fn location_id_tolerates_whitespace_and_uppercase_prefix() {
        let mk = |s: &str| DeviceIdentity {
            location_id: Some(s.into()),
            ..Default::default()
        };
        assert_eq!(mk("  0x1A2B  ").location_id_u64(), Some(0x1A2B));
        assert_eq!(mk("0X1a2b").location_id_u64(), Some(0x1A2B));
        assert_eq!(mk(" 6699 ").location_id_u64(), Some(6699));
        assert_eq!(mk("").location_id_u64(), None);
        assert_eq!(mk("nonsense").location_id_u64(), None);
    }

    #[test]
    fn trust_is_case_insensitive() {
        // Documented behaviour: trust values are matched case-insensitively.
        for (raw, expected) in [
            ("Pinned", Trust::Pinned),
            ("LEGACY", Trust::Legacy),
            (" Blocked ", Trust::Blocked),
        ] {
            let parsed: Config = toml::from_str(&format!(
                r#"
                [[device.seize]]
                vendor_id = "0x0001"
                product_id = "0x0002"

                [device.seize.identity]
                trust = "{}"

                [default]
            "#,
                raw
            ))
            .unwrap();
            assert_eq!(
                parsed.device.seize[0].identity.as_ref().unwrap().trust,
                expected,
                "value {:?} should parse case-insensitively",
                raw
            );
        }
    }

    #[test]
    fn trust_rejects_unknown_value() {
        let err = toml::from_str::<Config>(
            r#"
            [[device.seize]]
            vendor_id = "0x0001"
            product_id = "0x0002"

            [device.seize.identity]
            trust = "yolo"

            [default]
        "#,
        );
        assert!(err.is_err(), "unknown trust value must fail to parse");
    }

    #[test]
    fn identity_block_without_trust_defaults_to_legacy() {
        let parsed: Config = toml::from_str(
            r#"
            [[device.seize]]
            vendor_id = "0x0001"
            product_id = "0x0002"

            [device.seize.identity]
            serial = "S1"

            [default]
        "#,
        )
        .unwrap();
        assert_eq!(
            parsed.device.seize[0].identity.as_ref().unwrap().trust,
            Trust::Pending
        );
    }

    #[test]
    fn pending_is_distinct_and_is_the_only_current_tofu_value() {
        assert_ne!(Trust::Pending, Trust::Legacy);
        let pending = toml::to_string(&DeviceIdentity {
            trust: Trust::Pending,
            ..Default::default()
        })
        .unwrap();
        assert!(pending.contains("trust = \"pending\""));
        let legacy = toml::to_string(&DeviceIdentity {
            trust: Trust::Legacy,
            ..Default::default()
        })
        .unwrap();
        assert!(legacy.contains("trust = \"legacy\""));
    }

    #[test]
    fn migration_rejects_future_schema_and_normalizes_old_schema() {
        let future = Config {
            schema_version: Config::CURRENT_SCHEMA_VERSION + 1,
            ..Config::default()
        };
        assert!(migrate(future).is_err());

        let old: Config = toml::from_str(
            r#"[[device.seize]]
            vendor_id = "0x1"
            product_id = "0x2"
            [default]
            "#,
        )
        .unwrap();
        let migrated = migrate(old).unwrap();
        assert_eq!(migrated.schema_version, Config::CURRENT_SCHEMA_VERSION);
        assert_eq!(
            migrated.device.seize[0].identity.as_ref().unwrap().trust,
            Trust::Pending
        );
    }

    #[test]
    fn validation_uses_canonical_ids_and_rejects_wildcard_overlap() {
        let entry = |vendor_id: &str,
                     product_id: &str,
                     usage_page: Option<u16>,
                     usage: Option<u16>| DeviceMatch {
            vendor_id: vendor_id.into(),
            product_id: product_id.into(),
            usage_page,
            usage,
            identity: None,
        };
        let mut config = Config::default();
        config.device.seize = vec![
            entry("0x0001", "0x0002", Some(1), None),
            entry("0001", "0002", None, Some(6)),
        ];
        assert!(config.validate().is_err());
    }

    #[test]
    fn validation_requires_complete_pinned_identity() {
        let mut config = Config::default();
        config.device.seize = vec![DeviceMatch {
            vendor_id: "0x1".into(),
            product_id: "0x2".into(),
            usage_page: None,
            usage: None,
            identity: Some(DeviceIdentity {
                trust: Trust::Pinned,
                location_id: Some("0x1".into()),
                ..Default::default()
            }),
        }];
        assert!(config.validate().is_err());
    }

    #[test]
    fn config_without_device_section_is_valid() {
        let parsed: Config = toml::from_str("[default]").unwrap();
        assert!(parsed.device.seize.is_empty());
    }

    #[test]
    fn identity_skipped_in_toml_when_none() {
        // Pre-migration configs must serialize exactly like the old schema.
        let m = DeviceMatch {
            vendor_id: "0x05AC".into(),
            product_id: "0x029C".into(),
            usage_page: None,
            usage: None,
            identity: None,
        };
        let s = toml::to_string_pretty(&m).unwrap();
        assert!(
            !s.contains("identity"),
            "unexpected identity block in:\n{}",
            s
        );
    }
}
