//! Linux delivers desktop shortcuts through the same window as ordinary keys.

mod wayland;
mod x11;

use std::time::Instant;

use winit::event_loop::ActiveEventLoop;
use winit::keyboard::KeyCode;
use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
use winit::window::Window;

/// Requests desktop shortcuts for one window.
pub enum Guard {
    X11(Box<x11::Guard>),
    Wayland(Box<wayland::Guard>),
    /// The shortcuts of the desktop stay here.
    Missing,
}

impl Guard {
    pub fn new(event_loop: &ActiveEventLoop, window: &Window) -> Self {
        let display = event_loop.owned_display_handle();
        let handle = window.window_handle().map(|handle| handle.as_raw());
        let guard = match handle {
            Ok(RawWindowHandle::Xlib(handle)) => x11::Guard::new(display, handle.window)
                .map(Box::new)
                .map(Self::X11),
            Ok(RawWindowHandle::Wayland(handle)) => wayland::Guard::new(display, handle.surface)
                .map(Box::new)
                .map(Self::Wayland),
            _ => return Self::Missing,
        };
        guard.unwrap_or_else(|err| {
            tracing::warn!("the shortcuts of this desktop stay here: {err:#}");
            Self::Missing
        })
    }

    /// Whether the desktop leaves its shortcuts to the window, so that no key can go missing.
    pub fn captures(&mut self) -> bool {
        match self {
            Self::X11(guard) => guard.captures(),
            Self::Wayland(guard) => guard.captures(),
            Self::Missing => false,
        }
    }

    /// Returns when the keyboard should be grabbed again after handing over a shortcut.
    pub fn wake_at(&self) -> Option<Instant> {
        match self {
            Self::X11(guard) => guard.wake_at(),
            Self::Wayland(_) | Self::Missing => None,
        }
    }

    /// Lets the desktop have a key that stays here.
    ///
    /// Under Wayland, nobody can press a key for the desktop.
    pub fn press_again(&mut self, key: KeyCode) {
        if let Self::X11(guard) = self {
            guard.press_again(key);
        }
    }

    pub fn set(&mut self, on: bool, pointed_at: bool) {
        match self {
            // With the pointer elsewhere, the keyboard is wanted there too.
            Self::X11(guard) => guard.set(on && pointed_at),
            Self::Wayland(guard) => guard.set(on),
            Self::Missing => {}
        }
    }
}

pub fn yield_focus(guard: &mut Guard) {
    if let Guard::Wayland(guard) = guard {
        guard.yield_focus();
    }
}

pub fn revoke_focus(guard: &mut Guard) {
    if let Guard::Wayland(guard) = guard {
        guard.revoke_focus();
    }
}

pub fn take_focus(guard: &Guard) -> bool {
    match guard {
        Guard::X11(guard) => guard.take_focus(),
        Guard::Wayland(guard) => return guard.take_focus(),
        Guard::Missing => {}
    }
    false
}
