//! Grabbing on winit's connection keeps keys in order with clicks and ends the grab with the process.

use color_eyre::eyre;
use winit::event_loop::OwnedDisplayHandle;
use winit::raw_window_handle::{HasDisplayHandle as _, RawDisplayHandle};
use x11_dl::xlib::{CurrentTime, False, GrabModeAsync, GrabSuccess, Xlib};

pub struct Guard {
    xlib: Xlib,
    display: OwnedDisplayHandle,
    window: u64,
    grabbed: bool,
}

impl Guard {
    pub fn new(display: OwnedDisplayHandle, window: u64) -> eyre::Result<Self> {
        Ok(Self {
            xlib: Xlib::open()?,
            display,
            window,
            grabbed: false,
        })
    }

    pub fn captures(&self) -> bool {
        self.grabbed
    }

    pub fn set(&mut self, on: bool) {
        if on && !self.grabbed {
            self.grabbed = self.grab();
        } else if !on && self.grabbed {
            self.ungrab();
            self.grabbed = false;
        }
    }

    #[expect(unsafe_code, reason = "Xlib is a C interface")]
    fn grab(&self) -> bool {
        let Self { xlib, window, .. } = self;
        let Some(display) = self.display() else {
            return false;
        };
        let (mode, time) = (GrabModeAsync, CurrentTime);
        // SAFETY: winit keeps the display open for this handle and initializes Xlib for multiple threads.
        // A window that is gone is an error that winit's handler takes.
        let taken = unsafe { (xlib.XGrabKeyboard)(display, *window, False, mode, mode, time) };
        taken == GrabSuccess
    }

    #[expect(unsafe_code, reason = "Xlib is a C interface")]
    fn ungrab(&self) {
        let Some(display) = self.display() else {
            return;
        };
        // SAFETY: as for the grab.
        unsafe {
            (self.xlib.XUngrabKeyboard)(display, CurrentTime);
            // The locker uses another connection and must see the release before the next lock request.
            (self.xlib.XSync)(display, False);
        }
    }

    fn display(&self) -> Option<*mut x11_dl::xlib::Display> {
        let handle = self.display.display_handle().ok()?;
        match handle.as_raw() {
            RawDisplayHandle::Xlib(handle) => Some(handle.display?.as_ptr().cast()),
            _ => None,
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.set(false);
    }
}
