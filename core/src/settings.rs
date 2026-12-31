//! Persistent user settings and shortcut validation/formatting (sections 6.8 and 7).

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::flow::{FlowSettings, Mode};
use crate::text::Fix;
use crate::{read_json_or_recover, write_json_atomic};

/// Virtual-key codes used by shortcut rules (matching Windows VK_* values).
pub mod vk {
    pub const BACKSPACE: u32 = 0x08;
    pub const TAB: u32 = 0x09;
    pub const ENTER: u32 = 0x0D;
    pub const SHIFT: u32 = 0x10;
    pub const CONTROL: u32 = 0x11;
    pub const ALT: u32 = 0x12;
    pub const PAUSE: u32 = 0x13;
    pub const CAPS_LOCK: u32 = 0x14;
    pub const ESC: u32 = 0x1B;
    pub const SPACE: u32 = 0x20;
    pub const PAGE_UP: u32 = 0x21;
    pub const PAGE_DOWN: u32 = 0x22;
    pub const END: u32 = 0x23;
    pub const HOME: u32 = 0x24;
    pub const LEFT: u32 = 0x25;
    pub const UP: u32 = 0x26;
    pub const RIGHT: u32 = 0x27;
    pub const DOWN: u32 = 0x28;
    pub const PRINT_SCREEN: u32 = 0x2C;
    pub const INSERT: u32 = 0x2D;
    pub const DELETE: u32 = 0x2E;
    pub const LWIN: u32 = 0x5B;
    pub const RWIN: u32 = 0x5C;
    pub const MENU: u32 = 0x5D;
    pub const F1: u32 = 0x70;
    pub const F4: u32 = 0x73;
    pub const F13: u32 = 0x7C;
    pub const F24: u32 = 0x87;
    pub const SCROLL_LOCK: u32 = 0x91;
    pub const LSHIFT: u32 = 0xA0;
    pub const RSHIFT: u32 = 0xA1;
    pub const LCONTROL: u32 = 0xA2;
    pub const RCONTROL: u32 = 0xA3;
    pub const LALT: u32 = 0xA4;
    pub const RALT: u32 = 0xA5;
}

/// Global push-to-talk / tap-to-talk shortcut.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Shortcut {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub vk: u32,
}

impl Default for Shortcut {
    fn default() -> Self {
        // Ctrl + Space
        Self {
            ctrl: true,
            alt: false,
            shift: false,
            win: false,
            vk: vk::SPACE,
        }
    }
}

impl Shortcut {
    /// Whether this shortcut is the default Ctrl + Space.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// True when the shortcut is a single modifier key (Right Ctrl, Right Alt, or Right Shift)
    /// with no other modifiers.
    pub fn is_lone_modifier(&self) -> bool {
        !self.ctrl
            && !self.alt
            && !self.shift
            && !self.win
            && matches!(self.vk, vk::RCONTROL | vk::RALT | vk::RSHIFT)
    }

    /// True when `vk` is any modifier virtual key code.
    pub fn is_modifier_vk(code: u32) -> bool {
        matches!(
            code,
            vk::SHIFT
                | vk::CONTROL
                | vk::ALT
                | vk::LSHIFT
                | vk::RSHIFT
                | vk::LCONTROL
                | vk::RCONTROL
                | vk::LALT
                | vk::RALT
                | vk::LWIN
                | vk::RWIN
        )
    }

    /// True when `vk` is allowed as a single key with no modifiers (section 7).
    pub fn is_allowed_lone_key(code: u32) -> bool {
        matches!(
            code,
            vk::RCONTROL
                | vk::RALT
                | vk::RSHIFT
                | vk::CAPS_LOCK
                | vk::SCROLL_LOCK
                | vk::PAUSE
                | vk::INSERT
                | vk::MENU
                | vk::F1..=vk::F24
        )
    }

    /// Human-readable label such as `"Ctrl + Space"` or `"Right Ctrl"`.
    pub fn label(&self) -> String {
        let mut parts: Vec<String> = Vec::with_capacity(5);
        if self.ctrl {
            parts.push("Ctrl".into());
        }
        if self.alt {
            parts.push("Alt".into());
        }
        if self.shift {
            parts.push("Shift".into());
        }
        if self.win {
            parts.push("Win".into());
        }
        parts.push(vk_name(self.vk));
        parts.join(" + ")
    }

    /// Validate that the shortcut is safe and usable, returning a plain-English reason if refused.
    pub fn check(&self) -> Result<(), String> {
        let has_cmd_mod = self.ctrl || self.alt || self.win;
        let has_any_mod = has_cmd_mod || self.shift;

        if self.vk == 0 {
            return Err("Press a key to set the shortcut.".into());
        }

        // Always refused main keys.
        match self.vk {
            vk::ESC => return Err("Escape is used to cancel dictation.".into()),
            vk::ENTER => return Err("Enter cannot be used as the dictation shortcut.".into()),
            vk::TAB => {
                if self.alt && !self.ctrl && !self.win {
                    return Err("Alt + Tab switches windows.".into());
                }
                return Err("Tab cannot be used as the dictation shortcut.".into());
            }
            vk::BACKSPACE => {
                return Err("Backspace cannot be used as the dictation shortcut.".into());
            }
            _ => {}
        }

        // Modifier VK cannot be combined with other modifier flags as the main key.
        if Self::is_modifier_vk(self.vk) {
            if has_any_mod {
                return Err("Press a main key along with the modifier.".into());
            }
            if Self::is_allowed_lone_key(self.vk) {
                return Ok(());
            }
            return Err(
                "Use Right Ctrl, Right Alt, or Right Shift on its own, or add another key.".into(),
            );
        }

        // Without Ctrl, Alt, or Win, only explicit lone keys (with no Shift either) are allowed.
        if !has_cmd_mod {
            if !self.shift && Self::is_allowed_lone_key(self.vk) {
                return Ok(());
            }
            if self.vk == vk::SPACE
                || (0x30..=0x39).contains(&self.vk)
                || (0x41..=0x5A).contains(&self.vk)
            {
                return Err("Add Ctrl, Alt, or Win to use that key.".into());
            }
            return Err("Add Ctrl, Alt, or Win, or choose a function or lock key.".into());
        }

        // Specific reserved / editing combinations.
        if self.alt && !self.ctrl && !self.win && !self.shift && self.vk == vk::F4 {
            return Err("Alt + F4 closes windows.".into());
        }
        if self.ctrl && self.alt && self.vk == vk::DELETE {
            return Err("Ctrl + Alt + Delete is reserved by Windows.".into());
        }
        if self.win && !self.ctrl && !self.alt && !self.shift && self.vk == (b'L' as u32) {
            return Err("Win + L locks Windows.".into());
        }
        if self.ctrl
            && !self.alt
            && !self.shift
            && !self.win
            && matches!(
                self.vk,
                0x41 | 0x43 | 0x56 | 0x58 | 0x59 | 0x5A | 0x53 // A, C, V, X, Y, Z, S
            )
        {
            return Err(format!(
                "{} is used for editing. Add Shift or Alt, or choose another key.",
                self.label()
            ));
        }

        Ok(())
    }
}

fn vk_name(code: u32) -> String {
    match code {
        vk::SPACE => "Space".into(),
        vk::RCONTROL => "Right Ctrl".into(),
        vk::LCONTROL | vk::CONTROL => "Left Ctrl".into(),
        vk::RALT => "Right Alt".into(),
        vk::LALT | vk::ALT => "Left Alt".into(),
        vk::RSHIFT => "Right Shift".into(),
        vk::LSHIFT | vk::SHIFT => "Left Shift".into(),
        vk::LWIN => "Left Win".into(),
        vk::RWIN => "Right Win".into(),
        vk::CAPS_LOCK => "Caps Lock".into(),
        vk::SCROLL_LOCK => "Scroll Lock".into(),
        vk::PAUSE => "Pause".into(),
        vk::INSERT => "Insert".into(),
        vk::DELETE => "Delete".into(),
        vk::MENU => "Menu".into(),
        vk::ESC => "Esc".into(),
        vk::ENTER => "Enter".into(),
        vk::TAB => "Tab".into(),
        vk::BACKSPACE => "Backspace".into(),
        vk::HOME => "Home".into(),
        vk::END => "End".into(),
        vk::PAGE_UP => "Page Up".into(),
        vk::PAGE_DOWN => "Page Down".into(),
        vk::LEFT => "Left".into(),
        vk::UP => "Up".into(),
        vk::RIGHT => "Right".into(),
        vk::DOWN => "Down".into(),
        vk::PRINT_SCREEN => "Print Screen".into(),
        vk::F1..=vk::F24 => format!("F{}", code - vk::F1 + 1),
        0x30..=0x39 => ((code as u8) as char).to_string(),
        0x41..=0x5A => ((code as u8) as char).to_string(),
        0x60..=0x69 => format!("Num {}", code - 0x60),
        0xBA => ";".into(),
        0xBB => "=".into(),
        0xBC => ",".into(),
        0xBD => "-".into(),
        0xBE => ".".into(),
        0xBF => "/".into(),
        0xC0 => "`".into(),
        0xDB => "[".into(),
        0xDC => "\\".into(),
        0xDD => "]".into(),
        0xDE => "'".into(),
        _ => format!("Key 0x{code:02X}"),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Theme {
    /// Same as Windows.
    #[default]
    System,
    Light,
    Dark,
}

/// Application settings stored in `<data_dir>/settings.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub shortcut: Shortcut,
    pub mode: Mode,
    pub mic: String,
    /// "Words at the cursor".
    pub preview: bool,
    pub sounds: bool,
    pub restore_clipboard: bool,
    pub keep_recordings: u32,
    /// Dictations older than this many days are deleted: 7, 10, or 0 to keep them.
    #[serde(deserialize_with = "keep_history_days")]
    pub keep_history_days: u32,
    #[serde(deserialize_with = "theme")]
    pub theme: Theme,
    pub langs_on: Vec<String>,
    pub last_lang: Option<String>,
    pub names: Vec<String>,
    pub fixes: Vec<Fix>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            shortcut: Shortcut::default(),
            mode: Mode::HoldOrTap,
            mic: String::new(),
            preview: true,
            sounds: true,
            restore_clipboard: true,
            keep_recordings: 10,
            keep_history_days: 0,
            theme: Theme::System,
            langs_on: vec!["en".to_string()],
            last_lang: None,
            names: Vec::new(),
            fixes: Vec::new(),
        }
    }
}

/// A value from a newer version must not make the whole file count as damaged.
fn theme<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Theme, D::Error> {
    Ok(Theme::deserialize(serde_json::Value::deserialize(d)?).unwrap_or_default())
}

/// Anything unexpected keeps the history: deleting on a value we do not know would lose data.
fn keep_history_days<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    Ok(match serde_json::Value::deserialize(d)?.as_u64() {
        Some(7) => 7,
        Some(10) => 10,
        _ => 0,
    })
}

impl Settings {
    /// Like [`Self::load`] for a writer that must not replace a damaged file with the defaults.
    pub fn try_load(data_dir: &Path) -> Result<Self, String> {
        crate::check_json::<Self>(&Self::file_path(data_dir))?;
        Ok(Self::load(data_dir))
    }

    pub fn file_path(data_dir: &Path) -> std::path::PathBuf {
        data_dir.join("settings.json")
    }

    /// Load settings from `<data_dir>/settings.json`.
    /// Missing files return defaults; corrupt files are renamed to `settings.json.bad` and defaults returned.
    pub fn load(data_dir: &Path) -> Self {
        let mut s: Self = read_json_or_recover(&Self::file_path(data_dir));
        // Guard against an invalid saved shortcut by falling back to Ctrl + Space.
        if s.shortcut.check().is_err() {
            s.shortcut = Shortcut::default();
        }
        // Keep recordings is constrained to 0, 10, or 50.
        if !matches!(s.keep_recordings, 0 | 10 | 50) {
            s.keep_recordings = 10;
        }
        if s.langs_on.is_empty() {
            s.langs_on = Self::default().langs_on;
        }
        s
    }

    /// Atomically write settings to `<data_dir>/settings.json`.
    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        write_json_atomic(&Self::file_path(data_dir), self)
    }

    /// Extract the subset needed by [`crate::flow::Flow`].
    pub fn flow_settings(&self) -> FlowSettings {
        FlowSettings {
            mode: self.mode,
            lone_modifier: self.shortcut.is_lone_modifier(),
            preview: self.preview,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn default_settings_and_shortcut() {
        let s = Settings::default();
        assert_eq!(s.shortcut.label(), "Ctrl + Space");
        assert!(s.shortcut.check().is_ok());
        assert!(s.shortcut.is_default());
        assert!(!s.shortcut.is_lone_modifier());
        assert_eq!(s.langs_on, vec!["en"]);
        assert!(s.preview);
    }

    #[test]
    fn keep_history_days_accepts_only_the_offered_values() {
        for (json, days) in [
            ("{}", 0),
            (r#"{"keepHistoryDays":7}"#, 7),
            (r#"{"keepHistoryDays":10}"#, 10),
            (r#"{"keepHistoryDays":1}"#, 0),
            (r#"{"keepHistoryDays":-7}"#, 0),
            (r#"{"keepHistoryDays":"7"}"#, 0),
            (r#"{"keepHistoryDays":null}"#, 0),
            (r#"{"keepHistoryDays":4294967303}"#, 0),
        ] {
            let s: Settings = serde_json::from_str(json).expect(json);
            assert_eq!(s.keep_history_days, days, "{json}");
        }
    }

    #[test]
    fn shortcut_labels() {
        let cases = [
            (Shortcut::default(), "Ctrl + Space"),
            (
                Shortcut {
                    ctrl: false,
                    alt: false,
                    shift: false,
                    win: false,
                    vk: vk::RCONTROL,
                },
                "Right Ctrl",
            ),
            (
                Shortcut {
                    ctrl: true,
                    alt: true,
                    shift: true,
                    win: false,
                    vk: b'D' as u32,
                },
                "Ctrl + Alt + Shift + D",
            ),
            (
                Shortcut {
                    ctrl: false,
                    alt: false,
                    shift: false,
                    win: false,
                    vk: vk::F13,
                },
                "F13",
            ),
            (
                Shortcut {
                    ctrl: false,
                    alt: false,
                    shift: false,
                    win: true,
                    vk: vk::SPACE,
                },
                "Win + Space",
            ),
        ];
        for (sc, expected) in cases {
            assert_eq!(sc.label(), expected);
        }
    }

    #[test]
    fn shortcut_check_accepts_and_refuses() {
        // Allowed combinations and lone keys.
        let allowed = [
            Shortcut::default(),
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: vk::RCONTROL,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: vk::RALT,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: vk::RSHIFT,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: vk::CAPS_LOCK,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: vk::SCROLL_LOCK,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: vk::PAUSE,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: vk::INSERT,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: vk::MENU,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: vk::F1,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: vk::F24,
            },
            Shortcut {
                ctrl: true,
                alt: false,
                shift: true,
                win: false,
                vk: b'C' as u32,
            },
            Shortcut {
                ctrl: false,
                alt: true,
                shift: false,
                win: false,
                vk: vk::SPACE,
            },
            Shortcut {
                ctrl: true,
                alt: false,
                shift: false,
                win: false,
                vk: b'K' as u32,
            },
        ];
        for sc in allowed {
            assert!(
                sc.check().is_ok(),
                "should allow {}: {:?}",
                sc.label(),
                sc.check()
            );
        }

        // Refused shortcuts.
        let refused = [
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: vk::ESC,
            },
            Shortcut {
                ctrl: true,
                alt: false,
                shift: false,
                win: false,
                vk: vk::ESC,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: vk::ENTER,
            },
            Shortcut {
                ctrl: true,
                alt: false,
                shift: false,
                win: false,
                vk: vk::ENTER,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: vk::TAB,
            },
            Shortcut {
                ctrl: false,
                alt: true,
                shift: false,
                win: false,
                vk: vk::TAB,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: vk::BACKSPACE,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: b'A' as u32,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: true,
                win: false,
                vk: b'A' as u32,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: b'5' as u32,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: vk::SPACE,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: true,
                win: false,
                vk: vk::SPACE,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
                vk: vk::LCONTROL,
            },
            Shortcut {
                ctrl: true,
                alt: false,
                shift: false,
                win: false,
                vk: b'A' as u32,
            },
            Shortcut {
                ctrl: true,
                alt: false,
                shift: false,
                win: false,
                vk: b'C' as u32,
            },
            Shortcut {
                ctrl: true,
                alt: false,
                shift: false,
                win: false,
                vk: b'V' as u32,
            },
            Shortcut {
                ctrl: true,
                alt: false,
                shift: false,
                win: false,
                vk: b'X' as u32,
            },
            Shortcut {
                ctrl: true,
                alt: false,
                shift: false,
                win: false,
                vk: b'Y' as u32,
            },
            Shortcut {
                ctrl: true,
                alt: false,
                shift: false,
                win: false,
                vk: b'Z' as u32,
            },
            Shortcut {
                ctrl: true,
                alt: false,
                shift: false,
                win: false,
                vk: b'S' as u32,
            },
            Shortcut {
                ctrl: false,
                alt: true,
                shift: false,
                win: false,
                vk: vk::F4,
            },
            Shortcut {
                ctrl: true,
                alt: true,
                shift: false,
                win: false,
                vk: vk::DELETE,
            },
            Shortcut {
                ctrl: false,
                alt: false,
                shift: false,
                win: true,
                vk: b'L' as u32,
            },
        ];
        for sc in refused {
            let err = sc
                .check()
                .expect_err(&format!("should refuse {}", sc.label()));
            assert!(!err.is_empty());
        }
    }

    #[test]
    fn settings_round_trip_unknown_fields_and_corrupt_recovery() {
        let dir =
            std::env::temp_dir().join(format!("tinywispr-settings-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        // Missing file -> defaults.
        let s = Settings::load(&dir);
        assert_eq!(s, Settings::default());

        // Save and reload.
        let custom = Settings {
            preview: true,
            langs_on: vec!["en".into(), "bn".into()],
            names: vec!["TinyWispr".into()],
            ..Default::default()
        };
        custom.save(&dir).expect("save");
        assert_eq!(Settings::load(&dir), custom);

        // Unknown fields are ignored, missing fields get defaults.
        fs::write(
            Settings::file_path(&dir),
            r#"{"preview":true,"futureField":123}"#,
        )
        .expect("write partial");
        let loaded = Settings::load(&dir);
        assert!(loaded.preview);
        assert_eq!(loaded.langs_on, vec!["en"]);
        assert_eq!(loaded.shortcut, Shortcut::default());

        // Corrupt JSON is renamed to *.bad and defaults returned.
        fs::write(Settings::file_path(&dir), "{broken json").expect("write bad");
        let recovered = Settings::load(&dir);
        assert_eq!(recovered, Settings::default());
        assert!(dir.join("settings.json.bad").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
