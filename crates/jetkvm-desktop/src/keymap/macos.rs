//! The keys winit does not report, or cannot tell apart, on macOS.

use std::ptr::NonNull;

use block2::RcBlock;
use jetkvm_desktop_client::hid::KeyUsage;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSEvent, NSEventMask, NSEventType};
use objc2_core_graphics::{CGEventSource, CGEventSourceStateID};
use winit::keyboard::{KeyCode, NativeKeyCode, PhysicalKey};
use winit::platform::scancode::PhysicalKeyExtScancode as _;

/// macOS's code for the Caps Lock key.
const CAPS_LOCK: u16 = 0x39;

/// macOS's codes for the two keys that winit both calls [`KeyCode::Backquote`]: the one that every
/// keyboard has, and the one that only ISO keyboards have.
const GRAVE: u16 = 0x32;
const SECTION: u16 = 0x0a;

/// The layout type of ISO keyboards, `kKeyboardISO` in Carbon.
const ISO: u32 = u32::from_be_bytes(*b"ISO ");

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    /// Returns the type of the keyboard that was used last.
    fn LMGetKbdType() -> u8;

    /// Returns the layout type of a type of keyboard, as a four-character code.
    fn KBGetLayoutType(keyboard_type: i16) -> u32;
}

/// Returns the key at the place of `key` on a USB keyboard, while the event for it is handled.
pub fn code(key: PhysicalKey) -> Option<KeyCode> {
    match key {
        PhysicalKey::Code(KeyCode::Backquote) => Some(backquote_or_iso_key()),
        PhysicalKey::Code(code) => Some(code),
        PhysicalKey::Unidentified(NativeKeyCode::MacOS(key)) => japanese_or_korean_key(key),
        PhysicalKey::Unidentified(_) => None,
    }
}

/// Returns the key with this code of macOS, of those that only Japanese and Korean keyboards have and that winit
/// has no name for.
///
/// macOS has no codes for Henkan and Muhenkan.
fn japanese_or_korean_key(key: u16) -> Option<KeyCode> {
    Some(match key {
        // Ro, beside the right Shift
        0x5e => KeyCode::IntlRo,
        // The comma of the number pad
        0x5f => KeyCode::NumpadComma,
        // Eisū, or Hanja
        0x66 => KeyCode::Lang2,
        // Kana, or Hangul
        0x68 => KeyCode::Lang1,
        _ => return None,
    })
}

/// Returns which of the two keys that winit calls `Backquote` the current event is for.
fn backquote_or_iso_key() -> KeyCode {
    let event = MainThreadMarker::new()
        .and_then(|main_thread| NSApplication::sharedApplication(main_thread).currentEvent())
        // Only an event of a key has a code.
        .filter(|event| matches!(event.r#type(), NSEventType::KeyDown | NSEventType::KeyUp));
    event.map_or(KeyCode::Backquote, |event| {
        place(event.keyCode(), iso_keyboard())
    })
}

fn iso_keyboard() -> bool {
    // SAFETY: these functions only need the main thread, where the window receives keyboard events.
    unsafe { KBGetLayoutType(LMGetKbdType().into()) == ISO }
}

pub fn held_keys() -> Vec<KeyUsage> {
    let iso = iso_keyboard();
    (0..=0x7f)
        .filter(|&scan| CGEventSource::key_state(CGEventSourceStateID::HIDSystemState, scan))
        .filter_map(|scan| match scan {
            GRAVE | SECTION => Some(place(scan, iso)),
            _ => code(PhysicalKey::from_scancode(scan.into())),
        })
        .filter_map(super::usage)
        .collect()
}

/// Returns the place of [`GRAVE`] or [`SECTION`] on a keyboard that macOS takes for an `iso` one or
/// not.
fn place(key: u16, iso: bool) -> KeyCode {
    // macOS swaps the two codes on an ISO keyboard.
    let left_of_1 = if iso { SECTION } else { GRAVE };
    if key == left_of_1 {
        KeyCode::Backquote
    } else {
        KeyCode::IntlBackslash
    }
}

/// Calls `pressed` at every press of Caps Lock, which winit leaves out.
///
/// macOS reports a press as one change of the keyboard's flags, and no release.
pub fn watch_caps_lock(pressed: impl Fn() + 'static) {
    let handler = RcBlock::new(move |event: NonNull<NSEvent>| {
        // SAFETY: AppKit passes a valid event, which outlives the call.
        let key = unsafe { event.as_ref() }.keyCode();
        if key == CAPS_LOCK {
            pressed();
        }
        event.as_ptr()
    });
    // SAFETY: the handler returns the event it was given, which is valid.
    let monitor = unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::FlagsChanged, &handler)
    };
    if monitor.is_none() {
        tracing::warn!("caps lock does not reach the target");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::usage;
    use googletest::prelude::*;
    use jetkvm_desktop_client::hid::KeyUsage;

    /// The key left of 1 and the one beside the left Shift are told apart on an ISO keyboard, and
    /// on one that macOS takes for ANSI, whose codes it does not swap.
    #[test]
    fn iso_keys_keep_their_places() {
        assert_that!(place(SECTION, true), eq(KeyCode::Backquote));
        assert_that!(place(GRAVE, true), eq(KeyCode::IntlBackslash));
        assert_that!(place(GRAVE, false), eq(KeyCode::Backquote));
        assert_that!(place(SECTION, false), eq(KeyCode::IntlBackslash));
    }

    /// The keys that a Japanese or Korean keyboard has beyond others, by macOS's codes, have the usages of a USB
    /// keyboard.
    #[gtest]
    fn japanese_and_korean_keys_have_their_usages() {
        for (key, expected) in [
            // Yen, Ro, and the comma of the number pad
            (0x5d, 0x89),
            (0x5e, 0x87),
            (0x5f, 0x85),
            // Eisū and Kana, or Hanja and Hangul
            (0x66, 0x91),
            (0x68, 0x90),
        ] {
            let found = code(PhysicalKey::from_scancode(key)).and_then(usage);
            expect_that!(found, some(eq(KeyUsage(expected))), "{key:#x}");
        }
    }
}
