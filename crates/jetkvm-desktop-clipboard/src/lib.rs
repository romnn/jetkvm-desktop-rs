//! Both programs check the marks of a secret on the same copy they read.
//! Clipboard calls can wait for the owner, so they run away from the window and network threads.

mod picture;
mod whole;
pub use picture::{CapturedPicture, DecodedPicture};
use whole::Reading;
pub use whole::{Captured, CopiedText, Kind, LARGEST_COPY, Received};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

/// Keep one message worth of text so OS Services can cut a long reply at a character boundary.
const LARGEST_TEXT: usize = 64 << 10;

/// What a clipboard holds.
#[derive(PartialEq, Eq)]
pub enum Held {
    /// Nothing at all, as after the computer started.
    Nothing,
    /// Something without plain text or a shareable picture.
    Other,
    /// An unmarked picture, whose bytes are only read on request.
    Picture,
    /// Plain text without a secret mark.
    Text(String),
    /// The same for a text that has formatting too, which is only read on request.
    Formatted(String),
    /// A marked copy, with its text only if requested.
    Secret(Option<String>),
    /// The start of a longer text, for a truncated reply to a KVM.
    TooLarge(String),
}

/// Why the clipboard could not be used.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The desktop lets no program without a window at its clipboard, as GNOME does without Xwayland.
    #[error(
        "this desktop has no clipboard for a program without a window; GNOME needs Xwayland for it"
    )]
    Unavailable(#[source] arboard::Error),
    /// Reading or setting it failed.
    #[error("the clipboard failed")]
    Clipboard(#[from] arboard::Error),
    /// Another program copied something while this one read.
    #[error("another program changed the clipboard meanwhile")]
    Changed,
    /// The program that copied did not hand it over in time.
    #[error("the program that copied does not answer")]
    Silent,
    /// Nothing tells whether what it holds is a secret.
    #[error("nothing tells whether it holds a secret")]
    Unmarked,
    /// What it holds is not what it says.
    #[error("the content is damaged")]
    Damaged,
    /// A picture exceeds the byte or pixel limit.
    #[error("the picture is too large")]
    PictureTooLarge,
    /// The connection to the desktop failed.
    #[error("the connection to the desktop failed")]
    Desktop(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// The clipboard of this desktop.
pub struct Clipboard {
    reader: platform::Reader,
    writer: arboard::Clipboard,
}

impl Clipboard {
    /// Opens the clipboard.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] if the desktop denies access to programs without a window.
    /// Other failures to reach the clipboard return the underlying [`Error`].
    pub fn open() -> Result<Self, Error> {
        Ok(Self {
            writer: arboard::Clipboard::new().map_err(Error::Unavailable)?,
            reader: platform::Reader::open()?,
        })
    }

    /// Returns what the clipboard holds, of a secret only that there is one, unless `secrets` are wanted too.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when it cannot be read, or nothing tells whether it holds a secret.
    pub fn read(&mut self, secrets: bool) -> Result<Held, Error> {
        self.reader
            .read(&mut self.writer, Reading::Held { secrets })
    }

    /// Reads the unmarked copy of this `kind` at `expected`, using the change count from [`Self::watch`].
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the copy changed or the clipboard, its marks or the copy cannot be read.
    pub fn capture(
        &mut self,
        kind: Kind,
        changes: &Changes,
        expected: u64,
    ) -> Result<Option<Captured>, Error> {
        if changes.count() != expected {
            return Err(Error::Changed);
        }
        let (mut picture, mut html) = (None, None);
        let read = match kind {
            Kind::Picture => Reading::Picture(&mut picture),
            Kind::Text => Reading::Text(&mut html),
        };
        let held = self.reader.read(&mut self.writer, read);
        if changes.count() != expected {
            return Err(Error::Changed);
        }
        Ok(match (kind, held?) {
            (Kind::Picture, _) => picture.map(Captured::Picture),
            (Kind::Text, Held::Text(text) | Held::Formatted(text)) => {
                Some(Captured::Text(CopiedText { text, html }))
            }
            (Kind::Text, _) => None,
        })
    }

    /// Puts plain text on the clipboard.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when the desktop refuses the write.
    pub fn copy(&mut self, text: &str) -> Result<(), Error> {
        self.writer.set_text(text)?;
        Ok(())
    }

    /// Puts a copy that came over whole on the regular clipboard.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when the desktop refuses the write.
    pub fn copy_whole(&mut self, copy: Received) -> Result<(), Error> {
        match copy {
            Received::Picture(DecodedPicture(image)) => self.writer.set_image(image)?,
            Received::Text(CopiedText { text, html: None }) => self.writer.set_text(text)?,
            Received::Text(CopiedText {
                text,
                html: Some(html),
            }) => self.writer.set().html(html, Some(text))?,
        }
        Ok(())
    }

    /// Begins to count the changes of the clipboard.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when the desktop cannot be reached.
    pub fn watch(&self) -> Result<Changes, Error> {
        Ok(Changes(self.reader.watch()?))
    }
}

/// Counts how often anything was copied, this program's own copies included.
///
/// It never waits for another program, so any thread may ask.
#[derive(Debug, Clone)]
pub struct Changes(platform::Changes);

impl Changes {
    /// Returns a number that differs from the last one if something was copied since.
    #[must_use]
    pub fn count(&self) -> u64 {
        let Self(changes) = self;
        changes.count()
    }
}

fn classify(plain: Option<String>, marked: bool, most: usize) -> Held {
    let text = plain.filter(|text| !text.is_empty());
    if marked {
        return Held::Secret(text.filter(|text| text.len() <= most));
    }
    match text {
        Some(mut text) if text.len() > most => {
            text.truncate(text.floor_char_boundary(most));
            Held::TooLarge(text)
        }
        Some(text) => Held::Text(text),
        None => Held::Other,
    }
}

/// Returns `None` for what `arboard` finds in no form that it knows.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn if_there<T>(read: Result<T, arboard::Error>) -> Result<Option<T>, Error> {
    match read {
        Err(arboard::Error::ContentNotAvailable) => Ok(None),
        read => Ok(Some(read?)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    #[gtest]
    fn only_unmarked_text_can_be_shared_automatically() {
        let text = || Some("text".to_owned());
        expect_that!(
            classify(text(), false, LARGEST_TEXT) == Held::Text("text".into()),
            eq(true)
        );
        expect_that!(
            classify(text(), true, LARGEST_TEXT) == Held::Secret(text()),
            eq(true)
        );
        let long = || Some("a".repeat(LARGEST_TEXT + 1));
        expect_that!(
            classify(long(), true, LARGEST_TEXT) == Held::Secret(None),
            eq(true)
        );
        let long = Some("€".repeat(LARGEST_TEXT / 3 + 1));
        expect_that!(
            matches!(classify(long, false, LARGEST_TEXT), Held::TooLarge(part) if part.len() == LARGEST_TEXT - 1),
            eq(true)
        );
        for empty in [None, Some(String::new())] {
            expect_that!(
                classify(empty, false, LARGEST_TEXT) == Held::Other,
                eq(true)
            );
        }
    }
}
