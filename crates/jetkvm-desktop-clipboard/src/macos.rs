//! The pasteboard change count tells us if `arboard` read the copy we checked.

use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSBitmapImageRep, NSPasteboard};
use objc2_foundation::NSString;

use crate::{
    Error, Held, MAX_BYTES, Offered, Png, classify_secret, classify_text, if_there, picture,
    png_held,
};

/// The common secret mark and the one from 1Password, listed at <https://nspasteboard.org>.
const MARKS: [&str; 2] = [
    "org.nspasteboard.ConcealedType",
    "com.agilebits.onepassword",
];

const PLAIN: [&str; 2] = ["public.utf8-plain-text", "NSStringPboardType"];
const HTML: &str = "public.html";
const PNG: &str = "public.png";
const TIFF: &str = "public.tiff";
const FILES: [&str; 2] = ["public.file-url", "NSFilenamesPboardType"];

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
        reason = "other systems have something to inspect with"
    )]
    pub fn peek(&self) -> Result<Offered, Error> {
        autoreleasepool(|_| peek_pasteboard())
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

fn peek_pasteboard() -> Result<Offered, Error> {
    let pasteboard = NSPasteboard::generalPasteboard();
    let types = pasteboard.types().ok_or(Error::Unmarked)?;
    if types.is_empty() {
        return Ok(Offered::Nothing);
    }
    let listed: Vec<String> = types.iter().map(|listed| listed.to_string()).collect();
    Ok(classify_types(&listed))
}

fn classify_types(types: &[String]) -> Offered {
    if types.iter().any(|listed| MARKS.contains(&listed.as_str())) {
        return Offered::Secret;
    }
    if has_plain(types) {
        return Offered::Text {
            html: types.iter().any(|listed| listed == HTML),
        };
    }
    if !has_files(types) && types.iter().any(|listed| listed == PNG || listed == TIFF) {
        return Offered::Image;
    }
    Offered::Other
}

fn has_plain(types: &[String]) -> bool {
    types.iter().any(|listed| PLAIN.contains(&listed.as_str()))
}

fn has_files(types: &[String]) -> bool {
    types.iter().any(|listed| FILES.contains(&listed.as_str()))
}

fn held(clipboard: &mut arboard::Clipboard, secrets: bool) -> Result<Held, Error> {
    let pasteboard = NSPasteboard::generalPasteboard();
    let before = pasteboard.changeCount();
    let types = pasteboard.types().ok_or(Error::Unmarked)?;
    if types.is_empty() {
        return Ok(Held::Nothing);
    }
    let listed: Vec<String> = types.iter().map(|listed| listed.to_string()).collect();
    let is_marked = listed.iter().any(|listed| MARKS.contains(&listed.as_str()));
    if is_marked {
        if !secrets || !has_plain(&listed) {
            return Ok(Held::Secret(None));
        }
        let plain = if_there(clipboard.get_text());
        if pasteboard.changeCount() != before {
            return Err(Error::Changed);
        }
        return Ok(classify_secret(plain?));
    }
    if has_plain(&listed) {
        let plain = if_there(clipboard.get_text());
        if pasteboard.changeCount() != before {
            return Err(Error::Changed);
        }
        if let Some(plain) = plain?.filter(|text| !text.is_empty()) {
            if plain.len() > MAX_BYTES {
                return Ok(Held::TooLarge);
            }
            let html = if listed.iter().any(|listed| listed == HTML) && plain.len() < MAX_BYTES {
                let html = clipboard.get().html();
                if pasteboard.changeCount() != before {
                    return Err(Error::Changed);
                }
                html.ok()
            } else {
                None
            };
            return Ok(classify_text(plain, html));
        }
    }
    if !has_files(&listed) {
        if listed.iter().any(|listed| listed == PNG) {
            let data = pasteboard.dataForType(&NSString::from_str(PNG));
            if pasteboard.changeCount() != before {
                return Err(Error::Changed);
            }
            if let Some(data) = data {
                if data.len() > MAX_BYTES {
                    return Ok(Held::TooLarge);
                }
                return png_held(Png::from_bytes(data.to_vec()));
            }
        }
        if listed.iter().any(|listed| listed == TIFF)
            && let Some(held) = read_tiff(&pasteboard, clipboard, || {
                pasteboard.changeCount() == before
            })?
        {
            return Ok(held);
        }
    }
    Ok(Held::Other)
}

enum Tiff {
    Missing,
    TooLarge,
    Ready,
}

fn read_tiff(
    pasteboard: &NSPasteboard,
    clipboard: &mut arboard::Clipboard,
    unchanged: impl Fn() -> bool,
) -> Result<Option<Held>, Error> {
    // Release the TIFF bytes and bitmap rep before `arboard` decodes pixels.
    let tiff = autoreleasepool(|_| {
        let data = pasteboard.dataForType(&NSString::from_str(TIFF));
        if !unchanged() {
            return Err(Error::Changed);
        }
        let Some(data) = data else {
            return Ok(Tiff::Missing);
        };
        let rep = NSBitmapImageRep::imageRepWithData(&data).ok_or(Error::Damaged)?;
        let (width, height) = (rep.pixelsWide(), rep.pixelsHigh());
        if width <= 0 || height <= 0 {
            return Err(Error::Damaged);
        }
        let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) else {
            return Ok(Tiff::TooLarge);
        };
        match picture::check_dimensions(width, height) {
            Ok(()) => Ok(Tiff::Ready),
            Err(Error::TooLarge) => Ok(Tiff::TooLarge),
            Err(err) => Err(err),
        }
    })?;
    match tiff {
        Tiff::Missing => Ok(None),
        Tiff::TooLarge => Ok(Some(Held::TooLarge)),
        Tiff::Ready => {
            let image = if_there(clipboard.get_image());
            if !unchanged() {
                return Err(Error::Changed);
            }
            image?
                .map(|image| png_held(picture::encode_png(&image)))
                .transpose()
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    #[gtest]
    fn macos_type_classification_follows_priority_and_secret_rules() {
        let types = |list: &[&str]| list.iter().map(|&item| item.to_owned()).collect::<Vec<_>>();
        expect_that!(
            classify_types(&types(&[
                "public.utf8-plain-text",
                "public.html",
                "public.png",
                MARKS[0],
            ])),
            eq(Offered::Secret)
        );
        expect_that!(
            classify_types(&types(&["public.tiff", MARKS[1]])),
            eq(Offered::Secret)
        );
        expect_that!(
            classify_types(&types(&[
                "public.utf8-plain-text",
                "public.html",
                "public.tiff",
            ])),
            eq(Offered::Text { html: true })
        );
        expect_that!(classify_types(&types(&["public.png"])), eq(Offered::Image));
        expect_that!(
            classify_types(&types(&["public.file-url", "public.tiff"])),
            eq(Offered::Other)
        );
    }
}
