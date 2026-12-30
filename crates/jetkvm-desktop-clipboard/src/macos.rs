//! The pasteboard change count tells us if `arboard` read the copy we checked.

use objc2::rc::autoreleasepool;
use objc2_app_kit::NSPasteboard;
use objc2_foundation::NSString;

use crate::{CapturedPicture, Error, Held, Reading, classify, if_there, picture};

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
    pub fn read(
        &self,
        clipboard: &mut arboard::Clipboard,
        read: Reading<'_>,
    ) -> Result<Held, Error> {
        autoreleasepool(|_| held(clipboard, read))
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

fn held(clipboard: &mut arboard::Clipboard, read: Reading<'_>) -> Result<Held, Error> {
    let pasteboard = NSPasteboard::generalPasteboard();
    let before = pasteboard.changeCount();
    let types = pasteboard.types().ok_or(Error::Unmarked)?;
    if types.is_empty() {
        return Ok(Held::Nothing);
    }
    let has = |format: &str| types.containsObject(&NSString::from_str(format));
    let is_marked = MARKS.into_iter().any(has);
    if is_marked && !read.secrets() {
        return Ok(Held::Secret(None));
    }
    let plain = if_there(clipboard.get_text())?;
    let mut held = classify(plain, is_marked);
    if held == Held::Other
        && !has("public.file-url")
        && !has("NSFilenamesPboardType")
        && let Some(format) = ["public.png", "public.tiff"]
            .into_iter()
            .find(|&format| has(format))
    {
        held = read.picture(|| {
            let data = pasteboard
                .dataForType(&NSString::from_str(format))
                .ok_or(Error::Damaged)?;
            let is_png = format == "public.png";
            picture::check_size(data.len(), is_png)?;
            let bytes = data.to_vec();
            Ok(if is_png {
                CapturedPicture::png(bytes)
            } else {
                CapturedPicture::native(bytes, |bytes| {
                    let tiff = image::codecs::tiff::TiffDecoder::new(std::io::Cursor::new(bytes))?;
                    picture::encode(tiff)
                })
            })
        })?;
    }
    if pasteboard.changeCount() != before {
        return Err(Error::Changed);
    }
    Ok(held)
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
