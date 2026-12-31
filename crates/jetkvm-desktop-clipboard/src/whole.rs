//! Pictures, and texts that are long or have formatting, cross the connection whole and in a channel of
//! their own. Which kind a copy is shows without reading it.

use crate::{CapturedPicture, DecodedPicture, Error, Held, LARGEST_TEXT};

/// The most bytes that cross the connection for one copy.
///
/// X11 takes a copied picture in one request of just under 16 MiB, and encoding it again there can make it larger.
pub const LARGEST_COPY: usize = 12 << 20;

/// The longest text that goes over whole, and the longest formatting beside it, in bytes.
pub(crate) const LARGEST_WHOLE_TEXT: usize = 4 << 20;

/// What a copy is that crosses the connection whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A picture, as a PNG.
    Picture,
    /// A text with its formatting.
    Text,
}

/// A copied text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopiedText {
    /// The plain text.
    pub text: String,
    /// The same with its formatting, as HTML.
    pub html: Option<String>,
}

impl CopiedText {
    /// Returns the length of the plain text as a little-endian `u32`, the plain text and the HTML.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        let Self { text, html } = self;
        let length = u32::try_from(text.len()).unwrap_or(u32::MAX);
        let mut bytes = Vec::from(length.to_le_bytes());
        bytes.extend(text.into_bytes());
        bytes.extend(html.unwrap_or_default().into_bytes());
        bytes
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        let (length, texts) = bytes.split_first_chunk().ok_or(Error::Damaged)?;
        let length = usize::try_from(u32::from_le_bytes(*length)).map_err(|_| Error::Damaged)?;
        let (text, html) = texts.split_at_checked(length).ok_or(Error::Damaged)?;
        if text.is_empty() || text.len().max(html.len()) > LARGEST_WHOLE_TEXT {
            return Err(Error::Damaged);
        }
        let read = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).map_err(|_| Error::Damaged);
        Ok(Self {
            text: read(text)?,
            html: Some(read(html)?).filter(|html| !html.is_empty()),
        })
    }
}

/// A copy as it was on the clipboard at one change count.
pub enum Captured {
    /// A picture.
    Picture(CapturedPicture),
    /// A text.
    Text(CopiedText),
}

impl Captured {
    /// Returns the copy as it crosses the connection, without holding the clipboard.
    ///
    /// # Errors
    ///
    /// Returns an error if a picture is damaged or exceeds the byte or pixel limit.
    pub fn into_bytes(self) -> Result<Vec<u8>, Error> {
        match self {
            Self::Picture(picture) => picture.into_png(),
            Self::Text(text) => Ok(text.into_bytes()),
        }
    }
}

/// A copy that crossed the connection, checked before it can replace the clipboard.
pub enum Received {
    /// A picture.
    Picture(DecodedPicture),
    /// A text.
    Text(CopiedText),
}

impl Received {
    /// Checks a copy of this `kind`.
    ///
    /// # Errors
    ///
    /// Returns an error if it is damaged or exceeds a limit.
    pub fn from_bytes(kind: Kind, bytes: &[u8]) -> Result<Self, Error> {
        Ok(match kind {
            Kind::Picture => Self::Picture(DecodedPicture::from_png(bytes)?),
            Kind::Text => Self::Text(CopiedText::from_bytes(bytes)?),
        })
    }
}

/// What to read, and where what is only read on request goes.
pub(crate) enum Reading<'a> {
    Held {
        secrets: bool,
    },
    Picture(&'a mut Option<CapturedPicture>),
    /// The formatting of a text, which some programs take long to make.
    Text(&'a mut Option<String>),
}

impl Reading<'_> {
    pub fn secrets(&self) -> bool {
        matches!(self, Self::Held { secrets: true })
    }

    /// The longest plain text to read.
    pub fn longest_text(&self) -> usize {
        match self {
            Self::Text(_) => LARGEST_WHOLE_TEXT,
            Self::Held { .. } | Self::Picture(_) => LARGEST_TEXT,
        }
    }

    /// Returns `text` as one that has formatting, and reads that if it is wanted.
    ///
    /// The text is still worth having where the formatting is damaged or too long.
    pub fn formatted(self, text: String, html: impl FnOnce() -> Result<Vec<u8>, Error>) -> Held {
        if let Self::Text(formatting) = self {
            *formatting = html()
                .ok()
                .filter(|html| (1..=LARGEST_WHOLE_TEXT).contains(&html.len()))
                .and_then(|html| String::from_utf8(html).ok());
        }
        Held::Formatted(text)
    }

    pub fn picture(
        self,
        read: impl FnOnce() -> Result<CapturedPicture, Error>,
    ) -> Result<Held, Error> {
        if let Self::Picture(picture) = self {
            *picture = Some(read()?);
        }
        Ok(Held::Picture)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    #[gtest]
    fn a_text_arrives_as_it_left() -> googletest::Result<()> {
        for html in [None, Some("<b>fünf</b>".to_owned())] {
            let copy = CopiedText {
                text: "fünf\r\n".into(),
                html,
            };
            let bytes = copy.clone().into_bytes();
            expect_that!(CopiedText::from_bytes(&bytes)?, eq(&copy));
        }
        Ok(())
    }

    #[gtest]
    fn a_damaged_or_too_long_text_is_refused() {
        let long = "a".repeat(LARGEST_WHOLE_TEXT + 1);
        let too_long = |text: &str, html: &str| {
            let html = Some(html.into());
            let text = text.into();
            CopiedText { text, html }.into_bytes()
        };
        for bytes in [
            vec![],
            vec![1, 0, 0],
            vec![9, 0, 0, 0, b'a'],
            vec![0, 0, 0, 0, b'a'],
            vec![1, 0, 0, 0, 0xff],
            too_long(&long, ""),
            too_long("a", &long),
        ] {
            expect_that!(CopiedText::from_bytes(&bytes).is_err(), eq(true));
        }
    }
}
