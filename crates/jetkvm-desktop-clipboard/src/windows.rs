//! Windows gives us exclusive access while we check the marks and read the clipboard.

use std::num::NonZeroU32;
use std::thread;
use std::time::Duration;

use clipboard_win::formats::CF_UNICODETEXT;
use clipboard_win::{
    Clipboard, ErrorCode, Unicode, count_formats, is_format_avail, raw, register_format, seq_num,
};

use crate::{Error, Held, classify};

/// How often to try again, 5 ms apart, while another program has the clipboard open.
const RETRIES: usize = 5;

pub struct Reader {
    /// Windows and `KeePass` each have a format whose presence alone marks a secret.
    marks: [u32; 2],
    /// Those of Windows that mark one unless their value is 1, which allows what they are about.
    permissions: [u32; 2],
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
        })
    }

    pub fn read(&self, _: &mut arboard::Clipboard, secrets: bool) -> Result<Held, Error> {
        let _open = open()?;
        let is_marked = self.is_marked();
        if is_marked && !secrets {
            return Ok(Held::Secret(None));
        }
        if count_formats() == Some(0) {
            return Ok(Held::Nothing);
        }
        let plain = is_format_avail(CF_UNICODETEXT)
            .then(|| clipboard_win::get::<String, _>(Unicode))
            .transpose()
            .map_err(desktop)?;
        Ok(classify(plain, is_marked))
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
