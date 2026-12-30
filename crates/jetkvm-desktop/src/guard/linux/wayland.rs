//! Asks a Wayland desktop to leave its shortcuts to the window, with `keyboard-shortcuts-inhibit`.
//! Hands focus between full-screen viewers with `xdg-activation-v1` (ADR 84).
//!
//! The desktop decides, and GNOME asks the user the first time.
//! It gives the shortcuts to the window that has the focus only, and has a way of its own to take them back.
//! winit gets the keys as always.

use std::ffi::c_void;
use std::fs::{self, File, Permissions};
use std::io::{ErrorKind, Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::time::{Duration, SystemTime};

use color_eyre::eyre;
use etcetera::BaseStrategy as _;
use tempfile::NamedTempFile;
use wayland_client::WEnum;
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_keyboard::{Event as KeyEvent, KeyState, WlKeyboard};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, Capability, WlSeat};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy as _, QueueHandle, delegate_noop};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1 as Manager,
    zwp_keyboard_shortcuts_inhibitor_v1::{Event, ZwpKeyboardShortcutsInhibitorV1 as Inhibitor},
};
use wayland_protocols::xdg::activation::v1::client::{
    xdg_activation_token_v1::{self, XdgActivationTokenV1 as ActivationToken},
    xdg_activation_v1::XdgActivationV1 as Activation,
};
use winit::event_loop::OwnedDisplayHandle;
use winit::raw_window_handle::{HasDisplayHandle as _, RawDisplayHandle};

const TOKEN_MAX_AGE: Duration = Duration::from_secs(1);

pub struct Guard {
    connection: Connection,
    events: EventQueue<Answers>,
    manager: Option<Manager>,
    activation: Option<Activation>,
    token_path: Option<PathBuf>,
    last_token: Option<String>,
    seat: WlSeat,
    surface: WlSurface,
    answers: Answers,
    _display: OwnedDisplayHandle,
}

#[derive(Default)]
struct Answers {
    surface: Option<WlSurface>,
    inhibitor: Option<Inhibitor>,
    active: bool,
    keyboard: Option<WlKeyboard>,
    focus_serial: Option<u32>,
    token: Option<String>,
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
        let (globals, mut events) = registry_queue_init::<Answers>(&connection)?;
        let queue = events.handle();
        let manager: Option<Manager> = globals.bind(&queue, 1..=1, ()).ok();
        let seat: WlSeat = globals.bind(&queue, 1..=5, ())?;
        let runtime = etcetera::choose_base_strategy()
            .ok()
            .and_then(|base| base.runtime_dir());
        let token_path = runtime.map(|dir| dir.join(crate::NAME).join("focus-token"));
        let activation: Option<Activation> = globals.bind(&queue, 1..=1, ()).ok();
        if manager.is_none() && (activation.is_none() || token_path.is_none()) {
            eyre::bail!("the desktop supports neither shortcuts inhibit nor activation");
        }
        if manager.is_none() {
            tracing::warn!("the shortcuts of this desktop stay here: shortcuts inhibit is absent");
        }
        let mut answers = Answers::default();
        if activation.is_some() && token_path.is_some() {
            answers.surface = Some(surface.clone());
            events.roundtrip(&mut answers)?;
            if answers.keyboard.is_some() {
                events.roundtrip(&mut answers)?;
            }
        }
        Ok(Self {
            manager,
            activation,
            token_path,
            last_token: None,
            seat,
            connection,
            events,
            surface,
            answers,
            _display: display,
        })
    }

    pub fn captures(&mut self) -> bool {
        if let Err(err) = self.events.dispatch_pending(&mut self.answers) {
            tracing::warn!(%err, "could not read the desktop’s reply about shortcuts");
            return false;
        }
        self.answers.active
    }

    pub fn set(&mut self, on: bool) {
        let Some(manager) = &self.manager else {
            return;
        };
        if on == self.answers.inhibitor.is_some() {
            return;
        }
        if let Some(inhibitor) = self.answers.inhibitor.take() {
            self.answers.active = false;
            inhibitor.destroy();
        } else {
            let queue = self.events.handle();
            self.answers.inhibitor =
                Some(manager.inhibit_shortcuts(&self.surface, &self.seat, &queue, ()));
        }
        if let Err(err) = self.connection.flush() {
            tracing::warn!(%err, "the desktop did not hear who gets its shortcuts");
        }
    }

    /// Writes a fresh `xdg_activation_v1` token from this window's latest keyboard serial.
    pub fn yield_focus(&mut self) {
        if let (Some(activation), Some(path)) = (&self.activation, &self.token_path)
            && self.events.dispatch_pending(&mut self.answers).is_ok()
            && let Some(serial) = self.answers.focus_serial
        {
            self.answers.token = None;
            let request = activation.get_activation_token(&self.events.handle(), ());
            request.set_serial(serial, &self.seat);
            request.set_surface(&self.surface);
            request.commit();
            let done = self.events.roundtrip(&mut self.answers);
            request.destroy();
            if done.is_ok()
                && let Some(token) = self.answers.token.take()
            {
                match write_token(path, &token) {
                    Ok(()) => self.last_token = Some(token),
                    Err(err) => tracing::debug!(%err, "could not write focus token"),
                }
            }
        }
    }

    /// Removes a leftover token file written by this viewer if no other viewer replaced it.
    pub fn revoke_focus(&mut self) {
        if let (Some(path), Some(token)) = (&self.token_path, self.last_token.take()) {
            revoke_token(path, &token);
        }
    }

    /// Activates this window if a fresh token is waiting, returning whether to keep checking.
    pub fn take_focus(&self) -> bool {
        let (Some(activation), Some(path)) = (&self.activation, &self.token_path) else {
            return false;
        };
        let Some(token) = take_token(path, SystemTime::now()) else {
            return true;
        };
        activation.activate(token, &self.surface);
        if let Err(err) = self.connection.flush() {
            tracing::debug!(%err, "sending activation token failed");
        }
        false
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.revoke_focus();
        self.set(false);
        if let Some(manager) = &self.manager {
            manager.destroy();
        }
        if let Some(activation) = &self.activation {
            activation.destroy();
        }
        if let Some(keyboard) = &self.answers.keyboard
            && keyboard.version() >= 3
        {
            keyboard.release();
        }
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

impl Dispatch<WlSeat, ()> for Answers {
    fn event(
        answers: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities { capabilities } = event
            && answers.surface.is_some()
            && answers.keyboard.is_none()
            && matches!(capabilities, WEnum::Value(caps) if caps.contains(Capability::Keyboard))
        {
            answers.keyboard = Some(seat.get_keyboard(queue, ()));
        }
    }
}

impl Dispatch<WlKeyboard, ()> for Answers {
    fn event(
        answers: &mut Self,
        _: &WlKeyboard,
        event: KeyEvent,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            KeyEvent::Enter {
                serial, surface, ..
            } if answers.surface.as_ref() == Some(&surface) => {
                answers.focus_serial = Some(serial);
            }
            KeyEvent::Leave { surface, .. } if answers.surface.as_ref() == Some(&surface) => {
                answers.focus_serial = None;
            }
            // Mutter rejects pointer serials once the pointer leaves, while keyboard serials stay valid.
            KeyEvent::Key {
                serial,
                state: WEnum::Value(KeyState::Pressed | KeyState::Released),
                ..
            } if answers.focus_serial.is_some() => {
                answers.focus_serial = Some(serial);
            }
            _ => {}
        }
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

impl Dispatch<ActivationToken, ()> for Answers {
    fn event(
        answers: &mut Self,
        _: &ActivationToken,
        event: xdg_activation_token_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            answers.token = Some(token);
        }
    }
}

delegate_noop!(Answers: Manager);
delegate_noop!(Answers: Activation);

fn write_token(path: &Path, token: &str) -> std::io::Result<()> {
    let dir = path.parent().ok_or(ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, Permissions::from_mode(0o700))?;
    let mut file = NamedTempFile::new_in(dir)?;
    file.write_all(token.as_bytes())?;
    file.persist(path).map(drop).map_err(|err| err.error)
}

fn take_token(path: &Path, now: SystemTime) -> Option<String> {
    let file = File::open(path).ok()?;
    if let Err(err) = fs::remove_file(path)
        && err.kind() != ErrorKind::NotFound
    {
        tracing::debug!(%err, "removing focus token failed");
    }
    let modified = file.metadata().ok()?.modified().ok()?;
    let mut token = String::new();
    if now.duration_since(modified).ok()? < TOKEN_MAX_AGE {
        file.take(1024).read_to_string(&mut token).ok()?;
    }
    Some(token.trim().to_owned()).filter(|token| !token.is_empty())
}

fn revoke_token(path: &Path, expected: &str) {
    let Ok(file) = File::open(path) else {
        return;
    };
    let mut content = String::new();
    if file.take(1024).read_to_string(&mut content).is_ok()
        && content.trim() == expected
        && let Err(err) = fs::remove_file(path)
        && err.kind() != ErrorKind::NotFound
    {
        tracing::debug!(%err, "removing focus token failed");
    }
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;

    use super::*;

    /// The token file is user-only, consumed on read, revocable, and discarded after one second.
    #[test]
    fn token_file_enforces_rights_removal_and_age() -> eyre::Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join(crate::NAME);
        let path = dir.join("focus-token");
        let mode = |item: &Path| fs::metadata(item).map(|meta| meta.permissions().mode() & 0o777);
        let ms = Duration::from_millis;
        write_token(&path, "first")?;
        write_token(&path, "second")?;
        assert_that!(mode(&dir)?, eq(0o700));
        assert_that!(mode(&path)?, eq(0o600));
        revoke_token(&path, "first");
        assert_that!(path.exists(), eq(true));
        revoke_token(&path, "second");
        assert_that!(path.exists(), eq(false));
        write_token(&path, "second")?;
        let modified = fs::metadata(&path)?.modified()?;
        assert_that!(take_token(&path, modified + ms(999)), some(eq("second")));
        assert_that!(path.exists(), eq(false));
        assert_that!(take_token(&path, modified), none());
        for delta in [Some(TOKEN_MAX_AGE), None] {
            write_token(&path, "stale")?;
            let modified = fs::metadata(&path)?.modified()?;
            let now = delta.map_or_else(|| modified - ms(1), |age| modified + age);
            assert_that!(take_token(&path, now), none());
            assert_that!(path.exists(), eq(false));
        }
        Ok(())
    }
}
