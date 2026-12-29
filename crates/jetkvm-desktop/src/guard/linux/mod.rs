//! Linux delivers desktop shortcuts through the same window as ordinary keys.

mod wayland;
mod x11;

use winit::event_loop::ActiveEventLoop;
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

    pub fn take_focus(&self) {
        if let Self::X11(guard) = self {
            guard.take_focus();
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
