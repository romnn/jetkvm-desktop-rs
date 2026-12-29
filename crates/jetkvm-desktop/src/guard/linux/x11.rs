//! Grabbing on winit's connection keeps keys in order with clicks and ends the grab with the process.
//! GNOME needs the same keyboard for its menus and screen lock.

use std::sync::Arc;
use std::time::{Duration, Instant};

use color_eyre::eyre;
use parking_lot::Mutex;
use winit::event_loop::OwnedDisplayHandle;
use winit::raw_window_handle::{HasDisplayHandle as _, RawDisplayHandle};
use x11_dl::xlib::{CurrentTime, False, GrabModeAsync, GrabSuccess, Xlib};

use super::lock;
use crate::WindowProxy;
use crate::tasks::Tasks;

/// Free the keyboard before GNOME's usual minimum idle time of one minute.
const IDLE: Duration = Duration::from_secs(50);

/// Leave the keyboard free until the user returns after the lock request.
const LOCKING: Duration = Duration::from_secs(5);

pub struct Guard {
    keyboard: Arc<Keyboard>,
    last_input: Instant,
}

/// The window and the logind listener can both release the grab.
pub struct Keyboard {
    xlib: Xlib,
    display: OwnedDisplayHandle,
    window: u64,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    grab: Grab,
    /// Releasing the lock shortcut must not take the keyboard back from the locker.
    locking_until: Option<Instant>,
}

#[derive(Default, PartialEq, Eq)]
enum Grab {
    #[default]
    Unavailable,
    Free,
    Held,
}

impl State {
    fn wants_grab(&self, on: bool, last_input: Instant, now: Instant) -> bool {
        on && self.grab != Grab::Unavailable
            && now < last_input + IDLE
            && self.locking_until.is_none_or(|until| last_input >= until)
    }

    fn release(&mut self, keyboard: &Keyboard) -> bool {
        if self.grab != Grab::Held {
            return false;
        }
        keyboard.ungrab();
        self.grab = Grab::Free;
        true
    }
}

/// Release the keyboard before the listener drops its sleep delay, even on cancellation.
pub struct Protection<'a> {
    keyboard: &'a Keyboard,
    _delay: zbus::OwnedFd,
}

impl Drop for Protection<'_> {
    fn drop(&mut self) {
        let mut state = self.keyboard.state.lock();
        state.release(self.keyboard);
        state.grab = Grab::Unavailable;
    }
}

impl Guard {
    pub fn new(
        display: OwnedDisplayHandle,
        window: u64,
        tasks: &mut Tasks,
        proxy: &WindowProxy,
    ) -> eyre::Result<Self> {
        let keyboard = Arc::new(Keyboard {
            xlib: Xlib::open()?,
            display,
            window,
            state: Mutex::default(),
        });
        tasks.spawn(lock::watch(Arc::clone(&keyboard), proxy.clone()));
        Ok(Self {
            keyboard,
            last_input: Instant::now(),
        })
    }

    pub fn let_go(&self) {
        self.keyboard.let_go();
    }

    pub fn input(&mut self) {
        self.last_input = Instant::now();
    }

    pub fn active(&self) -> bool {
        self.keyboard.state.lock().grab == Grab::Held
    }

    pub fn idle_at(&self) -> Option<Instant> {
        self.active().then_some(self.last_input + IDLE)
    }

    #[expect(unsafe_code, reason = "Xlib is a C interface")]
    pub fn held_at_focus(&self) -> Vec<u32> {
        let Some(display) = self.keyboard.display() else {
            return Vec::new();
        };
        let mut keys = [0; 32];
        // SAFETY: the display is live and XQueryKeymap writes exactly 32 bytes.
        unsafe { (self.keyboard.xlib.XQueryKeymap)(display, keys.as_mut_ptr()) };
        (0..256_u32)
            .zip(
                keys.into_iter()
                    .flat_map(|byte| (0..8).map(move |bit| byte & (1 << bit) != 0)),
            )
            .skip(8)
            .filter_map(|(code, down)| down.then_some(code - 8))
            .collect()
    }

    pub fn set(&self, on: bool) {
        let mut state = self.keyboard.state.lock();
        if !state.wants_grab(on, self.last_input, Instant::now()) {
            state.release(&self.keyboard);
        } else if state.grab == Grab::Free && self.keyboard.grab() {
            state.grab = Grab::Held;
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.set(false);
    }
}

impl Keyboard {
    pub fn protect(&self, delay: zbus::OwnedFd) -> Protection<'_> {
        self.state.lock().grab = Grab::Free;
        Protection {
            keyboard: self,
            _delay: delay,
        }
    }

    /// Returns whether GNOME may already have failed to lock because of this grab.
    pub fn let_go(&self) -> bool {
        let mut state = self.state.lock();
        state.locking_until = Some(Instant::now() + LOCKING);
        state.release(self)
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

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    #[gtest]
    fn only_fresh_input_can_reclaim_the_keyboard_after_idle_or_lock() {
        let input = Instant::now();
        let idle = input + Duration::from_secs(50);
        let mut state = State::default();
        expect_that!(state.wants_grab(true, input, input), eq(false));
        state.grab = Grab::Held;
        expect_that!(state.wants_grab(false, input, input), eq(false));
        let before = input + Duration::from_secs(49);
        expect_that!(state.wants_grab(true, input, before), eq(true));
        expect_that!(state.wants_grab(true, input, idle), eq(false));
        state.grab = Grab::Free;
        expect_that!(state.wants_grab(true, idle, idle), eq(true));

        state.locking_until = Some(input + LOCKING);
        let release = input + Duration::from_millis(100);
        let later = input + LOCKING;
        expect_that!(state.wants_grab(true, release, later), eq(false));
        expect_that!(state.wants_grab(true, later, later), eq(true));
    }
}
