//! Asks a Wayland desktop to leave its shortcuts to the window, with `keyboard-shortcuts-inhibit`.
//!
//! The desktop decides, and GNOME asks the user the first time.
//! It gives the shortcuts to the window that has the focus only, and has a way of its own to take them back.
//! winit gets the keys as always.

use std::ffi::c_void;
use std::ptr::NonNull;

use color_eyre::eyre;
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy as _, QueueHandle, delegate_noop};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1 as Manager,
    zwp_keyboard_shortcuts_inhibitor_v1::{Event, ZwpKeyboardShortcutsInhibitorV1 as Inhibitor},
};
use winit::event_loop::OwnedDisplayHandle;
use winit::raw_window_handle::{HasDisplayHandle as _, RawDisplayHandle};

pub struct Guard {
    connection: Connection,
    events: EventQueue<Answers>,
    manager: Manager,
    seat: WlSeat,
    surface: WlSurface,
    answers: Answers,
    _display: OwnedDisplayHandle,
}

#[derive(Default)]
struct Answers {
    inhibitor: Option<Inhibitor>,
    active: bool,
}

impl Answers {
    // Without a request the compositor can still pass through an unbound Super key.
    fn allows_super_tap(&self) -> bool {
        self.inhibitor.is_none() || self.active
    }
}

impl Guard {
    #[expect(
        unsafe_code,
        reason = "winit gives its connection and its surface away as pointers only"
    )]
    pub fn new(display: OwnedDisplayHandle, surface: NonNull<c_void>) -> eyre::Result<Self> {
        let RawDisplayHandle::Wayland(handle) = display.display_handle()?.as_raw() else {
            eyre::bail!("the display is not a wayland one");
        };
        // SAFETY: the guard keeps winit's connection open.
        let backend = unsafe { Backend::from_foreign_display(handle.display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        // SAFETY: this is the surface of the window, which goes after the guard.
        let surface =
            unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.as_ptr().cast()) };
        let surface = WlSurface::from_id(&connection, surface?)?;
        let (globals, events) = registry_queue_init::<Answers>(&connection)?;
        let queue = events.handle();
        Ok(Self {
            manager: globals.bind(&queue, 1..=1, ())?,
            seat: globals.bind(&queue, 1..=5, ())?,
            connection,
            events,
            surface,
            answers: Answers::default(),
            _display: display,
        })
    }

    pub fn allows_super_tap(&mut self) -> bool {
        if let Err(err) = self.events.dispatch_pending(&mut self.answers) {
            tracing::warn!(%err, "could not read the desktop’s reply about shortcuts");
            return false;
        }
        self.answers.allows_super_tap()
    }

    pub fn set(&mut self, on: bool) {
        if on == self.answers.inhibitor.is_some() {
            return;
        }
        if let Some(inhibitor) = self.answers.inhibitor.take() {
            self.answers.active = false;
            inhibitor.destroy();
        } else {
            let queue = self.events.handle();
            self.answers.inhibitor =
                Some(
                    self.manager
                        .inhibit_shortcuts(&self.surface, &self.seat, &queue, ()),
                );
        }
        if let Err(err) = self.connection.flush() {
            tracing::warn!(%err, "the desktop did not hear who gets its shortcuts");
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.set(false);
        self.manager.destroy();
        if self.seat.version() >= 5 {
            self.seat.release();
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Answers {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<Inhibitor, ()> for Answers {
    fn event(
        answers: &mut Self,
        inhibitor: &Inhibitor,
        event: Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if answers.inhibitor.as_ref() == Some(inhibitor) {
            answers.active = matches!(event, Event::Active);
        }
    }
}

delegate_noop!(Answers: ignore WlSeat);
delegate_noop!(Answers: Manager);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Keys;
    use crate::input::tests::{deliver, stroke};
    use googletest::prelude::*;
    use jetkvm_desktop_client::hid::ClientMessage;
    use winit::event::ElementState::{Pressed, Released};
    use winit::keyboard::KeyCode::SuperLeft;

    #[gtest]
    fn a_delivered_super_tap_needs_no_inhibition_request() {
        let answers = Answers::default();
        let mut keys = Keys::default();
        let press = stroke(SuperLeft, Pressed);
        let key = crate::keymap::usage(SuperLeft).unwrap();
        assert!(keys.take(key, Pressed, false));
        assert!(keys.wait_for_super(press, || answers.allows_super_tap()));
        let report = |pressed| ClientMessage::Keypress { key, pressed };
        expect_that!(
            deliver(&mut keys, stroke(SuperLeft, Released), &[]),
            elements_are![eq(&report(true)), eq(&report(false))]
        );
    }
}
