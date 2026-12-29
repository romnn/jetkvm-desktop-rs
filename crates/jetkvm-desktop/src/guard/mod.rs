//! Selects desktop shortcuts before the system acts on them (ADR 62) and moves focus between
//! full-screen viewers (ADR 84).

use std::time::Instant;

cfg_select! {
    target_os = "linux" => {
        mod linux;
        pub use linux::Guard;

        pub fn take_focus(guard: &Guard) {
            guard.take_focus();
        }

        pub fn wake_at(guard: &Guard) -> Option<Instant> {
            guard.wake_at()
        }
    }
    target_os = "macos" => {
        #[expect(unsafe_code, reason = "AppKit hands events over as pointers")]
        mod macos;
        pub use macos::Guard;

        pub fn take_focus(_guard: &Guard) {}

        pub fn wake_at(_guard: &Guard) -> Option<Instant> {
            None
        }
    }
    windows => {
        #[expect(unsafe_code, reason = "the hook of the keyboard is a C interface")]
        mod windows;
        pub use windows::Guard;

        pub fn take_focus(_guard: &Guard) {}

        pub fn wake_at(_guard: &Guard) -> Option<Instant> {
            None
        }
    }
}

#[cfg(any(windows, test))]
mod capture;

#[cfg(any(windows, target_os = "macos", test))]
use {
    crate::shortcut::{self, Shortcut},
    winit::keyboard::{KeyCode, ModifiersState},
};

#[cfg(any(windows, target_os = "macos", test))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Destination {
    Desktop,
    Exit,
    Target,
}

#[cfg(any(windows, target_os = "macos", test))]
fn destination(kept: &[Shortcut], held: ModifiersState, key: KeyCode, full: bool) -> Destination {
    if full && held == ModifiersState::CONTROL && key == KeyCode::Escape {
        Destination::Exit
    } else if shortcut::keep(kept, held, key) {
        Destination::Desktop
    } else {
        Destination::Target
    }
}
