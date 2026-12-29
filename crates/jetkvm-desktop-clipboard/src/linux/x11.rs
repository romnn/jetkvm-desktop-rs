//! The X11 selection owner lists the types it offers.
//! The server tells us if the owner changed while `arboard` read the content.

use std::thread;
use std::time::{Duration, Instant};

use arboard::{GetExtLinux as _, LinuxClipboardKind};
use wl_clipboard_rs::paste::ClipboardType;
use x11rb::connection::Connection as _;
use x11rb::errors::ReplyOrIdError;
use x11rb::protocol::Event;
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE};

use super::{MARK, PATIENCE, Watch, desktop};
use crate::{Error, Held, classify, if_there};

pub fn read(
    clipboard: &mut arboard::Clipboard,
    kind: ClipboardType,
    secrets: bool,
) -> Result<Held, Error> {
    let owner = Owner::connect(kind)?;
    let selection = owner.selection;
    let current = owner.connection.get_selection_owner(selection);
    let current = current.map_err(desktop)?.reply().map_err(desktop)?;
    if current.owner == NONE {
        return Ok(Held::Nothing);
    }
    let types = owner.types()?;
    let is_marked = types.contains(&owner.atom(MARK)?);
    if is_marked && !secrets {
        return Ok(Held::Secret(None));
    }
    let selection = match kind {
        ClipboardType::Regular => LinuxClipboardKind::Clipboard,
        ClipboardType::Primary => LinuxClipboardKind::Primary,
    };
    let plain = if_there(clipboard.get().clipboard(selection).text())?;
    owner.check_unchanged()?;
    Ok(classify(plain, is_marked))
}

pub fn watch(tell: impl Fn() + Send + 'static) -> Result<Watch, Error> {
    let Owner { connection, .. } = Owner::connect(ClipboardType::Regular)?;
    Ok(Box::new(move || {
        while let Ok(event) = connection.wait_for_event() {
            if matches!(event, Event::XfixesSelectionNotify(_)) {
                tell();
            }
        }
    }))
}

/// The program that copied, of which the X server says when another one takes its place.
struct Owner {
    connection: RustConnection,
    /// A window that is never shown, for the answers and the events to go to.
    window: Window,
    /// The clipboard, among the selections of an X server.
    selection: Atom,
}

impl Owner {
    fn connect(kind: ClipboardType) -> Result<Self, Error> {
        let (connection, screen) = x11rb::connect(None).map_err(desktop)?;
        let roots = &connection.setup().roots;
        let root = roots.get(screen).ok_or(Error::Unmarked)?.root;
        let create = || -> Result<_, ReplyOrIdError> {
            let selection = match kind {
                ClipboardType::Regular => {
                    connection.intern_atom(false, b"CLIPBOARD")?.reply()?.atom
                }
                ClipboardType::Primary => AtomEnum::PRIMARY.into(),
            };
            let window = connection.generate_id()?;
            let look = CreateWindowAux::new();
            connection
                .create_window(
                    COPY_DEPTH_FROM_PARENT,
                    window,
                    root,
                    0,
                    0,
                    1,
                    1,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    COPY_FROM_PARENT,
                    &look,
                )?
                .check()?;
            connection.xfixes_query_version(5, 0)?.reply()?;
            let new_owner = SelectionEventMask::SET_SELECTION_OWNER;
            connection
                .xfixes_select_selection_input(window, selection, new_owner)?
                .check()?;
            Ok((window, selection))
        };
        let (window, selection) = create().map_err(desktop)?;
        Ok(Self {
            connection,
            window,
            selection,
        })
    }

    fn atom(&self, name: &str) -> Result<Atom, Error> {
        let atom = self.connection.intern_atom(false, name.as_bytes());
        Ok(atom.map_err(desktop)?.reply().map_err(desktop)?.atom)
    }

    /// Returns the types that the program lists.
    fn types(&self) -> Result<Vec<Atom>, Error> {
        let Self {
            connection,
            window,
            selection,
        } = self;
        let targets = self.atom("TARGETS")?;
        connection
            .convert_selection(*window, *selection, targets, targets, CURRENT_TIME)
            .map_err(desktop)?
            .check()
            .map_err(desktop)?;
        self.wait_for_answer()?;
        let list = connection
            .get_property(true, *window, targets, AtomEnum::ATOM, 0, 4096)
            .map_err(desktop)?
            .reply()
            .map_err(desktop)?;
        // A mark can be in the part that is missing.
        if list.type_ != Atom::from(AtomEnum::ATOM) || list.bytes_after != 0 {
            return Err(Error::Unmarked);
        }
        Ok(list.value32().ok_or(Error::Unmarked)?.collect())
    }

    fn wait_for_answer(&self) -> Result<(), Error> {
        let deadline = Instant::now() + PATIENCE;
        while Instant::now() < deadline {
            match self.connection.poll_for_event().map_err(desktop)? {
                Some(Event::SelectionNotify(answer)) if answer.property == NONE => {
                    return Err(Error::Unmarked);
                }
                Some(Event::SelectionNotify(_)) => return Ok(()),
                Some(Event::XfixesSelectionNotify(_)) => return Err(Error::Changed),
                Some(_) => {}
                None => thread::sleep(Duration::from_millis(1)),
            }
        }
        Err(Error::Silent)
    }

    /// Checks that nobody else copied anything up to now.
    fn check_unchanged(&self) -> Result<(), Error> {
        // The X server sends its answers and events in order.
        self.connection.sync().map_err(desktop)?;
        while let Some(event) = self.connection.poll_for_event().map_err(desktop)? {
            if let Event::XfixesSelectionNotify(_) = event {
                return Err(Error::Changed);
            }
        }
        Ok(())
    }
}
