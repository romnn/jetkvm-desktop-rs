use std::future::ready;

use color_eyre::eyre::{self, OptionExt as _};
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSPasteboard;
use tokio::task::block_in_place;

use super::Held;

/// The types that password managers offer beside a secret text, as <https://nspasteboard.org> lists
/// them: the common one, and that of 1Password.
const MARKS: [&str; 2] = [
    "org.nspasteboard.ConcealedType",
    "com.agilebits.onepassword",
];

pub struct Reader(arboard::Clipboard);

impl Reader {
    pub fn open() -> eyre::Result<Self> {
        Ok(Self(arboard::Clipboard::new()?))
    }

    /// Reads the text, which is withheld if it is marked, unless `passwords` are wanted too.
    ///
    /// # Errors
    ///
    /// Fails when the clipboard cannot be read, or nothing tells whether what it holds is marked.
    pub fn read(&mut self, passwords: bool) -> impl Future<Output = eyre::Result<Held>> {
        ready(block_in_place(|| autoreleasepool(|_| self.held(passwords))))
    }

    /// Looks for the marks, and reads the text if there is none and nothing else was copied
    /// meanwhile.
    fn held(&mut self, passwords: bool) -> eyre::Result<Held> {
        let pasteboard = NSPasteboard::generalPasteboard();
        let copied = pasteboard.changeCount();
        if !passwords {
            let types = pasteboard
                .types()
                .ok_or_eyre("it does not list its types")?;
            if types
                .iter()
                .any(|listed| MARKS.contains(&listed.to_string().as_str()))
            {
                return Ok(Held::Withheld);
            }
        }
        let text = match self.0.get_text() {
            Err(arboard::Error::ContentNotAvailable) => String::new(),
            text => text?,
        };
        eyre::ensure!(
            passwords || pasteboard.changeCount() == copied,
            "another program copied something meanwhile"
        );
        Ok(Held::Text(text))
    }
}
