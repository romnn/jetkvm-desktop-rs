//! Windows gives us exclusive access while we check the marks and read the clipboard.

use std::num::NonZeroU32;
use std::thread;
use std::time::Duration;

use clipboard_win::formats::{CF_DIBV5, CF_HDROP, CF_UNICODETEXT};
use clipboard_win::{
    Clipboard, ErrorCode, Unicode, count_formats, is_format_avail, raw, register_format, seq_num,
};

use crate::{
    Error, Held, LARGEST_SECRET, MAX_BYTES, Offered, Png, classify_secret, classify_text, if_there,
    picture, png_held,
};

/// How often to try again, 5 ms apart, while another program has the clipboard open.
const RETRIES: usize = 5;

/// Room above [`MAX_BYTES`] for the `CF_HTML` header and wrapper around the fragment.
const HTML_HEADER_SLACK: usize = 64 << 10;

pub struct Reader {
    /// Windows and `KeePass` each have a format whose presence alone marks a secret.
    marks: [u32; 2],
    /// Those of Windows that mark one unless their value is 1, which allows what they are about.
    permissions: [u32; 2],
    /// Registered `HTML Format` identifier for `CF_HTML`.
    html: u32,
    /// Registered `PNG` format identifier.
    png: u32,
}

impl Reader {
    pub fn open() -> Result<Self, Error> {
        let format = |name| {
            let format = register_format(name).map(NonZeroU32::get);
            format.ok_or_else(|| desktop(ErrorCode::last_system()))
        };
        Ok(Self {
            marks: [
                format("ExcludeClipboardContentFromMonitorProcessing")?,
                format("Clipboard Viewer Ignore")?,
            ],
            permissions: [
                format("CanIncludeInClipboardHistory")?,
                format("CanUploadToCloudClipboard")?,
            ],
            html: format("HTML Format")?,
            png: format("PNG")?,
        })
    }

    pub fn peek(&self) -> Result<Offered, Error> {
        let _open = open()?;
        if self.is_marked() {
            return Ok(Offered::Secret);
        }
        if count_formats() == Some(0) {
            return Ok(Offered::Nothing);
        }
        if is_format_avail(CF_UNICODETEXT) {
            return Ok(Offered::Text {
                html: is_format_avail(self.html),
            });
        }
        if !is_format_avail(CF_HDROP) && (is_format_avail(self.png) || is_format_avail(CF_DIBV5)) {
            return Ok(Offered::Image);
        }
        Ok(Offered::Other)
    }

    pub fn read(&self, clipboard: &mut arboard::Clipboard, secrets: bool) -> Result<Held, Error> {
        let before = {
            let _open = open()?;
            let is_marked = self.is_marked();
            if is_marked && !secrets {
                return Ok(Held::Secret(None));
            }
            if count_formats() == Some(0) {
                return Ok(Held::Nothing);
            }
            if is_format_avail(CF_UNICODETEXT) {
                // UTF-16 takes at most two bytes per ASCII UTF-8 byte, plus heap alignment slack.
                let limit = if is_marked { LARGEST_SECRET } else { MAX_BYTES };
                let max_utf16 = limit.saturating_mul(2).saturating_add(64);
                if raw::size(CF_UNICODETEXT).is_some_and(|size| size.get() > max_utf16) {
                    return Ok(if is_marked {
                        Held::Secret(None)
                    } else {
                        Held::TooLarge
                    });
                }
                let plain = clipboard_win::get::<String, _>(Unicode).map_err(desktop)?;
                if is_marked {
                    return Ok(classify_secret(Some(plain)));
                }
                if !plain.is_empty() {
                    if plain.len() > MAX_BYTES {
                        return Ok(Held::TooLarge);
                    }
                    let html = self.read_html(MAX_BYTES - plain.len());
                    return Ok(classify_text(Some(plain), html).unwrap_or(Held::Other));
                }
            }
            if is_marked {
                return Ok(Held::Secret(None));
            }
            if is_format_avail(CF_HDROP) {
                return Ok(Held::Other);
            }
            if is_format_avail(self.png) {
                if raw::size(self.png).is_some_and(|size| size.get() > MAX_BYTES) {
                    return Ok(Held::TooLarge);
                }
                let mut bytes = Vec::new();
                raw::get_vec(self.png, &mut bytes).map_err(desktop)?;
                return png_held(Png::from_bytes(bytes));
            }
            if !is_format_avail(CF_DIBV5) {
                return Ok(Held::Other);
            }
            let mut header = [0u8; 16];
            let read = raw::get(CF_DIBV5, &mut header).map_err(desktop)?;
            match picture::check_dib_header(header.get(..read).unwrap_or(&[])) {
                Ok(()) => seq_num().ok_or(Error::Changed)?,
                Err(Error::TooLarge) => return Ok(Held::TooLarge),
                Err(err) => return Err(err),
            }
        };
        let image = if_there(clipboard.get_image());
        if seq_num() != Some(before) {
            return Err(Error::Changed);
        }
        let Some(image) = image? else {
            return Ok(Held::Other);
        };
        png_held(picture::encode_png(&image))
    }

    fn read_html(&self, remaining: usize) -> Option<String> {
        if remaining == 0 || !is_format_avail(self.html) {
            return None;
        }
        let max_raw = remaining.saturating_add(HTML_HEADER_SLACK);
        if raw::size(self.html).is_some_and(|size| size.get() > max_raw) {
            return None;
        }
        let mut bytes = Vec::new();
        raw::get_html(self.html, &mut bytes).ok()?;
        let html = String::from_utf8(bytes).ok()?;
        (!html.is_empty() && html.len() <= remaining).then_some(html)
    }

    fn is_marked(&self) -> bool {
        let refuses = |permission| is_format_avail(permission) && !allows(permission);
        self.marks.into_iter().any(is_format_avail) || self.permissions.into_iter().any(refuses)
    }

    #[expect(
        clippy::unused_self,
        clippy::unnecessary_wraps,
        reason = "watching takes a connection on other systems"
    )]
    pub fn watch(&self) -> Result<Changes, Error> {
        Ok(Changes)
    }
}

/// Whether the value of `permission` is 1 for sure.
fn allows(permission: u32) -> bool {
    let mut value = [0; 4];
    matches!(raw::get(permission, &mut value), Ok(4)) && u32::from_ne_bytes(value) == 1
}

/// Opens the clipboard, which another program can have open for a moment.
fn open() -> Result<Clipboard, Error> {
    for _ in 0..RETRIES {
        if let Ok(open) = Clipboard::new() {
            return Ok(open);
        }
        thread::sleep(Duration::from_millis(5));
    }
    Clipboard::new().map_err(desktop)
}

fn desktop(err: ErrorCode) -> Error {
    Error::Desktop(err.to_string().into())
}

/// The number that Windows gives each change.
#[derive(Debug, Clone)]
pub struct Changes;

impl Changes {
    #[expect(clippy::unused_self, reason = "other systems count by themselves")]
    pub fn count(&self) -> u64 {
        seq_num().map_or(0, |number| number.get().into())
    }
}
