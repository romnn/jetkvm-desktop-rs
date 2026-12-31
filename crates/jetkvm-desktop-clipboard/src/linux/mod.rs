//! The clipboard under X11 and Wayland, read as `arboard` writes it.

mod wayland;
mod x11;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use arboard::{LinuxClipboardKind, SetExtLinux as _};
use wl_clipboard_rs::paste::ClipboardType;
use wl_clipboard_rs::utils::{PrimarySelectionCheckError, is_primary_selection_supported};

use crate::{Clipboard, Error, Held, Reading};

/// The type that a password manager offers beside a secret, on both.
const MARK: &str = "x-kde-passwordManagerHint";
const PNG: &str = "image/png";
const HTML: &str = "text/html";
const FILES: &str = "text/uri-list";

/// How long the program that copied has to answer, as long as `arboard` gives it.
const PATIENCE: Duration = Duration::from_secs(4);

pub enum Reader {
    Wayland {
        primary: bool,
    },
    /// X11, or Xwayland where the compositor lets no program without a window in, as on GNOME.
    X11,
}

impl Reader {
    pub fn open() -> Result<Self, Error> {
        if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|display| !display.is_empty()) {
            match is_primary_selection_supported() {
                Ok(primary) => return Ok(Self::Wayland { primary }),
                Err(PrimarySelectionCheckError::MissingProtocol) => {}
                // `arboard` may get in a moment later, and read there what was checked on X11.
                Err(err) => return Err(desktop(err)),
            }
        }
        Ok(Self::X11)
    }

    pub fn read(
        &self,
        clipboard: &mut arboard::Clipboard,
        read: Reading<'_>,
    ) -> Result<Held, Error> {
        match self {
            Self::Wayland { .. } => wayland::read(ClipboardType::Regular, read),
            Self::X11 => x11::read(clipboard, ClipboardType::Regular, read),
        }
    }

    /// Counts on a thread that waits for the desktop, which tells of each change.
    pub fn watch(&self) -> Result<Changes, Error> {
        let changes = Changes(Arc::default());
        let Changes(count) = &changes;
        let count = Arc::clone(count);
        let tell = move || {
            count.fetch_add(1, Ordering::Release);
        };
        let watch = match self {
            Self::Wayland { .. } => wayland::watch(tell)?,
            Self::X11 => x11::watch(tell)?,
        };
        thread::Builder::new()
            .name("clipboard".into())
            .spawn(watch)
            .map_err(desktop)?;
        Ok(changes)
    }
}

impl Clipboard {
    /// Returns whether this desktop has a primary selection.
    #[must_use]
    pub fn has_primary(&self) -> bool {
        match self.reader {
            Reader::Wayland { primary } => primary,
            Reader::X11 => true,
        }
    }

    /// Reads the primary selection with the same size limit and secret checks as the clipboard.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the selection or its marks cannot be read.
    pub fn read_primary(&mut self) -> Result<Held, Error> {
        let read = Reading::Held { secrets: false };
        match self.reader {
            Reader::Wayland { .. } => wayland::read(ClipboardType::Primary, read),
            Reader::X11 => x11::read(&mut self.writer, ClipboardType::Primary, read),
        }
    }

    /// Puts plain text on the primary selection.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when the desktop refuses the write.
    pub fn copy_primary(&mut self, text: &str) -> Result<(), Error> {
        self.writer
            .set()
            .clipboard(LinuxClipboardKind::Primary)
            .text(text)?;
        Ok(())
    }
}

/// How often the desktop told of a change.
#[derive(Debug, Clone)]
pub struct Changes(Arc<AtomicU64>);

impl Changes {
    pub fn count(&self) -> u64 {
        let Self(count) = self;
        count.load(Ordering::Acquire)
    }
}

/// What waits for changes until the connection to the desktop ends, as with the session.
type Watch = Box<dyn FnOnce() + Send>;

fn desktop(err: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::Desktop(Box::new(err))
}
