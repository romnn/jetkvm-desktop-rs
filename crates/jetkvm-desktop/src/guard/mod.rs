//! Selects desktop shortcuts before the system acts on them (ADR 62) and moves focus between
//! full-screen viewers (ADR 84).

use std::time::Instant;

cfg_select! {
    target_os = "linux" => {
        mod linux;
        use linux as platform;

        pub fn focus_on_enter(guard: &Guard) -> bool {
            !matches!(guard, Guard::X11(_))
        }

        pub fn wake_at(guard: &Guard) -> Option<Instant> {
            guard.wake_at()
        }
    }
    target_os = "macos" => {
        #[expect(unsafe_code, reason = "AppKit hands events over as pointers")]
        mod macos;
        use macos as platform;

        pub const fn focus_on_enter(_guard: &Guard) -> bool {
            true
        }

        pub fn wake_at(_guard: &Guard) -> Option<Instant> {
            None
        }
    }
    windows => {
        #[expect(unsafe_code, reason = "the hook of the keyboard is a C interface")]
        mod windows;
        use windows as platform;

        pub const fn focus_on_enter(_guard: &Guard) -> bool {
            true
        }

        pub fn wake_at(_guard: &Guard) -> Option<Instant> {
            None
        }
    }
}

pub use platform::{Guard, revoke_focus, take_focus, yield_focus};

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
