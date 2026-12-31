//! Shortcuts as people write them, such as `Alt+D`, and whether a key completes one.

use std::fmt;
use std::str::FromStr;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use winit::event::KeyEvent;
use winit::keyboard::{Key, KeyCode, ModifiersState as Modifiers, NamedKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement as _;

/// The key of each letter, from A on.
const LETTERS: [KeyCode; 26] = [
    KeyCode::KeyA,
    KeyCode::KeyB,
    KeyCode::KeyC,
    KeyCode::KeyD,
    KeyCode::KeyE,
    KeyCode::KeyF,
    KeyCode::KeyG,
    KeyCode::KeyH,
    KeyCode::KeyI,
    KeyCode::KeyJ,
    KeyCode::KeyK,
    KeyCode::KeyL,
    KeyCode::KeyM,
    KeyCode::KeyN,
    KeyCode::KeyO,
    KeyCode::KeyP,
    KeyCode::KeyQ,
    KeyCode::KeyR,
    KeyCode::KeyS,
    KeyCode::KeyT,
    KeyCode::KeyU,
    KeyCode::KeyV,
    KeyCode::KeyW,
    KeyCode::KeyX,
    KeyCode::KeyY,
    KeyCode::KeyZ,
];

/// Names besides the letters.
const NAMES: [(&str, KeyCode); 71] = [
    ("Escape", KeyCode::Escape),
    ("Esc", KeyCode::Escape),
    ("Enter", KeyCode::Enter),
    ("Return", KeyCode::Enter),
    ("Tab", KeyCode::Tab),
    ("Space", KeyCode::Space),
    ("Backspace", KeyCode::Backspace),
    ("Delete", KeyCode::Delete),
    ("Insert", KeyCode::Insert),
    ("Home", KeyCode::Home),
    ("End", KeyCode::End),
    ("PageUp", KeyCode::PageUp),
    ("PageDown", KeyCode::PageDown),
    ("Up", KeyCode::ArrowUp),
    ("Down", KeyCode::ArrowDown),
    ("Left", KeyCode::ArrowLeft),
    ("Right", KeyCode::ArrowRight),
    ("Print", KeyCode::PrintScreen),
    ("PrintScreen", KeyCode::PrintScreen),
    ("ScrollLock", KeyCode::ScrollLock),
    ("Pause", KeyCode::Pause),
    ("Menu", KeyCode::ContextMenu),
    ("VolumeUp", KeyCode::AudioVolumeUp),
    ("VolumeDown", KeyCode::AudioVolumeDown),
    ("Mute", KeyCode::AudioVolumeMute),
    ("0", KeyCode::Digit0),
    ("1", KeyCode::Digit1),
    ("2", KeyCode::Digit2),
    ("3", KeyCode::Digit3),
    ("4", KeyCode::Digit4),
    ("5", KeyCode::Digit5),
    ("6", KeyCode::Digit6),
    ("7", KeyCode::Digit7),
    ("8", KeyCode::Digit8),
    ("9", KeyCode::Digit9),
    ("F1", KeyCode::F1),
    ("F2", KeyCode::F2),
    ("F3", KeyCode::F3),
    ("F4", KeyCode::F4),
    ("F5", KeyCode::F5),
    ("F6", KeyCode::F6),
    ("F7", KeyCode::F7),
    ("F8", KeyCode::F8),
    ("F9", KeyCode::F9),
    ("F10", KeyCode::F10),
    ("F11", KeyCode::F11),
    ("F12", KeyCode::F12),
    ("F13", KeyCode::F13),
    ("F14", KeyCode::F14),
    ("F15", KeyCode::F15),
    ("F16", KeyCode::F16),
    ("F17", KeyCode::F17),
    ("F18", KeyCode::F18),
    ("F19", KeyCode::F19),
    ("F20", KeyCode::F20),
    ("F21", KeyCode::F21),
    ("F22", KeyCode::F22),
    ("F23", KeyCode::F23),
    ("F24", KeyCode::F24),
    ("-", KeyCode::Minus),
    ("=", KeyCode::Equal),
    ("[", KeyCode::BracketLeft),
    ("]", KeyCode::BracketRight),
    (r"\", KeyCode::Backslash),
    (";", KeyCode::Semicolon),
    ("'", KeyCode::Quote),
    ("`", KeyCode::Backquote),
    (",", KeyCode::Comma),
    (".", KeyCode::Period),
    ("/", KeyCode::Slash),
    ("<", KeyCode::IntlBackslash),
];

/// A letter follows the local layout and every other key its position.
pub fn meant(code: KeyCode, event: &KeyEvent) -> KeyCode {
    if let Key::Character(text) = event.key_without_modifiers()
        && let Some(key) = text.chars().next().and_then(letter)
    {
        return key;
    }
    code
}

pub fn letter(letter: char) -> Option<KeyCode> {
    let place = u32::from(letter.to_ascii_uppercase()).checked_sub(u32::from('A'))?;
    LETTERS.get(usize::try_from(place).ok()?).copied()
}

/// Each modifier can be pressed on either side of the keyboard.
pub const MODIFIERS: [(KeyCode, Modifiers); 8] = [
    (KeyCode::ControlLeft, Modifiers::CONTROL),
    (KeyCode::ControlRight, Modifiers::CONTROL),
    (KeyCode::ShiftLeft, Modifiers::SHIFT),
    (KeyCode::ShiftRight, Modifiers::SHIFT),
    (KeyCode::AltLeft, Modifiers::ALT),
    (KeyCode::AltRight, Modifiers::ALT),
    (KeyCode::SuperLeft, Modifiers::SUPER),
    (KeyCode::SuperRight, Modifiers::SUPER),
];

/// `AltGr` types another character on layouts that have it.
pub fn is_alt_gr(event: &KeyEvent) -> bool {
    event.logical_key == Key::Named(NamedKey::AltGraph)
}

fn named(name: &str) -> Option<Modifiers> {
    Some(match name.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Modifiers::CONTROL,
        "alt" | "option" => Modifiers::ALT,
        "shift" => Modifiers::SHIFT,
        "super" | "win" | "windows" | "cmd" | "command" | "meta" => Modifiers::SUPER,
        _ => return None,
    })
}

/// A key with the modifiers that are held as it goes down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortcut {
    pub modifiers: Modifiers,
    /// A letter is the key that types it here, and every other key the one at this place.
    key: KeyCode,
    /// How the user wrote it.
    text: String,
}

/// Why a text is no shortcut.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Mistake {
    #[error("no key is called {name:?}, as in the shortcut {shortcut:?}")]
    UnknownKey { name: String, shortcut: String },
    #[error(
        r#"the shortcut {0:?} needs one key besides Ctrl, Alt, Shift and Super, as in "Alt+D""#
    )]
    NotOneKey(String),
}

impl Shortcut {
    /// Whether the press of `key` completes it while exactly these modifiers are held.
    pub fn is_completed_by(&self, held: Modifiers, key: KeyCode) -> bool {
        self.modifiers == held && self.key == key
    }
}

impl FromStr for Shortcut {
    type Err = Mistake;

    fn from_str(text: &str) -> Result<Self, Mistake> {
        let text = text.trim();
        let mut modifiers = Modifiers::empty();
        let mut keys = Vec::new();
        for name in text.split('+').map(str::trim) {
            let mut characters = name.chars();
            let single = characters.next().filter(|_| characters.next().is_none());
            let known = || {
                NAMES
                    .iter()
                    .find(|(known, _)| known.eq_ignore_ascii_case(name))
            };
            if let Some(modifier) = named(name) {
                modifiers |= modifier;
            } else if let Some(key) = single.and_then(letter) {
                keys.push(key);
            } else if let Some((_, key)) = known() {
                keys.push(*key);
            } else {
                return Err(Mistake::UnknownKey {
                    name: name.to_owned(),
                    shortcut: text.to_owned(),
                });
            }
        }
        match keys.as_slice() {
            [key] => Ok(Self {
                modifiers,
                key: *key,
                text: text.to_owned(),
            }),
            _ => Err(Mistake::NotOneKey(text.to_owned())),
        }
    }
}

impl fmt::Display for Shortcut {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.text)
    }
}

impl<'de> Deserialize<'de> for Shortcut {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(D::Error::custom)
    }
}

impl Serialize for Shortcut {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// Whether the system locks this computer with it before any program sees it.
fn locks(held: Modifiers, key: KeyCode) -> bool {
    cfg_select! {
        target_os = "macos" => {
            held == Modifiers::CONTROL | Modifiers::SUPER && key == KeyCode::KeyQ
        }
        windows => held == Modifiers::SUPER && key == KeyCode::KeyL,
        _ => { let _ = (held, key); false }
    }
}

pub fn keep(kept: &[Shortcut], held: Modifiers, key: KeyCode) -> bool {
    locks(held, key)
        || kept
            .iter()
            .any(|shortcut| shortcut.is_completed_by(held, key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// A shortcut is read however people write its keys, and is shown as the user wrote it.
    #[gtest]
    fn a_shortcut_is_read_as_people_write_it() -> googletest::Result<()> {
        let control = Modifiers::CONTROL;
        let command = Modifiers::SUPER | Modifiers::SHIFT;
        for (text, modifiers, key) in [
            ("Ctrl+Escape", control, KeyCode::Escape),
            ("control + esc", control, KeyCode::Escape),
            ("Cmd+Shift+4", command, KeyCode::Digit4),
            ("Super+Shift+4", command, KeyCode::Digit4),
            ("ctrl+d", control, KeyCode::KeyD),
            ("VolumeUp", Modifiers::default(), KeyCode::AudioVolumeUp),
        ] {
            let shortcut: Shortcut = text.parse()?;
            expect_that!(shortcut.is_completed_by(modifiers, key), eq(true), "{text}");
            expect_that!(shortcut.to_string(), eq(text));
            // Another modifier makes it another shortcut.
            let more = modifiers | Modifiers::ALT;
            expect_that!(shortcut.is_completed_by(more, key), eq(false), "{text}");
        }
        Ok(())
    }

    #[gtest]
    fn a_mistake_says_what_is_wrong() {
        for (text, mistake) in [
            (
                "Alt+Foo",
                r#"no key is called "Foo", as in the shortcut "Alt+Foo""#,
            ),
            ("Alt+", r#"no key is called "", as in the shortcut "Alt+""#),
            (
                "Ctrl+Alt",
                r#"the shortcut "Ctrl+Alt" needs one key besides Ctrl, Alt, Shift and Super, as in "Alt+D""#,
            ),
            (
                "A+B",
                r#"the shortcut "A+B" needs one key besides Ctrl, Alt, Shift and Super, as in "Alt+D""#,
            ),
        ] {
            let said = text.parse::<Shortcut>().map_err(|err| err.to_string());
            expect_that!(said, err(eq(mistake)));
        }
    }
}
