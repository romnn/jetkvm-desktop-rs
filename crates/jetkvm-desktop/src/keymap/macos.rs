//! The keys winit does not report, or cannot tell apart, on macOS.

use std::ptr::NonNull;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSEvent, NSEventMask, NSEventType};
use winit::keyboard::{KeyCode, PhysicalKey};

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
        PhysicalKey::Unidentified(_) => None,
    }
}

/// Returns which of the two keys that winit calls `Backquote` the current event is for.
fn backquote_or_iso_key() -> KeyCode {
    let event = MainThreadMarker::new()
        .and_then(|main_thread| NSApplication::sharedApplication(main_thread).currentEvent())
        // Only an event of a key has a code.
        .filter(|event| matches!(event.r#type(), NSEventType::KeyDown | NSEventType::KeyUp));
    // SAFETY: neither function has requirements beyond the main thread, where winit reports keys.
    let layout = unsafe { KBGetLayoutType(LMGetKbdType().into()) };
    event.map_or(KeyCode::Backquote, |event| {
        place(event.keyCode(), layout == ISO)
    })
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
    use googletest::prelude::*;

    /// The key left of 1 and the one beside the left Shift are told apart on an ISO keyboard, and
    /// on one that macOS takes for ANSI, whose codes it does not swap.
    #[test]
    fn iso_keys_keep_their_places() {
        assert_that!(place(SECTION, true), eq(KeyCode::Backquote));
        assert_that!(place(GRAVE, true), eq(KeyCode::IntlBackslash));
        assert_that!(place(GRAVE, false), eq(KeyCode::Backquote));
        assert_that!(place(SECTION, false), eq(KeyCode::IntlBackslash));
    }
}
