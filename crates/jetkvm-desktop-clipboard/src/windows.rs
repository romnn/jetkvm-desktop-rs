//! Windows gives us exclusive access while we check the marks and read the clipboard.

use std::io::Cursor;
use std::num::{NonZeroU32, NonZeroUsize};
use std::thread;
use std::time::Duration;

use clipboard_win::formats::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT};
use clipboard_win::{
    Clipboard, ErrorCode, Unicode, count_formats, is_format_avail, raw, register_format, seq_num,
};
use image::codecs::bmp::BmpDecoder;

use crate::whole::LARGEST_WHOLE_TEXT;
use crate::{CapturedPicture, Error, Held, Reading, classify, picture};

/// How often to try again, 5 ms apart, while another program has the clipboard open.
const RETRIES: usize = 5;

pub struct Reader {
    /// Windows and `KeePass` each have a format whose presence alone marks a secret.
    marks: [u32; 2],
    /// Those of Windows that mark one unless their value is 1, which allows what they are about.
    permissions: [u32; 2],
    png: u32,
    html: u32,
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
            png: format("PNG")?,
            html: format("HTML Format")?,
        })
    }

    pub fn read(&self, _: &mut arboard::Clipboard, read: Reading<'_>) -> Result<Held, Error> {
        let open = open()?;
        let is_marked = self.is_marked();
        if is_marked && !read.secrets() {
            return Ok(Held::Secret(None));
        }
        if count_formats() == Some(0) {
            return Ok(Held::Nothing);
        }
        let plain = is_format_avail(CF_UNICODETEXT)
            .then(|| clipboard_win::get::<String, _>(Unicode))
            .transpose()
            .map_err(desktop)?;
        let held = match classify(plain, is_marked, read.longest_text()) {
            Held::Text(text) if is_format_avail(self.html) => {
                return Ok(read.formatted(text, || {
                    // The document around the copied part is longer.
                    let most = 2 * LARGEST_WHOLE_TEXT;
                    let size = raw::size(self.html).map_or(0, NonZeroUsize::get);
                    let mut bytes = vec![0; if size <= most { size } else { 0 }];
                    let read = raw::get(self.html, &mut bytes).map_err(desktop)?;
                    bytes.truncate(read);
                    drop(open);
                    html_fragment(&bytes).map(<[u8]>::to_vec)
                }));
            }
            held => held,
        };
        if held != Held::Other || is_format_avail(CF_HDROP) {
            return Ok(held);
        }
        let Some(format) = [self.png, CF_DIBV5, CF_DIB]
            .into_iter()
            .find(|&format| is_format_avail(format))
        else {
            return Ok(held);
        };
        read.picture(|| {
            let is_png = format == self.png;
            let size = raw::size(format).ok_or(Error::Damaged)?.get();
            picture::check_size(size, is_png)?;
            let mut bytes = vec![0; size];
            let read = raw::get(format, &mut bytes).map_err(desktop)?;
            drop(open);
            bytes.truncate(read);
            Ok(if is_png {
                CapturedPicture::png(bytes)
            } else {
                CapturedPicture::native(bytes, |bytes| picture::encode(dib_decoder(bytes)?))
            })
        })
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

/// Returns the part that was copied, as the document around it can have more than that.
fn html_fragment(bytes: &[u8]) -> Result<&[u8], Error> {
    let place = |name: &str| {
        // The header comes first, and has a line for each place.
        let mut lines = bytes.split(|&byte| matches!(byte, b'\r' | b'\n'));
        let value = lines.find_map(|line| line.strip_prefix(name.as_bytes()))?;
        std::str::from_utf8(value).ok()?.trim().parse().ok()
    };
    place("StartFragment:")
        .zip(place("EndFragment:"))
        .and_then(|(start, end)| bytes.get(start..end))
        .ok_or(Error::Damaged)
}

#[test]
fn only_the_copied_part_of_a_document_is_read() -> Result<(), Error> {
    let header = "Version:0.9\r\nStartFragment:0000000066\r\nEndFragment:0000000067\r\n";
    let document = format!("{header}<x>b</x>");
    assert_eq!(html_fragment(document.as_bytes())?, b"b");
    assert!(html_fragment(header.as_bytes()).is_err());
    assert!(html_fragment(b"no header").is_err());
    Ok(())
}

fn dib_decoder(mut bytes: Vec<u8>) -> Result<BmpDecoder<Cursor<Vec<u8>>>, Error> {
    let field = |at| {
        <[u8; 4]>::try_from(bytes.get(at..at + 4).ok_or(Error::Damaged)?)
            .map(u32::from_le_bytes)
            .map_err(|_| Error::Damaged)
    };
    let header_size = field(0)?;
    if matches!(header_size, 108 | 124) && field(16)? == 3 {
        // V4 and V5 store the bit masks inside the header, so give the decoder the pixel offset explicitly.
        let pixel_offset = field(32)?
            .checked_mul(4)
            .and_then(|palette| palette.checked_add(header_size + 14))
            .ok_or(Error::Damaged)?;
        let size = u32::try_from(bytes.len() + 14).map_err(|_| Error::PictureTooLarge)?;
        let mut header = Vec::from(*b"BM");
        header.extend(size.to_le_bytes());
        header.extend([0; 4]);
        header.extend(pixel_offset.to_le_bytes());
        drop(bytes.splice(..0, header));
        return Ok(BmpDecoder::new(Cursor::new(bytes))?);
    }
    Ok(BmpDecoder::new_without_file_header(Cursor::new(bytes))?)
}

#[test]
fn packed_dibv5_bitfields_start_after_the_palette() -> Result<(), Error> {
    let fields = [
        124_u32,
        3,
        1,
        (32 << 16) | 1,
        3,
        12,
        0,
        0,
        1,
        0,
        0x00ff_0000,
        0x0000_ff00,
        0xff,
        0xff00_0000,
    ];
    let mut dib: Vec<_> = fields.into_iter().flat_map(u32::to_le_bytes).collect();
    dib.resize(124, 0);
    dib.extend([0, 0, 0, 0]);
    dib.extend([0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255]);

    let image = image::DynamicImage::from_decoder(dib_decoder(dib)?)?.into_rgba8();
    assert_eq!(
        image.into_raw(),
        [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255]
    );
    Ok(())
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
