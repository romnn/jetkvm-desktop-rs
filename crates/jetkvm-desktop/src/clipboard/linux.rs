use std::time::{Duration, Instant};

use color_eyre::eyre::{self, OptionExt as _};
use tokio::io::AsyncReadExt as _;
use tokio::net::unix::pipe;
use tokio::task::block_in_place;
use wl_clipboard_rs::paste::Seat;
use wl_clipboard_rs::utils::{PrimarySelectionCheckError, is_primary_selection_supported};
use wl_clipboard_rs::watch::{self, ClipboardEvent, Watcher};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE};

use super::Held;

/// The type that a password manager offers beside a secret text.
const MARK: &str = "x-kde-passwordManagerHint";

/// The types of a plain text on Wayland, the best first.
const PLAIN: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];

/// How long the program that owns the clipboard has to answer, as long as `arboard` gives it.
const PATIENCE: Duration = Duration::from_secs(4);

/// How many bytes are read of a text on Wayland, far more than the target takes.
const LIMIT: u64 = 1 << 20;

/// Reads the clipboard that `arboard` writes.
pub enum Reader {
    Wayland,
    /// X11, or Xwayland where the compositor lets no app without a window in, as on GNOME.
    X11(arboard::Clipboard),
}

impl Reader {
    pub fn open() -> eyre::Result<Self> {
        if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|display| !display.is_empty()) {
            match is_primary_selection_supported() {
                Ok(_) => return Ok(Self::Wayland),
                Err(PrimarySelectionCheckError::MissingProtocol) => {}
                // `arboard` may get in a moment later, and read there what was checked on X11.
                Err(err) => return Err(err.into()),
            }
        }
        Ok(Self::X11(arboard::Clipboard::new()?))
    }

    /// Reads the text, of which one that is marked is withheld unless `secrets` are wanted too.
    ///
    /// # Errors
    ///
    /// Fails when the clipboard cannot be read, or nothing tells whether what it holds is marked.
    pub async fn read(&mut self, secrets: bool) -> eyre::Result<Held> {
        match self {
            Self::Wayland => wayland(secrets).await,
            Self::X11(clipboard) => block_in_place(|| x11(clipboard, secrets)),
        }
    }
}

/// Takes one offer, which has the types and gives the text.
async fn wayland(secrets: bool) -> eyre::Result<Held> {
    // It stays until the text is read, as the compositor may drop the request of one that left.
    let mut watcher =
        block_in_place(|| Watcher::new(watch::ClipboardType::Regular, Seat::Unspecified))?;
    // Its first event is what the clipboard holds now, and there is no waiting for another.
    watcher.cancel_handle().cancel();
    let Some(ClipboardEvent::Changed {
        mime_types: types,
        mut offer,
        ..
    }) = block_in_place(|| watcher.next_event())?
    else {
        return Ok(Held::Text(String::new()));
    };
    let is_marked = types.iter().any(|offered| offered == MARK);
    if is_marked && !secrets {
        return Ok(Held::Withheld);
    }
    let plain = PLAIN.iter().find_map(|plain| {
        let mut types = types.iter();
        types.find(|offered| offered.eq_ignore_ascii_case(plain))
    });
    let Some(plain) = plain else {
        return Ok(Held::Text(String::new()));
    };
    let mut text = Vec::new();
    let mut pipe = pipe::Receiver::from_owned_fd(offer.receive(plain)?.into())?.take(LIMIT);
    tokio::time::timeout(PATIENCE, pipe.read_to_end(&mut text)).await??;
    if pipe.limit() == 0 {
        return Ok(Held::TooLong);
    }
    let text = String::from_utf8(text)?;
    Ok(if is_marked {
        Held::Secret(text)
    } else {
        Held::Text(text)
    })
}

/// Looks for the mark among the types that the clipboard's owner lists, and reads the text if that may be
/// read and no other program became the owner meanwhile, as each does that copies.
fn x11(clipboard: &mut arboard::Clipboard, secrets: bool) -> eyre::Result<Held> {
    let text = |clipboard: &mut arboard::Clipboard| match clipboard.get_text() {
        Err(arboard::Error::ContentNotAvailable) => Ok(String::new()),
        text => text,
    };
    let (connection, screen) = x11rb::connect(None)?;
    let atom = |name: &str| -> eyre::Result<Atom> {
        Ok(connection
            .intern_atom(false, name.as_bytes())?
            .reply()?
            .atom)
    };
    let selection = atom("CLIPBOARD")?;
    let window = window(&connection, screen)?;

    connection.xfixes_query_version(5, 0)?.reply()?;
    connection
        .xfixes_select_selection_input(window, selection, SelectionEventMask::SET_SELECTION_OWNER)?
        .check()?;
    if connection.get_selection_owner(selection)?.reply()?.owner == NONE {
        return Ok(Held::Text(String::new()));
    }

    let targets = atom("TARGETS")?;
    connection
        .convert_selection(window, selection, targets, targets, CURRENT_TIME)?
        .check()?;
    wait_for_answer(&connection)?;
    let list = connection
        .get_property(true, window, targets, AtomEnum::ATOM, 0, 4096)?
        .reply()?;
    eyre::ensure!(
        list.type_ == Atom::from(AtomEnum::ATOM) && list.bytes_after == 0,
        "its owner lists its types only in part"
    );
    let mark = atom(MARK)?;
    let mut types = list.value32().ok_or_eyre("its owner lists no types")?;
    let is_marked = types.any(|listed| listed == mark);
    if is_marked && !secrets {
        return Ok(Held::Withheld);
    }

    let text = text(clipboard)?;
    // The X server sends its answers and events in order.
    connection.sync()?;
    while let Some(event) = connection.poll_for_event()? {
        if let Event::XfixesSelectionNotify(_) = event {
            eyre::bail!("another program copied something meanwhile");
        }
    }
    Ok(if is_marked {
        Held::Secret(text)
    } else {
        Held::Text(text)
    })
}

/// Creates a window that is never shown, for the answers and events to go to.
fn window(connection: &RustConnection, screen: usize) -> eyre::Result<Window> {
    let screen = connection
        .setup()
        .roots
        .get(screen)
        .ok_or_eyre("no screen")?;
    let window = connection.generate_id()?;
    connection
        .create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            screen.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )?
        .check()?;
    Ok(window)
}

fn wait_for_answer(connection: &RustConnection) -> eyre::Result<()> {
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        match connection.poll_for_event()? {
            Some(Event::SelectionNotify(answer)) if answer.property == NONE => {
                eyre::bail!("its owner does not list its types");
            }
            Some(Event::SelectionNotify(_)) => return Ok(()),
            Some(Event::XfixesSelectionNotify(_)) => {
                eyre::bail!("another program copied something meanwhile");
            }
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    eyre::bail!("its owner does not answer");
}
