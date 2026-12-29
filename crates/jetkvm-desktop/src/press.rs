//! Shortcuts the local desktop can keep even when the viewer asks for every key.

use std::sync::atomic::{AtomicU64, Ordering};

use jetkvm_desktop_client::discovery::Kind;
use jetkvm_desktop_client::hid::{ClientMessage, KeyUsage};
use jetkvm_desktop_client::state::{GuestOs, VideoState};

use crate::input::Keys;

/// A click belongs to the keyboard that was offered when the user pressed the button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct KeyboardId(u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Shortcuts {
    keyboard: KeyboardId,
    choices: &'static [(&'static str, &'static [u8])],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Press {
    keyboard: KeyboardId,
    pub name: &'static str,
    /// Target USB usages in press order, independent of the viewer's Command and Control mapping.
    keys: &'static [u8],
}

const CONTROL: u8 = 0xE0;
const ALT: u8 = 0xE2;
const SUPER: u8 = 0xE3;
const ESCAPE: u8 = 0x29;
const TAB: u8 = 0x2B;
const SPACE: u8 = 0x2C;
const DELETE: u8 = 0x4C;

impl KeyboardId {
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    pub fn offers(self, kind: Option<Kind>, video: &VideoState) -> Shortcuts {
        const CTRL_ALT_DELETE: (&str, &[u8]) = ("Ctrl+Alt+Delete", &[CONTROL, ALT, DELETE]);
        const WINDOWS: (&str, &[u8]) = ("Windows key", &[SUPER]);
        const ALT_TAB: (&str, &[u8]) = ("Alt+Tab", &[ALT, TAB]);

        let choices: &'static [(&str, &[u8])] = match kind {
            Some(Kind::JetKvm) => &[CTRL_ALT_DELETE, WINDOWS, ALT_TAB],
            Some(Kind::Computer) if video.guest_input.is_some_and(|input| input.keyboard) => {
                match video.guest_system {
                    GuestOs::Linux => &[CTRL_ALT_DELETE, ("Super key", &[SUPER]), ALT_TAB],
                    // Windows accepts Ctrl+Alt+Delete only from a physical keyboard.
                    GuestOs::Windows => &[WINDOWS, ALT_TAB],
                    GuestOs::MacOs => &[
                        ("Command+Tab", &[SUPER, TAB]),
                        ("Command+Space", &[SUPER, SPACE]),
                        ("Option+Command+Esc", &[ALT, SUPER, ESCAPE]),
                    ],
                    GuestOs::Unknown => &[],
                }
            }
            _ => &[],
        };
        if choices.is_empty() {
            Shortcuts::default()
        } else {
            Shortcuts {
                keyboard: self,
                choices,
            }
        }
    }
}

impl Shortcuts {
    pub fn presses(self) -> impl Iterator<Item = Press> {
        self.choices.iter().map(move |&(name, keys)| Press {
            keyboard: self.keyboard,
            name,
            keys,
        })
    }
}

impl Press {
    /// Release held keys first so they cannot change the shortcut or turn into taps afterwards.
    pub fn messages(self, keys: &mut Keys) -> impl Iterator<Item = ClientMessage> + use<> {
        let change = |pressed| {
            move |&key| ClientMessage::Keypress {
                key: KeyUsage(key),
                pressed,
            }
        };
        std::iter::once(keys.release())
            .chain(self.keys.iter().map(change(true)))
            .chain(self.keys.iter().rev().map(change(false)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use jetkvm_desktop_client::state::GuestInput;

    #[gtest]
    fn a_direct_connection_needs_a_keyboard_and_a_known_system() {
        let keyboard = KeyboardId::next();
        let names = |video: &VideoState| {
            keyboard
                .offers(Some(Kind::Computer), video)
                .presses()
                .map(|press| press.name)
                .collect::<Vec<_>>()
        };
        let mut video = VideoState {
            guest_system: GuestOs::Windows,
            ..VideoState::default()
        };
        expect_that!(names(&video), is_empty());
        expect_that!(
            keyboard.offers(Some(Kind::Computer), &video),
            eq(Shortcuts::default())
        );
        video.guest_input = Some(GuestInput {
            keyboard: true,
            ..GuestInput::default()
        });
        expect_that!(names(&video), eq(&["Windows key", "Alt+Tab"]));
        video.guest_system = GuestOs::Linux;
        expect_that!(
            names(&video),
            eq(&["Ctrl+Alt+Delete", "Super key", "Alt+Tab"])
        );
        video.guest_system = GuestOs::MacOs;
        expect_that!(
            names(&video),
            eq(&["Command+Tab", "Command+Space", "Option+Command+Esc"])
        );
        video.guest_system = GuestOs::Unknown;
        expect_that!(names(&video), is_empty());
    }

    #[gtest]
    fn a_click_releases_held_keys_and_cancels_waiting_modifiers() -> googletest::Result<()> {
        use crate::input::tests::{deliver, stroke};
        use winit::event::ElementState::{Pressed, Released};
        use winit::keyboard::KeyCode::{AltLeft, ShiftLeft};

        let mut keys = Keys::default();
        assert_that!(
            deliver(&mut keys, stroke(ShiftLeft, Pressed), &[]),
            len(eq(1))
        );
        assert_that!(
            deliver(&mut keys, stroke(AltLeft, Pressed), &[]),
            is_empty()
        );
        let offered = || {
            KeyboardId::next()
                .offers(Some(Kind::JetKvm), &VideoState::default())
                .presses()
        };
        let press = offered()
            .find(|press| press.name == "Ctrl+Alt+Delete")
            .or_fail()?;
        expect_that!(offered().any(|other| other == press), eq(false));
        let sent: Vec<_> = press
            .messages(&mut keys)
            .flat_map(|message| keys.reports(message, &[]))
            .map(|report| report.encode())
            .collect();
        let expected = [
            vec![0x02, 0],
            vec![0x05, 0xE0, 1],
            vec![0x05, 0xE2, 1],
            vec![0x05, 0x4C, 1],
            vec![0x05, 0x4C, 0],
            vec![0x05, 0xE2, 0],
            vec![0x05, 0xE0, 0],
        ];
        expect_that!(sent, eq(&expected));
        for code in [ShiftLeft, AltLeft] {
            expect_that!(deliver(&mut keys, stroke(code, Released), &[]), is_empty());
        }
        Ok(())
    }
}
