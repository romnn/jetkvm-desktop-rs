//! The pasteboard change count tells us if `arboard` read the copy we checked.

use objc2::rc::autoreleasepool;
use objc2_app_kit::NSPasteboard;

use crate::{Error, Held, classify, if_there};

/// The common secret mark and the one from 1Password, listed at <https://nspasteboard.org>.
const MARKS: [&str; 2] = [
    "org.nspasteboard.ConcealedType",
    "com.agilebits.onepassword",
];

pub struct Reader;

impl Reader {
    #[expect(
        clippy::unnecessary_wraps,
        reason = "opening the clipboard fails on other systems"
    )]
    pub fn open() -> Result<Self, Error> {
        Ok(Self)
    }

    #[expect(
        clippy::unused_self,
        reason = "other systems have something to read with"
    )]
    pub fn read(&self, clipboard: &mut arboard::Clipboard, secrets: bool) -> Result<Held, Error> {
        autoreleasepool(|_| held(clipboard, secrets))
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

fn held(clipboard: &mut arboard::Clipboard, secrets: bool) -> Result<Held, Error> {
    let pasteboard = NSPasteboard::generalPasteboard();
    let before = pasteboard.changeCount();
    let types = pasteboard.types().ok_or(Error::Unmarked)?;
    if types.is_empty() {
        return Ok(Held::Nothing);
    }
    let is_marked = types
        .iter()
        .any(|listed| MARKS.contains(&listed.to_string().as_str()));
    if is_marked && !secrets {
        return Ok(Held::Secret(None));
    }
    let plain = if_there(clipboard.get_text())?;
    if pasteboard.changeCount() != before {
        return Err(Error::Changed);
    }
    Ok(classify(plain, is_marked))
}

/// The count of the pasteboard, which tells nobody of a change.
#[derive(Debug, Clone)]
pub struct Changes;

impl Changes {
    #[expect(clippy::unused_self, reason = "other systems count by themselves")]
    pub fn count(&self) -> u64 {
        let count = autoreleasepool(|_| NSPasteboard::generalPasteboard().changeCount());
        count.cast_unsigned() as u64
    }
}
