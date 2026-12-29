//! Grabbing on winit's connection keeps keys in order with clicks and ends the grab with the process.

use std::mem::MaybeUninit;

use color_eyre::eyre;
use winit::event_loop::OwnedDisplayHandle;
use winit::raw_window_handle::{HasDisplayHandle as _, RawDisplayHandle};
use x11_dl::xlib::{
    Atom, CurrentTime, Display, False, GrabModeAsync, GrabSuccess, PropertyNotify, XEvent, Xlib,
};
use x11_dl::xlib_xcb::Xlib_xcb;
use x11rb::connection::Connection as _;
use x11rb::properties::WmClass;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, PropMode,
};
use x11rb::wrapper::ConnectionExt as _;
use x11rb::xcb_ffi::XCBConnection;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        active_window: b"_NET_ACTIVE_WINDOW".as_slice(),
        state: b"_NET_WM_STATE".as_slice(),
        fullscreen: b"_NET_WM_STATE_FULLSCREEN".as_slice(),
        timestamp: b"_JETKVM_DESKTOP_TIMESTAMP".as_slice(),
    }
}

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

    pub fn take_focus(&self) {
        if let Err(err) = self.ask_for_focus() {
            tracing::debug!(%err, "could not take focus from another viewer");
        }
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

    fn ask_for_focus(&self) -> eyre::Result<()> {
        let RawDisplayHandle::Xlib(handle) = self.display.display_handle()?.as_raw() else {
            return Ok(());
        };
        let Some(display) = handle.display.map(|ptr| ptr.as_ptr().cast::<Display>()) else {
            return Ok(());
        };
        let (window, screen) = (u32::try_from(self.window)?, usize::try_from(handle.screen)?);
        let xlib_xcb = Xlib_xcb::open()?;
        // SAFETY: `winit` owns the display and its XCB connection for the lifetime of `self.display`.
        #[expect(unsafe_code, reason = "Xlib lends its XCB connection as a pointer")]
        let connection = unsafe {
            let xcb = (xlib_xcb.XGetXCBConnection)(display.cast());
            XCBConnection::from_raw_xcb_connection(xcb, false)?
        };
        let Some(root) = connection.setup().roots.get(screen).map(|root| root.root) else {
            return Ok(());
        };
        let atoms = Atoms::new(&connection)?.reply()?;
        let Some(active) = connection
            .get_property(false, root, atoms.active_window, AtomEnum::WINDOW, 0, 1)?
            .reply()?
            .value32()
            .and_then(|mut windows| windows.next())
            .filter(|&active| active != 0 && active != window)
        else {
            return Ok(());
        };
        let (own_class, active_class) = (
            WmClass::get(&connection, window)?,
            WmClass::get(&connection, active)?,
        );
        let state =
            connection.get_property(false, active, atoms.state, AtomEnum::ATOM, 0, u32::MAX)?;
        let (Some(own), Some(other)) = (own_class.reply()?, active_class.reply()?) else {
            return Ok(());
        };
        let is_full = state
            .reply()?
            .value32()
            .is_some_and(|mut states| states.any(|atom| atom == atoms.fullscreen));
        if own.class().is_empty() || other.class() != own.class() || !is_full {
            return Ok(());
        }
        // `winit::Window::focus_window` sends `CurrentTime`, which X11 focus-stealing prevention ignores.
        connection
            .change_property8(
                PropMode::APPEND,
                window,
                atoms.timestamp,
                AtomEnum::STRING,
                &[],
            )?
            .ignore_error();
        connection.flush()?;
        let time = self.server_time(display, atoms.timestamp);
        let message = ClientMessageEvent::new(32, window, atoms.active_window, [1, time, 0, 0, 0]);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        connection
            .send_event(false, root, mask, message)?
            .ignore_error();
        connection.flush()?;
        Ok(())
    }

    #[expect(unsafe_code, reason = "Xlib is a C interface")]
    fn server_time(&self, display: *mut Display, atom: u32) -> u32 {
        unsafe extern "C" fn matches(
            _: *mut Display,
            event: *mut XEvent,
            arg: *mut std::ffi::c_char,
        ) -> std::ffi::c_int {
            // SAFETY: `XCheckIfEvent` passes a live `XEvent` and the atom in `arg`.
            // `property` is read only when `get_type()` is `PropertyNotify`.
            unsafe {
                let event = &*event;
                i32::from(
                    event.get_type() == PropertyNotify
                        && Atom::try_from(arg.addr()) == Ok(event.property.atom),
                )
            }
        }
        let mut event = MaybeUninit::<XEvent>::uninit();
        let arg = std::ptr::without_provenance_mut(usize::try_from(atom).unwrap_or(0));
        // SAFETY: `winit` keeps `display` open and initialized for multiple threads.
        // `XSync` pulls the `PropertyNotify` from `change_property8` into Xlib's queue, and
        // `XCheckIfEvent` initializes `event` before returning non-zero.
        unsafe {
            (self.xlib.XSync)(display, False);
            if (self.xlib.XCheckIfEvent)(display, event.as_mut_ptr(), Some(matches), arg) == False {
                return x11rb::CURRENT_TIME;
            }
            u32::try_from(event.assume_init().property.time).unwrap_or(x11rb::CURRENT_TIME)
        }
    }

    fn display(&self) -> Option<*mut Display> {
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
