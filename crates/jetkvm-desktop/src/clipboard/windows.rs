use std::future::ready;
use std::num::NonZeroU32;

use clipboard_win::formats::CF_UNICODETEXT;
use clipboard_win::{Clipboard, Unicode, is_format_avail, raw, register_format};
use color_eyre::eyre::{self, OptionExt as _};
use tokio::task::block_in_place;

use super::Held;

/// How often to try again, 5 ms apart, while another program has the clipboard open.
const RETRIES: usize = 5;

/// The formats by which a password manager tells that a text is secret.
pub struct Reader {
    /// Those that say so by being there: the one of Windows, and the older one of `KeePass` and
    /// others, which asks the programs that watch the clipboard to look away.
    marks: [u32; 2],
    /// Those of Windows that say so unless their value is 1, which allows what they are about.
    permissions: [u32; 2],
}

impl Reader {
    pub fn open() -> eyre::Result<Self> {
        let format = |name| {
            let format = register_format(name).map(NonZeroU32::get);
            format.ok_or_eyre("no format for a mark")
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

    /// Reads the text, of which one that is marked is withheld unless `secrets` are wanted too.
    ///
    /// # Errors
    ///
    /// Fails when the clipboard cannot be read, or nothing tells whether what it holds is marked.
    pub fn read(&self, secrets: bool) -> impl Future<Output = eyre::Result<Held>> {
        ready(block_in_place(|| self.held(secrets)))
    }

    /// Looks for the marks and reads the text while no other program can copy anything, as this one
    /// has the clipboard open.
    fn held(&self, secrets: bool) -> eyre::Result<Held> {
        let _open = Clipboard::new_attempts(RETRIES)?;
        let is_marked = self.marked();
        if is_marked && !secrets {
            return Ok(Held::Withheld);
        }
        if !is_format_avail(CF_UNICODETEXT) {
            return Ok(Held::Text(String::new()));
        }
        let text = clipboard_win::get(Unicode)?;
        Ok(if is_marked {
            Held::Secret(text)
        } else {
            Held::Text(text)
        })
    }

    fn marked(&self) -> bool {
        let refuses = |permission| is_format_avail(permission) && !allows(permission);
        self.marks.into_iter().any(is_format_avail) || self.permissions.into_iter().any(refuses)
    }
}

/// Whether the value of `permission` is 1 for sure.
fn allows(permission: u32) -> bool {
    let mut value = [0; 4];
    matches!(raw::get(permission, &mut value), Ok(4)) && u32::from_ne_bytes(value) == 1
}
