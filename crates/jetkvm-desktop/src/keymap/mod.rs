//! Maps winit keys to USB keyboard and consumer usages.
//!
//! Physical keys name positions on the keyboard, not characters, so the target's own
//! keyboard layout decides what each key types, as with a real USB keyboard.

use jetkvm_desktop_client::hid::{KeyUsage, MediaKey};
use jetkvm_desktop_client::state::GuestOs;
use winit::keyboard::{Key, KeyCode, NamedKey};

cfg_select! {
    target_os = "macos" => {
        #[expect(unsafe_code, reason = "AppKit and Carbon are reached through their C interfaces")]
        mod macos;
        use macos as system;
    }
    _ => {
        mod elsewhere;
        use elsewhere as system;
    }
}

#[cfg(target_os = "macos")]
pub use macos::held_keys;
pub use system::{code, watch_caps_lock};

cfg_select! {
    windows => {
        #[expect(unsafe_code, reason = "the state of a key is reached through the interface of Windows")]
        mod windows;
        pub use self::windows::{held_keys, print_screen_is_down};
    }
    _ => {
        /// Whether Print Screen is held, which only Windows does not tell as it is pressed.
        pub fn print_screen_is_down() -> bool {
            false
        }
    }
}

/// Whether the host's Command key stands for the target's Control key, and Control for
/// its Super key, so that shortcuts such as Cmd+C work as a Mac user expects.
///
/// winit reports Command as Super.
pub const COMMAND_IS_CONTROL: bool = cfg!(target_os = "macos");

/// The two USB pages have overlapping usage numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Usage {
    Keyboard(KeyUsage),
    Consumer(MediaKey),
}

impl From<KeyUsage> for Usage {
    fn from(key: KeyUsage) -> Self {
        Self::Keyboard(key)
    }
}

impl Usage {
    pub fn of(code: KeyCode) -> Option<Self> {
        Some(match code {
            KeyCode::MediaPlayPause => Self::Consumer(MediaKey::PlayPause),
            KeyCode::MediaStop => Self::Consumer(MediaKey::Stop),
            KeyCode::MediaTrackNext => Self::Consumer(MediaKey::NextTrack),
            KeyCode::MediaTrackPrevious => Self::Consumer(MediaKey::PreviousTrack),
            _ => Self::Keyboard(usage(code)?),
        })
    }

    /// `media_key_system` names the system on a direct connection that accepts consumer reports.
    pub fn supported(self, media_key_system: Option<GuestOs>) -> bool {
        match self {
            Self::Keyboard(_) => true,
            Self::Consumer(MediaKey::BrightnessUp | MediaKey::BrightnessDown) => {
                matches!(media_key_system, Some(GuestOs::Linux | GuestOs::MacOs))
            }
            Self::Consumer(MediaKey::Stop) => {
                matches!(media_key_system, Some(GuestOs::Linux | GuestOs::Windows))
            }
            Self::Consumer(MediaKey::PlayPause | MediaKey::NextTrack | MediaKey::PreviousTrack) => {
                matches!(
                    media_key_system,
                    Some(GuestOs::Linux | GuestOs::MacOs | GuestOs::Windows)
                )
            }
        }
    }
}

/// winit has no physical key code for brightness and sometimes reports a media key only by name.
pub fn resolve(code: Option<KeyCode>, logical: &Key) -> Option<(Option<KeyCode>, Usage)> {
    if let Some(code) = code
        && let Some(key) = Usage::of(code)
    {
        return Some((Some(code), key));
    }
    let Key::Named(name) = logical else {
        return None;
    };
    let code = match name {
        NamedKey::BrightnessUp => return Some((None, Usage::Consumer(MediaKey::BrightnessUp))),
        NamedKey::BrightnessDown => return Some((None, Usage::Consumer(MediaKey::BrightnessDown))),
        NamedKey::MediaPlayPause => KeyCode::MediaPlayPause,
        NamedKey::MediaStop => KeyCode::MediaStop,
        NamedKey::MediaTrackNext => KeyCode::MediaTrackNext,
        NamedKey::MediaTrackPrevious => KeyCode::MediaTrackPrevious,
        NamedKey::AudioVolumeUp => KeyCode::AudioVolumeUp,
        NamedKey::AudioVolumeDown => KeyCode::AudioVolumeDown,
        NamedKey::AudioVolumeMute => KeyCode::AudioVolumeMute,
        _ => return None,
    };
    Some((Some(code), Usage::of(code)?))
}

/// Returns the HID usage (page 7) of `key`, or `None` for keys a USB keyboard lacks.
///
/// On a macOS host, Command and Control trade places.
#[expect(
    clippy::too_many_lines,
    reason = "one flat table is the clearest form of the mapping"
)]
pub fn usage(key: KeyCode) -> Option<KeyUsage> {
    let usage = match key {
        KeyCode::KeyA => 0x04,
        KeyCode::KeyB => 0x05,
        KeyCode::KeyC => 0x06,
        KeyCode::KeyD => 0x07,
        KeyCode::KeyE => 0x08,
        KeyCode::KeyF => 0x09,
        KeyCode::KeyG => 0x0A,
        KeyCode::KeyH => 0x0B,
        KeyCode::KeyI => 0x0C,
        KeyCode::KeyJ => 0x0D,
        KeyCode::KeyK => 0x0E,
        KeyCode::KeyL => 0x0F,
        KeyCode::KeyM => 0x10,
        KeyCode::KeyN => 0x11,
        KeyCode::KeyO => 0x12,
        KeyCode::KeyP => 0x13,
        KeyCode::KeyQ => 0x14,
        KeyCode::KeyR => 0x15,
        KeyCode::KeyS => 0x16,
        KeyCode::KeyT => 0x17,
        KeyCode::KeyU => 0x18,
        KeyCode::KeyV => 0x19,
        KeyCode::KeyW => 0x1A,
        KeyCode::KeyX => 0x1B,
        KeyCode::KeyY => 0x1C,
        KeyCode::KeyZ => 0x1D,
        KeyCode::Digit1 => 0x1E,
        KeyCode::Digit2 => 0x1F,
        KeyCode::Digit3 => 0x20,
        KeyCode::Digit4 => 0x21,
        KeyCode::Digit5 => 0x22,
        KeyCode::Digit6 => 0x23,
        KeyCode::Digit7 => 0x24,
        KeyCode::Digit8 => 0x25,
        KeyCode::Digit9 => 0x26,
        KeyCode::Digit0 => 0x27,
        KeyCode::Enter => 0x28,
        KeyCode::Escape => 0x29,
        KeyCode::Backspace => 0x2A,
        KeyCode::Tab => 0x2B,
        KeyCode::Space => 0x2C,
        KeyCode::Minus => 0x2D,
        KeyCode::Equal => 0x2E,
        KeyCode::BracketLeft => 0x2F,
        KeyCode::BracketRight => 0x30,
        KeyCode::Backslash => 0x31,
        KeyCode::Semicolon => 0x33,
        KeyCode::Quote => 0x34,
        KeyCode::Backquote => 0x35,
        KeyCode::Comma => 0x36,
        KeyCode::Period => 0x37,
        KeyCode::Slash => 0x38,
        KeyCode::CapsLock => 0x39,
        KeyCode::F1 => 0x3A,
        KeyCode::F2 => 0x3B,
        KeyCode::F3 => 0x3C,
        KeyCode::F4 => 0x3D,
        KeyCode::F5 => 0x3E,
        KeyCode::F6 => 0x3F,
        KeyCode::F7 => 0x40,
        KeyCode::F8 => 0x41,
        KeyCode::F9 => 0x42,
        KeyCode::F10 => 0x43,
        KeyCode::F11 => 0x44,
        KeyCode::F12 => 0x45,
        KeyCode::PrintScreen => 0x46,
        KeyCode::ScrollLock => 0x47,
        KeyCode::Pause => 0x48,
        KeyCode::Insert => 0x49,
        KeyCode::Home => 0x4A,
        KeyCode::PageUp => 0x4B,
        KeyCode::Delete => 0x4C,
        KeyCode::End => 0x4D,
        KeyCode::PageDown => 0x4E,
        KeyCode::ArrowRight => 0x4F,
        KeyCode::ArrowLeft => 0x50,
        KeyCode::ArrowDown => 0x51,
        KeyCode::ArrowUp => 0x52,
        KeyCode::NumLock => 0x53,
        KeyCode::NumpadDivide => 0x54,
        KeyCode::NumpadMultiply => 0x55,
        KeyCode::NumpadSubtract => 0x56,
        KeyCode::NumpadAdd => 0x57,
        KeyCode::NumpadEnter => 0x58,
        KeyCode::Numpad1 => 0x59,
        KeyCode::Numpad2 => 0x5A,
        KeyCode::Numpad3 => 0x5B,
        KeyCode::Numpad4 => 0x5C,
        KeyCode::Numpad5 => 0x5D,
        KeyCode::Numpad6 => 0x5E,
        KeyCode::Numpad7 => 0x5F,
        KeyCode::Numpad8 => 0x60,
        KeyCode::Numpad9 => 0x61,
        KeyCode::Numpad0 => 0x62,
        KeyCode::NumpadDecimal => 0x63,
        KeyCode::IntlBackslash => 0x64,
        KeyCode::ContextMenu => 0x65,
        KeyCode::Power => 0x66,
        KeyCode::NumpadEqual => 0x67,
        KeyCode::F13 => 0x68,
        KeyCode::F14 => 0x69,
        KeyCode::F15 => 0x6A,
        KeyCode::F16 => 0x6B,
        KeyCode::F17 => 0x6C,
        KeyCode::F18 => 0x6D,
        KeyCode::F19 => 0x6E,
        KeyCode::F20 => 0x6F,
        KeyCode::F21 => 0x70,
        KeyCode::F22 => 0x71,
        KeyCode::F23 => 0x72,
        KeyCode::F24 => 0x73,
        KeyCode::AudioVolumeMute => 0x7F,
        KeyCode::AudioVolumeUp => 0x80,
        KeyCode::AudioVolumeDown => 0x81,
        KeyCode::NumpadComma => 0x85,
        KeyCode::IntlRo => 0x87,
        KeyCode::KanaMode => 0x88,
        KeyCode::IntlYen => 0x89,
        KeyCode::Convert => 0x8A,
        KeyCode::NonConvert => 0x8B,
        KeyCode::Lang1 => 0x90,
        KeyCode::Lang2 => 0x91,
        KeyCode::Lang3 => 0x92,
        KeyCode::Lang4 => 0x93,
        KeyCode::Lang5 => 0x94,
        KeyCode::ControlLeft if COMMAND_IS_CONTROL => 0xE3,
        KeyCode::ControlLeft => 0xE0,
        KeyCode::ShiftLeft => 0xE1,
        KeyCode::AltLeft => 0xE2,
        KeyCode::SuperLeft if COMMAND_IS_CONTROL => 0xE0,
        KeyCode::SuperLeft => 0xE3,
        KeyCode::ControlRight if COMMAND_IS_CONTROL => 0xE7,
        KeyCode::ControlRight => 0xE4,
        KeyCode::ShiftRight => 0xE5,
        KeyCode::AltRight => 0xE6,
        KeyCode::SuperRight if COMMAND_IS_CONTROL => 0xE4,
        KeyCode::SuperRight => 0xE7,
        _ => return None,
    };
    Some(KeyUsage(usage))
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    #[gtest]
    fn consumer_usages_require_support_on_the_receiving_system() -> googletest::Result<()> {
        for (code, name, expected, unsupported) in [
            (
                Some(KeyCode::MediaPlayPause),
                NamedKey::MediaPlay,
                0xCD,
                None,
            ),
            (None, NamedKey::MediaPlayPause, 0xCD, None),
            (
                Some(KeyCode::MediaStop),
                NamedKey::MediaStop,
                0xB7,
                Some(GuestOs::MacOs),
            ),
            (
                Some(KeyCode::MediaTrackNext),
                NamedKey::MediaTrackNext,
                0xB5,
                None,
            ),
            (
                Some(KeyCode::MediaTrackPrevious),
                NamedKey::MediaTrackPrevious,
                0xB6,
                None,
            ),
            (None, NamedKey::BrightnessUp, 0x6F, Some(GuestOs::Windows)),
            (None, NamedKey::BrightnessDown, 0x70, Some(GuestOs::Windows)),
        ] {
            let (_, key) = resolve(code, &Key::Named(name)).or_fail()?;
            let Usage::Consumer(media) = key else {
                return fail!("expected consumer usage for {name:?}");
            };
            expect_that!(
                jetkvm_desktop_client::hid::ClientMessage::TapMediaKey(media).encode(),
                eq(&[0x81, 0, expected])
            );
            expect_that!(key.supported(None), eq(false));
            expect_that!(key.supported(Some(GuestOs::Unknown)), eq(false));
            expect_that!(key.supported(Some(GuestOs::Linux)), eq(true));
            expect_that!(
                key.supported(Some(GuestOs::MacOs)),
                eq(unsupported != Some(GuestOs::MacOs))
            );
            expect_that!(
                key.supported(Some(GuestOs::Windows)),
                eq(unsupported != Some(GuestOs::Windows))
            );
        }
        for (code, expected) in [
            (KeyCode::AudioVolumeMute, 0x7F),
            (KeyCode::AudioVolumeUp, 0x80),
            (KeyCode::AudioVolumeDown, 0x81),
        ] {
            let key = Usage::of(code).or_fail()?;
            expect_that!(key, eq(Usage::Keyboard(KeyUsage(expected))));
            expect_that!(key.supported(None), eq(true));
        }
        expect_that!(resolve(None, &Key::Named(NamedKey::MediaPlay)), none());
        expect_that!(resolve(None, &Key::Named(NamedKey::MediaPause)), none());
        Ok(())
    }

    /// Spot checks across the table's ranges, against the USB HID usage tables.
    #[test]
    fn keys_map_to_usb_usages() {
        assert_that!(usage(KeyCode::KeyA), some(eq(KeyUsage(0x04))));
        assert_that!(usage(KeyCode::Digit0), some(eq(KeyUsage(0x27))));
        assert_that!(usage(KeyCode::F12), some(eq(KeyUsage(0x45))));
        assert_that!(usage(KeyCode::ArrowUp), some(eq(KeyUsage(0x52))));
        assert_that!(usage(KeyCode::ShiftRight), some(eq(KeyUsage(0xE5))));
        assert_that!(usage(KeyCode::Fn), none());
    }

    /// On a macOS host, Command reaches the target as Control and Control as Super, so
    /// Cmd+C copies; elsewhere each key keeps its own usage.
    #[test]
    fn command_and_control_follow_the_host() {
        // The HID usages of the left and right Control and Super (GUI) keys.
        const CONTROL_LEFT: KeyUsage = KeyUsage(0xE0);
        const SUPER_LEFT: KeyUsage = KeyUsage(0xE3);
        const CONTROL_RIGHT: KeyUsage = KeyUsage(0xE4);
        const SUPER_RIGHT: KeyUsage = KeyUsage(0xE7);
        let host = |on_mac, elsewhere| {
            some(eq(if cfg!(target_os = "macos") {
                on_mac
            } else {
                elsewhere
            }))
        };

        assert_that!(usage(KeyCode::SuperLeft), host(CONTROL_LEFT, SUPER_LEFT));
        assert_that!(usage(KeyCode::ControlLeft), host(SUPER_LEFT, CONTROL_LEFT));
        assert_that!(usage(KeyCode::SuperRight), host(CONTROL_RIGHT, SUPER_RIGHT));
        assert_that!(
            usage(KeyCode::ControlRight),
            host(SUPER_RIGHT, CONTROL_RIGHT)
        );
    }
}
