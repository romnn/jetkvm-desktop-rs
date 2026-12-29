//! Every key as winit reports it, where it misses none that needs help from the system.

use winit::keyboard::{KeyCode, PhysicalKey};

pub fn code(key: PhysicalKey) -> Option<KeyCode> {
    match key {
        PhysicalKey::Code(code) => Some(code),
        PhysicalKey::Unidentified(_) => None,
    }
}

pub fn watch_caps_lock(_pressed: impl Fn() + 'static) {}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::keymap::usage;
    use googletest::prelude::*;
    use jetkvm_desktop_client::hid::KeyUsage;
    use winit::platform::scancode::PhysicalKeyExtScancode as _;

    /// The keys that a Japanese or Korean keyboard has beyond others, by the kernel's codes, have the usages from
    /// which the kernel makes these codes.
    #[gtest]
    fn japanese_and_korean_keys_have_their_usages() {
        for (key, expected) in [
            // Zenkaku/Hankaku, which most keyboards have in the place of the key left of 1
            (41, 0x35),
            (85, 0x94),
            // Ro and Yen
            (89, 0x87),
            (124, 0x89),
            // The comma of the number pad
            (121, 0x85),
            // Katakana and Hiragana, each alone and both in one
            (90, 0x92),
            (91, 0x93),
            (93, 0x88),
            // Henkan and Muhenkan
            (92, 0x8A),
            (94, 0x8B),
            // Kana and Eisū, or Hangul and Hanja
            (122, 0x90),
            (123, 0x91),
        ] {
            let found = code(PhysicalKey::from_scancode(key)).and_then(usage);
            expect_that!(found, some(eq(KeyUsage(expected))), "{key}");
        }
    }
}
