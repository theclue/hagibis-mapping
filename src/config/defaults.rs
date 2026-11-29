/// Returns a TOML string with the production default configuration.
pub fn default_config_toml() -> String {
    r##"# override-hub configuration
#
# This file controls:
#   1. Which USB HID devices/interfaces to seize — [device] section
#   2. What each hub button does — [default] section
#   3. Per-application overrides — [[profiles]] (advanced)
#   4. Logging behaviour — [logging] section
#
# ═══════════════════════════════════════════════════════════════════════════════
# TARGET EVENT TYPES
# ═══════════════════════════════════════════════════════════════════════════════
#
# Every button/knob entry must be one of these types:
#
#   type = "Keyboard"
#       binding = "A"           single keystroke (letters A-Z, digits 0-9,
#       binding = "Ctrl+Q"       F1-F19, Space, Enter, Escape, Backspace,
#       binding = "Shift+Cmd+4"  Tab, Delete, Home, End, PageUp, PageDown,
#                                ArrowLeft/Right/Up/Down)
#       Modifiers: Ctrl, Shift, Alt/Option, Cmd/Super/Win/Meta
#
#   type = "MediaKey"
#       key_type = 0            Sound Up (0), Sound Down (1), Mute (7)
#       key_type = 16           Play/Pause (16), Next (17), Previous (18)
#
#   type = "SystemEvent"
#       subtype = 11            Sleep (11), Restart (12), Shutdown (13),
#       subtype = 10            Eject (10)
#       subtype = 53            Brightness — data=2 (up), data=3 (down)
#       data = ...              (only used by Brightness)
#
#   type = "MouseMove"
#       dx = 10.0               horizontal delta
#       dy = -5.0               vertical delta
#
#   type = "MouseClick"
#       button = 1              left (1), right (2), middle (3)
#       x = 200.0               optional absolute screen X
#       y = 300.0               optional absolute screen Y
#
#   type = "MouseScroll"
#       dx = 0.0                horizontal scroll delta
#       dy = 3.0                vertical scroll delta
#
# ═══════════════════════════════════════════════════════════════════════════════

schema_version = 2

# ── Device identification (whitelist) ────────────────────────────────────────
# Three interfaces are seized:
#   1. Hub Interface 0  — keyboard (button combos)
#   2. Hub Interface 1  — consumer control (knob rotate + click)
#   3. Audio chip        — consumer control (Play/Pause)
#
# Each [[device.seize]] uses the hub's VID:PID (0x05AC:0x029C) but targets
# a different HID usage page/collection. The audio chip uses a different
# VID:PID pair (0x0C76:0x1710).
#
# Each entry carries a [device.seize.identity] block (TOFU):
#   trust         = "pinned" | "pending" | "blocked" (case-insensitive)
#   serial        = optional USB serial-number pin   (set once pinned)
#   location_id   = optional USB location pin, hex "0x…" or decimal
#   product       = optional product-string pin
# "pending" and legacy entries are observation-only. Use the explicit CLI
# discovery workflow to pin or block an observed interface.
# "blocked" prevents runtime seizure even on a VID/PID/usage match.

[device]

[[device.seize]]
vendor_id = "0x05AC"
product_id = "0x029C"
usage_page = 1      # Generic Desktop
usage = 6           # Keyboard

[device.seize.identity]
trust = "pending"

[[device.seize]]
vendor_id = "0x05AC"
product_id = "0x029C"
usage_page = 12     # Consumer
usage = 1           # Consumer Control

[device.seize.identity]
trust = "pending"

[[device.seize]]
vendor_id = "0x0C76"
product_id = "0x1710"
usage_page = 12     # Consumer
usage = 1           # Consumer Control

[device.seize.identity]
trust = "pending"
product = "UC-1102AG"

# ── Default key bindings ────────────────────────────────────────────────────
# These apply when no per-app profile matches.

[default]

[default.button_top_left]
type = "Keyboard"
binding = "Shift+Cmd+N"

[default.button_top_left_hold]
type = "Keyboard"
binding = "Cmd+T"

[default.button_bottom_right]
type = "Keyboard"
binding = "Shift+Cmd+4"

[default.button_bottom_right_hold]
type = "Keyboard"
binding = "Shift+Cmd+3"

[default.play_pause]
type = "MediaKey"
key_type = 16       # Play/Pause

[default.knob_cw]
type = "MediaKey"
key_type = 0        # Vol+

[default.knob_ccw]
type = "MediaKey"
key_type = 1        # Vol-

[default.knob_click]
type = "MediaKey"
key_type = 7        # Mute

# ── Logging ──────────────────────────────────────────────────────────────────
# level: "debug" (all), "info" (key events), "warn" (problems only).
# Log file location:
#   macOS:   ~/Library/Logs/override-hub/hagibis.log  (readable by Console.app)
#   Windows: %LOCALAPPDATA%\override-hub\logs\hagibis.log  (Storage Sense aware)

[logging]
loglevel = "debug"

# ── Per-app profiles (advanced) ──────────────────────────────────────────────
# Only override the buttons you want to change — missing fields
# automatically inherit the [default] mapping.
#
# Example: Terminal.app gets plain Cmd+N instead of Shift+Cmd+N:
#
# [[profiles]]
# app_id = "com.apple.Terminal"
# app_name = "Terminal"
#
# [profiles.mappings]
# button_top_left = { type = "Keyboard", binding = "Cmd+N" }
"##
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::types::{Config, TargetEvent, Trust};

    fn parsed() -> Config {
        toml::from_str::<Config>(&default_config_toml())
            .expect("default_config_toml() must be valid TOML parsing into Config")
    }

    #[test]
    fn default_config_toml_is_valid_toml() {
        // Parsing must succeed — this is the runtime bootstrap path, so an
        // invalid default TOML would be a fatal, immediate bug.
        let _ = parsed();
    }

    #[test]
    fn default_config_contains_expected_device_seize() {
        let config = parsed();
        assert_eq!(config.device.seize.len(), 3, "expected 3 seize entries");

        let first = &config.device.seize[0];
        assert_eq!(first.vendor_id, "0x05AC");
        assert_eq!(first.product_id, "0x029C");
        assert_eq!(first.usage_page, Some(1));
        assert_eq!(first.usage, Some(6));

        let second = &config.device.seize[1];
        assert_eq!(second.vendor_id, "0x05AC");
        assert_eq!(second.usage_page, Some(12));

        let third = &config.device.seize[2];
        assert_eq!(third.vendor_id, "0x0C76");
        assert_eq!(third.product_id, "0x1710");
        assert_eq!(
            third.identity.as_ref().unwrap().product.as_deref(),
            Some("UC-1102AG")
        );
    }

    #[test]
    fn default_config_entries_are_tofu_pending_not_pinned() {
        let config = parsed();
        for entry in &config.device.seize {
            let ident = entry.identity.as_ref().unwrap_or_else(|| {
                panic!(
                    "{}:{} missing identity block",
                    entry.vendor_id, entry.product_id
                )
            });
            assert_eq!(
                ident.trust,
                Trust::Pending,
                "default entries must ship TOFU-pending"
            );
            assert_eq!(ident.serial, None, "no pins in shipped defaults");
            assert_eq!(ident.location_id, None);
            if entry.vendor_id == "0x0C76" {
                assert_eq!(ident.product.as_deref(), Some("UC-1102AG"));
            } else {
                assert_eq!(ident.product, None);
            }
        }
    }

    #[test]
    fn default_config_has_current_schema_and_product_identity() {
        let config = parsed();
        assert_eq!(config.schema_version, Config::CURRENT_SCHEMA_VERSION);
        assert_eq!(
            config.device.seize[2]
                .identity
                .as_ref()
                .unwrap()
                .product
                .as_deref(),
            Some("UC-1102AG")
        );
    }

    #[test]
    fn default_config_contains_expected_bindings() {
        let config = parsed();

        fn keyboard_binding(event: &Option<TargetEvent>) -> &str {
            match event {
                Some(TargetEvent::Keyboard { binding, .. }) => binding.as_str(),
                _ => panic!("expected Keyboard binding"),
            }
        }

        assert_eq!(
            keyboard_binding(&config.default.button_top_left),
            "Shift+Cmd+N"
        );
        assert_eq!(
            keyboard_binding(&config.default.button_top_left_hold),
            "Cmd+T"
        );
        assert_eq!(
            keyboard_binding(&config.default.button_bottom_right),
            "Shift+Cmd+4"
        );
        assert_eq!(
            keyboard_binding(&config.default.button_bottom_right_hold),
            "Shift+Cmd+3"
        );

        fn media_key(event: &Option<TargetEvent>) -> u8 {
            match event {
                Some(TargetEvent::MediaKey { key_type, .. }) => *key_type,
                _ => panic!("expected MediaKey"),
            }
        }
        assert_eq!(media_key(&config.default.play_pause), 16);
        assert_eq!(media_key(&config.default.knob_cw), 0);
        assert_eq!(media_key(&config.default.knob_ccw), 1);
        assert_eq!(media_key(&config.default.knob_click), 7);
    }

    #[test]
    fn default_config_logging_is_debug() {
        let config = parsed();
        assert_eq!(config.logging.loglevel, "debug");
    }
}
