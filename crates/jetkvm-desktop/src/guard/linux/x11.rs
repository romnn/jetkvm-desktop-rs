//! Grabbing on winit's connection keeps keys in order with clicks and ends the grab with the process.

use std::mem::MaybeUninit;
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, OptionExt as _};
use winit::event_loop::OwnedDisplayHandle;
use winit::keyboard::KeyCode;
use winit::platform::scancode::PhysicalKeyExtScancode as _;
use winit::raw_window_handle::{HasDisplayHandle as _, RawDisplayHandle};
use x11_dl::xlib::{
    Atom, CurrentTime, Display, False, GrabModeAsync, GrabSuccess, PropertyNotify, XEvent, Xlib,
};
use x11_dl::xlib_xcb::Xlib_xcb;
use x11rb::connection::Connection as _;
use x11rb::cookie::VoidCookie;
use x11rb::errors::ReplyError;
use x11rb::properties::WmClass;
use x11rb::protocol::ErrorKind;
use x11rb::protocol::xinput::{ConnectionExt as _, Device, GrabMode22, GrabOwner, GrabType};
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, GrabMode, KEY_PRESS_EVENT,
    KEY_RELEASE_EVENT, ModMask, PropMode, Window,
};
use x11rb::protocol::xtest::ConnectionExt as _;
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

/// How long the desktop keeps the keyboard after it was handed a key that stays here.
///
/// A program that the key opens gets the focus, or a grab of its own, in that time.
/// A key that nobody took comes back to the window in that time too, and is not handed over again.
const REGRAB_DELAY: Duration = Duration::from_millis(200);

pub struct Guard {
    xlib: Xlib,
    display: OwnedDisplayHandle,
    window: u64,
    grabbed: bool,
    regrab_at: Option<Instant>,
}

struct Screen {
    display: *mut Display,
    connection: XCBConnection,
    root: Window,
}

impl Guard {
    pub fn new(display: OwnedDisplayHandle, window: u64) -> eyre::Result<Self> {
        Ok(Self {
            xlib: Xlib::open()?,
            display,
            window,
            grabbed: false,
            regrab_at: None,
        })
    }

    pub fn captures(&self) -> bool {
        self.grabbed
    }

    pub fn wake_at(&self) -> Option<Instant> {
        self.regrab_at
    }

    pub fn take_focus(&self) {
        if let Err(err) = self.ask_for_focus() {
            tracing::debug!(%err, "could not take focus from another viewer");
        }
    }

    pub fn set(&mut self, on: bool) {
        if !on {
            self.regrab_at = None;
            if self.grabbed {
                self.ungrab();
                self.grabbed = false;
            }
            return;
        }
        if self.grabbed || self.regrab_at.is_some_and(|at| Instant::now() < at) {
            return;
        }
        self.regrab_at = None;
        self.grabbed = self.grab();
    }

    /// Presses a key that stays here anew for the desktop, which hears nothing of it under the grab.
    ///
    /// [`Self::set`] takes the keyboard back once [`Self::wake_at`] has passed.
    pub fn press_again(&mut self, key: KeyCode) {
        if self.grabbed
            && let Err(err) = self.hand_over(key)
        {
            tracing::warn!("the desktop does not get a key that stays here: {err:#}");
        }
    }

    fn hand_over(&mut self, key: KeyCode) -> eyre::Result<()> {
        // The X server counts the keys of Linux from 8 on.
        let place = key.to_scancode().ok_or_eyre("the key has no place")?;
        let key = u8::try_from(place + 8)?;
        let Screen {
            connection, root, ..
        } = self.screen()?;
        let held = connection.query_pointer(root)?.reply()?.mask;
        // The low byte has the modifiers as the server matches them against passive grabs.
        let held = ModMask::from(u16::from(held) & 0xff);
        // A program that listens to every key has heard this one already, and must not hear it twice.
        if !is_wanted(&connection, root, key, held)? {
            return Ok(());
        }
        self.set(false);
        // The server tells nobody of a second press of a key that is down.
        // The release at the end keeps the key from repeating for ever, so held on, it does its work once.
        let fake =
            |kind| connection.xtest_fake_input(kind, key, x11rb::CURRENT_TIME, root, 0, 0, 0);
        let cookies = [
            fake(KEY_RELEASE_EVENT)?,
            fake(KEY_PRESS_EVENT)?,
            fake(KEY_RELEASE_EVENT)?,
        ];
        for result in cookies.map(VoidCookie::check) {
            result?;
        }
        self.regrab_at = Some(Instant::now() + REGRAB_DELAY);
        Ok(())
    }

    /// Returns winit's own connection and root window, which keep the grab and keys in order.
    #[expect(unsafe_code, reason = "Xlib lends its XCB connection as a pointer")]
    fn screen(&self) -> eyre::Result<Screen> {
        let RawDisplayHandle::Xlib(handle) = self.display.display_handle()?.as_raw() else {
            eyre::bail!("the display is not an xlib one");
        };
        let display = handle
            .display
            .ok_or_eyre("the display is gone")?
            .as_ptr()
            .cast::<Display>();
        let screen = usize::try_from(handle.screen)?;
        let xlib = Xlib_xcb::open()?;
        // SAFETY: winit keeps the display and its XCB connection open for this handle.
        let connection = unsafe {
            let xcb = (xlib.XGetXCBConnection)(display.cast());
            XCBConnection::from_raw_xcb_connection(xcb, false)?
        };
        let root = connection
            .setup()
            .roots
            .get(screen)
            .ok_or_eyre("the screen is gone")?
            .root;
        Ok(Screen {
            display,
            connection,
            root,
        })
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
            (self.xlib.XFlush)(display);
        }
    }

    fn ask_for_focus(&self) -> eyre::Result<()> {
        let Screen {
            display,
            connection,
            root,
        } = self.screen()?;
        let window = Window::try_from(self.window)?;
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

/// Whether somebody, such as the desktop, has asked the X server for this shortcut.
///
/// The server refuses a shortcut that another program has.
/// It keeps those of the core protocol and of `XInput` 2, which GNOME uses, apart, so this asks for both.
fn is_wanted(
    connection: &XCBConnection,
    root: Window,
    key: u8,
    held: ModMask,
) -> eyre::Result<bool> {
    let mode = GrabMode::ASYNC;
    let taken = connection.grab_key(false, root, held, key, mode, mode)?;
    match taken.check() {
        Ok(()) => connection.ungrab_key(key, root, held)?.check()?,
        Err(ReplyError::X11Error(err)) if err.error_kind == ErrorKind::Access => return Ok(true),
        Err(err) => return Err(err.into()),
    }
    let (key, held) = (u32::from(key), [u32::from(u16::from(held))]);
    let (keyboard, kind) = (Device::ALL_MASTER, GrabType::KEYCODE);
    let refused = connection
        .xinput_xi_passive_grab_device(
            x11rb::CURRENT_TIME,
            root,
            x11rb::NONE,
            key,
            keyboard,
            kind,
            GrabMode22::ASYNC,
            mode,
            GrabOwner::NO_OWNER,
            &[],
            &held,
        )?
        .reply()?;
    if refused.modifiers.is_empty() {
        connection
            .xinput_xi_passive_ungrab_device(root, key, keyboard, kind, &held)?
            .check()?;
        return Ok(false);
    }
    Ok(true)
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.set(false);
    }
}
