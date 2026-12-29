//! Both programs check the marks of a secret on the same copy they read.
//! Clipboard calls can wait for the owner, so they run away from the window and network threads.

mod picture;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "linux")]
pub use linux::window;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

pub use picture::Png;

/// Maximum wire bytes for one clipboard copy (plain text plus optional HTML, or a PNG picture).
pub const MAX_BYTES: usize = 16 << 20;

/// Maximum pixel count for one picture (64 MiB of RGBA, enough for 5K or two 4K screens).
pub const MAX_PIXELS: u64 = 16 << 20;

/// A secret copy is only ever handed out as short plain text, never over a bulk channel.
const LARGEST_SECRET: usize = 64 << 10;

/// Room above [`MAX_BYTES`] for the Windows `CF_HTML` header and wrapper around the fragment.
#[cfg(any(windows, test))]
const HTML_HEADER_SLACK: usize = 64 << 10;

/// What the clipboard offers, seen from its formats without reading any data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offered {
    /// Nothing at all, as after the computer started.
    Nothing,
    /// A copy carrying a secret mark.
    Secret,
    /// Plain text, optionally accompanied by an HTML representation.
    Text {
        /// Whether the owner also offers `text/html`.
        html: bool,
    },
    /// A picture without plain text or a file list.
    Image,
    /// Something without shareable text or a picture, such as files.
    Other,
}

/// Shareable clipboard content without a secret mark.
#[derive(Clone, PartialEq, Eq)]
pub enum Content {
    /// Plain text, optionally accompanied by UTF-8 HTML.
    Text {
        /// Plain text representation, always non-empty on reads.
        plain: String,
        /// Optional UTF-8 HTML representation.
        html: Option<String>,
    },
    /// A PNG picture within [`MAX_BYTES`] and [`MAX_PIXELS`].
    Image(Png),
}

impl Content {
    /// Builds plain text without HTML.
    #[must_use]
    pub fn plain(plain: impl Into<String>) -> Self {
        Self::Text {
            plain: plain.into(),
            html: None,
        }
    }

    /// Returns the encoded byte length of this content.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        match self {
            Self::Text { plain, html } => plain.len() + html.as_ref().map_or(0, String::len),
            Self::Image(png) => png.as_bytes().len(),
        }
    }
}

/// What a clipboard holds.
#[derive(Clone, PartialEq, Eq)]
pub enum Held {
    /// Nothing at all, as after the computer started.
    Nothing,
    /// Something without shareable text or a picture, such as files.
    Other,
    /// Unmarked text or picture within [`MAX_BYTES`] and [`MAX_PIXELS`].
    Content(Content),
    /// A marked copy, with its short plain text only if requested.
    Secret(Option<String>),
    /// A copy that exceeds [`MAX_BYTES`] or [`MAX_PIXELS`].
    TooLarge,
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
    /// The content exceeds [`MAX_BYTES`] or [`MAX_PIXELS`].
    #[error("the content is too large")]
    TooLarge,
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

    /// Inspects what the clipboard offers from its formats alone, without reading any content.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when the formats or secret marks cannot be inspected.
    pub fn peek(&mut self) -> Result<Offered, Error> {
        self.reader.peek()
    }

    /// Returns what the clipboard holds, of a secret only that there is one, unless `secrets` are wanted too.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when it cannot be read, or nothing tells whether it holds a secret.
    pub fn read(&mut self, secrets: bool) -> Result<Held, Error> {
        self.reader.read(&mut self.writer, secrets)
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

    /// Puts plain text, formatted text, or a PNG picture on the clipboard.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooLarge`] if `content` exceeds [`MAX_BYTES`] or [`MAX_PIXELS`],
    /// [`Error::Damaged`] if a PNG cannot be decoded, or [`Error::Clipboard`] if the desktop
    /// refuses the write.
    pub fn copy_content(&mut self, content: &Content) -> Result<(), Error> {
        check_content_size(content)?;
        match content {
            Content::Text {
                plain,
                html: Some(html),
            } if !html.is_empty() => {
                self.writer.set_html(html, Some(plain))?;
            }
            Content::Text { plain, .. } => {
                self.writer.set_text(plain)?;
            }
            Content::Image(png) => {
                let image = picture::decode_png(png)?;
                self.writer.set_image(image)?;
            }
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

/// A clipboard version pins a read or write to the offer it started with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Version {
    /// A known copy counts even if its text is the same as before.
    pub copies: u64,
    /// Wayland can replace the offer on focus without telling us whether anyone copied.
    offers: u64,
}

impl From<u64> for Version {
    fn from(copies: u64) -> Self {
        Self { copies, offers: 0 }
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

fn check_content_size(content: &Content) -> Result<(), Error> {
    if content.byte_len() > MAX_BYTES {
        return Err(Error::TooLarge);
    }
    Ok(())
}

/// Classifies a copy carrying a secret mark, keeping only short plain text when requested.
fn classify_secret(plain: Option<String>) -> Held {
    Held::Secret(plain.filter(|text| !text.is_empty() && text.len() <= LARGEST_SECRET))
}

/// Classifies unmarked text, dropping empty or oversized HTML while keeping plain text.
fn classify_text(plain: String, html: Option<String>) -> Held {
    if plain.is_empty() {
        return Held::Other;
    }
    if plain.len() > MAX_BYTES {
        return Held::TooLarge;
    }
    let html = html.filter(|html| !html.is_empty() && plain.len() + html.len() <= MAX_BYTES);
    Held::Content(Content::Text { plain, html })
}

/// Turns a PNG validation or encoding result into a [`Held`] outcome.
fn png_held(png: Result<Png, Error>) -> Result<Held, Error> {
    match png {
        Ok(png) => Ok(Held::Content(Content::Image(png))),
        Err(Error::TooLarge) => Ok(Held::TooLarge),
        Err(err) => Err(err),
    }
}

/// Decodes `text/html` bytes from UTF-8 (with optional BOM) or UTF-16LE/BE with BOM.
#[cfg(any(target_os = "linux", test))]
fn decode_html(bytes: &[u8]) -> Option<String> {
    let mut decoded = if let Some(rest) = bytes.strip_prefix(&[0xff, 0xfe]) {
        decode_utf16(rest, u16::from_le_bytes)?
    } else if let Some(rest) = bytes.strip_prefix(&[0xfe, 0xff]) {
        decode_utf16(rest, u16::from_be_bytes)?
    } else {
        let rest = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
        std::str::from_utf8(rest).ok()?.to_owned()
    };
    decoded.truncate(decoded.trim_end_matches('\0').len());
    (!decoded.is_empty()).then_some(decoded)
}

#[cfg(any(target_os = "linux", test))]
fn decode_utf16(bytes: &[u8], from_bytes: fn([u8; 2]) -> u16) -> Option<String> {
    let (chunks, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    char::decode_utf16(chunks.iter().copied().map(from_bytes))
        .collect::<Result<String, _>>()
        .ok()
}

/// Extracts the UTF-8 HTML fragment from a Windows `CF_HTML` clipboard payload.
#[cfg(any(windows, test))]
fn parse_cf_html(bytes: &[u8]) -> Option<&str> {
    let mut start_fragment = None;
    let mut end_fragment = None;
    let mut offset = 0;

    while offset < bytes.len() && offset < HTML_HEADER_SLACK {
        if start_fragment.is_some_and(|start| offset >= start) {
            break;
        }
        let rest = bytes.get(offset..)?;
        let line_len = rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
        let line = rest.get(..line_len)?;
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let Some(colon) = line.iter().position(|&b| b == b':') else {
            break;
        };
        let key = line.get(..colon)?;
        if key.is_empty()
            || !key
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
        {
            break;
        }
        let value = line.get(colon + 1..)?;
        if key.eq_ignore_ascii_case(b"StartFragment") {
            start_fragment = parse_cf_html_offset(value);
        } else if key.eq_ignore_ascii_case(b"EndFragment") {
            end_fragment = parse_cf_html_offset(value);
        }
        offset += line_len + usize::from(line_len < rest.len());
    }

    let start = start_fragment?;
    let end = end_fragment?;
    if start < offset || start >= end {
        return None;
    }
    let fragment = bytes.get(start..end)?;
    let html = std::str::from_utf8(fragment).ok()?.trim_end_matches('\0');
    (!html.is_empty()).then_some(html)
}

#[cfg(any(windows, test))]
fn parse_cf_html_offset(value: &[u8]) -> Option<usize> {
    let text = std::str::from_utf8(value).ok()?.trim();
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Returns `None` for what `arboard` finds in no form that it knows.
#[cfg(any(target_os = "macos", windows))]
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
    fn text_and_secret_classification_enforces_limits() {
        // Unmarked plain text and longer text up to MAX_BYTES
        let plain = || "text".to_owned();
        expect_that!(
            classify_text(plain(), None) == Held::Content(Content::plain("text")),
            eq(true)
        );
        let long = "a".repeat(LARGEST_SECRET + 1024);
        expect_that!(
            classify_text(long.clone(), None) == Held::Content(Content::plain(long)),
            eq(true)
        );

        // Formatted text carries both plain and HTML; oversized HTML drops HTML and keeps plain
        expect_that!(
            classify_text(plain(), Some("<b>text</b>".into()))
                == Held::Content(Content::Text {
                    plain: "text".into(),
                    html: Some("<b>text</b>".into()),
                }),
            eq(true)
        );
        let huge_html = "b".repeat(MAX_BYTES);
        expect_that!(
            classify_text(plain(), Some(huge_html))
                == Held::Content(Content::Text {
                    plain: "text".into(),
                    html: None,
                }),
            eq(true)
        );
        expect_that!(
            classify_text(plain(), Some(String::new()))
                == Held::Content(Content::Text {
                    plain: "text".into(),
                    html: None,
                }),
            eq(true)
        );

        // Plain text above MAX_BYTES is too large; empty plain falls through
        expect_that!(
            classify_text("a".repeat(MAX_BYTES + 1), None) == Held::TooLarge,
            eq(true)
        );
        expect_that!(
            classify_text(String::new(), Some("<b>x</b>".into())) == Held::Other,
            eq(true)
        );

        // Marked copies stay secrets and cap revealed plain text at 64 KiB
        expect_that!(
            classify_secret(Some(plain())) == Held::Secret(Some(plain())),
            eq(true)
        );
        expect_that!(
            classify_secret(Some(String::new())) == Held::Secret(None),
            eq(true)
        );
        expect_that!(
            classify_secret(Some("a".repeat(LARGEST_SECRET + 1))) == Held::Secret(None),
            eq(true)
        );
    }

    #[gtest]
    fn html_decoding_supports_utf8_and_utf16_boms() {
        expect_that!(decode_html(b"<b>hi</b>"), some(eq("<b>hi</b>")));
        expect_that!(
            decode_html(b"\xef\xbb\xbf<p>ok</p>\0"),
            some(eq("<p>ok</p>"))
        );

        let mut le = vec![0xff, 0xfe];
        for unit in "<b>é</b>\0".encode_utf16() {
            le.extend_from_slice(&unit.to_le_bytes());
        }
        expect_that!(decode_html(&le), some(eq("<b>é</b>")));

        let mut be = vec![0xfe, 0xff];
        for unit in "<i>ok</i>".encode_utf16() {
            be.extend_from_slice(&unit.to_be_bytes());
        }
        expect_that!(decode_html(&be), some(eq("<i>ok</i>")));

        // Malformed UTF-8, odd-length UTF-16, or empty input are rejected
        expect_that!(decode_html(&[0xff]), none());
        expect_that!(decode_html(&[0xff, 0xfe, b'a']), none());
        expect_that!(decode_html(b""), none());
        expect_that!(decode_html(b"\0"), none());
    }

    /// Windows `CF_HTML` extracts only the fragment slice and rejects malformed offsets.
    #[gtest]
    fn cf_html_extracts_fragment_without_reading_slack_or_leaking_headers() {
        let build = |source_url: &str, prefix: &str, fragment: &str, suffix: &str| {
            let dummy = format!(
                "Version:0.9\r\n\
                 StartHTML:{:010}\r\n\
                 EndHTML:{:010}\r\n\
                 StartFragment:{:010}\r\n\
                 EndFragment:{:010}\r\n\
                 {source_url}",
                0, 0, 0, 0
            );
            let start_html = dummy.len();
            let start_fragment = start_html + prefix.len();
            let end_fragment = start_fragment + fragment.len();
            let end_html = end_fragment + suffix.len();
            format!(
                "Version:0.9\r\n\
                 StartHTML:{start_html:010}\r\n\
                 EndHTML:{end_html:010}\r\n\
                 StartFragment:{start_fragment:010}\r\n\
                 EndFragment:{end_fragment:010}\r\n\
                 {source_url}{prefix}{fragment}{suffix}"
            )
            .into_bytes()
        };

        // Standard CF_HTML with SourceURL and uninitialized non-UTF-8 slack past EndHTML
        let mut standard = build(
            "SourceURL:https://example.invalid/private\r\n",
            "<html><body><!--StartFragment-->",
            "<b>hello</b>",
            "<!--EndFragment--></body></html>",
        );
        standard.extend_from_slice(&[0x00, 0xff, 0xfe, 0x80]);
        expect_that!(parse_cf_html(&standard), some(eq("<b>hello</b>")));

        // Whitespace after ':' and a fragment starting immediately after the header with ':'
        let fragment = b"Note: ok!";
        let start = "Version:0.9\r\nStartFragment: 0000000000\r\nEndFragment: 0000000000\r\n".len();
        let mut immediate = format!(
            "Version:0.9\r\nStartFragment: {start:010}\r\nEndFragment: {:010}\r\n",
            start + fragment.len()
        )
        .into_bytes();
        immediate.extend_from_slice(fragment);
        expect_that!(parse_cf_html(&immediate), some(eq("Note: ok!")));

        // EndFragment past the buffer is rejected safely
        let past_end =
            b"Version:0.9\r\nStartFragment:0000000065\r\nEndFragment:0000099999\r\n<b>x</b>";
        expect_that!(parse_cf_html(past_end), none());

        // Zero or header-overlapping StartFragment never leaks headers or SourceURL
        let zero_start = b"Version:0.9\r\nEndFragment:0000000090\r\nStartFragment:0000000000\r\nSourceURL:https://secret.invalid\r\n<b>x</b>";
        expect_that!(parse_cf_html(zero_start), none());
        let in_header = b"Version:0.9\r\nStartFragment:0000000013\r\nEndFragment:0000000090\r\nSourceURL:https://secret.invalid\r\n<b>x</b>";
        expect_that!(parse_cf_html(in_header), none());

        // Missing offsets, inverted bounds, invalid UTF-8 in fragment, or NUL-only fragment
        expect_that!(parse_cf_html(b"Version:0.9\r\n<b>x</b>"), none());
        let inverted =
            b"Version:0.9\r\nStartFragment:0000000070\r\nEndFragment:0000000065\r\n<b>hello</b>";
        expect_that!(parse_cf_html(inverted), none());
        let bad_utf8 =
            b"Version:0.9\r\nStartFragment:0000000063\r\nEndFragment:0000000065\r\n\xff\xfe";
        expect_that!(parse_cf_html(bad_utf8), none());
        let nul_only = b"Version:0.9\r\nStartFragment:0000000063\r\nEndFragment:0000000065\r\n\0\0";
        expect_that!(parse_cf_html(nul_only), none());
    }
}
