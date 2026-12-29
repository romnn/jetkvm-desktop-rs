//! Bounded PNG validation, encoding and decoding, and bitmap header checks.
//!
//! Every entry point checks dimensions against [`MAX_PIXELS`] before allocating pixel memory.

use std::io::Cursor;
#[cfg(any(windows, target_os = "macos", test))]
use std::io::{self, Write};

use crate::{Error, MAX_BYTES, MAX_PIXELS};

/// Upper bound on RGBA bytes for a picture within [`MAX_PIXELS`].
const MAX_RGBA_BYTES: usize = 64 << 20;

const _: () = assert!(
    MAX_PIXELS * 4 == MAX_RGBA_BYTES as u64,
    "MAX_RGBA_BYTES must equal 4 bytes per pixel of MAX_PIXELS"
);

/// Minimum size of a Windows `BITMAPINFOHEADER` (`CF_DIB` / `CF_DIBV5`).
#[cfg(any(windows, test))]
const MIN_DIB_HEADER: u32 = 40;

/// A PNG picture whose byte size and header dimensions fit within [`MAX_BYTES`] and [`MAX_PIXELS`].
#[derive(Clone, PartialEq, Eq)]
pub struct Png {
    bytes: Vec<u8>,
    width: u32,
    height: u32,
}

impl Png {
    /// Checks `bytes` as a PNG header within [`MAX_BYTES`] and [`MAX_PIXELS`] without decoding pixels.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooLarge`] if `bytes` exceed [`MAX_BYTES`] or the header claims more than
    /// [`MAX_PIXELS`] pixels, and [`Error::Damaged`] if the PNG header is invalid or zero-sized.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, Error> {
        if bytes.len() > MAX_BYTES {
            return Err(Error::TooLarge);
        }
        let mut decoder = png::Decoder::new(Cursor::new(&bytes));
        let info = decoder.read_header_info().map_err(|_| Error::Damaged)?;
        let (width, height) = (info.width, info.height);
        check_dimensions(width, height)?;
        Ok(Self {
            bytes,
            width,
            height,
        })
    }

    /// Returns the encoded PNG bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Consumes the picture and returns its encoded PNG bytes.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// Returns the picture's width in pixels.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Returns the picture's height in pixels.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }
}

/// Refuses zero dimensions as damaged and pixel counts above [`MAX_PIXELS`] as too large.
pub(crate) fn check_dimensions(width: u32, height: u32) -> Result<(), Error> {
    if width == 0 || height == 0 {
        return Err(Error::Damaged);
    }
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(Error::TooLarge);
    }
    Ok(())
}

/// Decodes `png` into 8-bit RGBA pixels for `arboard`, checking limits before allocating pixels.
pub(crate) fn decode_png(png: &Png) -> Result<arboard::ImageData<'static>, Error> {
    let mut decoder = png::Decoder::new_with_limits(
        Cursor::new(&png.bytes),
        png::Limits {
            bytes: MAX_RGBA_BYTES,
        },
    );
    decoder.set_ignore_text_chunk(true);
    decoder.set_transformations(
        png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info().map_err(|err| decode_error(&err))?;
    let buffer_size = reader
        .output_buffer_size()
        .filter(|&size| size <= MAX_RGBA_BYTES)
        .ok_or(Error::TooLarge)?;
    let mut raw = vec![0; buffer_size];
    let frame = reader
        .next_frame(&mut raw)
        .map_err(|err| decode_error(&err))?;
    if frame.width != png.width
        || frame.height != png.height
        || frame.bit_depth != png::BitDepth::Eight
    {
        return Err(Error::Damaged);
    }
    let used = frame.buffer_size();
    raw.truncate(used);
    let bytes = match frame.color_type {
        png::ColorType::Rgba => raw,
        png::ColorType::GrayscaleAlpha => {
            let (pairs, remainder) = raw.as_chunks::<2>();
            if !remainder.is_empty() {
                return Err(Error::Damaged);
            }
            let mut rgba = Vec::with_capacity(used.saturating_mul(2));
            for &[gray, alpha] in pairs {
                rgba.extend_from_slice(&[gray, gray, gray, alpha]);
            }
            rgba
        }
        _ => return Err(Error::Damaged),
    };
    let expected = usize::try_from(u64::from(png.width) * u64::from(png.height) * 4)
        .map_err(|_| Error::TooLarge)?;
    if bytes.len() != expected {
        return Err(Error::Damaged);
    }
    let width = usize::try_from(png.width).map_err(|_| Error::TooLarge)?;
    let height = usize::try_from(png.height).map_err(|_| Error::TooLarge)?;
    Ok(arboard::ImageData {
        width,
        height,
        bytes: bytes.into(),
    })
}

/// Encodes 8-bit RGBA pixels from `arboard` into a bounded [`Png`].
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn encode_png(image: &arboard::ImageData<'_>) -> Result<Png, Error> {
    encode_png_within(image, MAX_BYTES)
}

#[cfg(any(windows, target_os = "macos", test))]
fn encode_png_within(image: &arboard::ImageData<'_>, limit: usize) -> Result<Png, Error> {
    let width = u32::try_from(image.width).map_err(|_| Error::TooLarge)?;
    let height = u32::try_from(image.height).map_err(|_| Error::TooLarge)?;
    check_dimensions(width, height)?;
    let expected =
        usize::try_from(u64::from(width) * u64::from(height) * 4).map_err(|_| Error::TooLarge)?;
    if image.bytes.len() != expected {
        return Err(Error::Damaged);
    }
    let mut out = BoundedVec {
        bytes: Vec::new(),
        limit,
        exceeded: false,
    };
    let written = {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        encoder.write_header().and_then(|mut writer| {
            writer.write_image_data(image.bytes.as_ref())?;
            writer.finish()
        })
    };
    if written.is_err() {
        return Err(if out.exceeded {
            Error::TooLarge
        } else {
            Error::Damaged
        });
    }
    Ok(Png {
        bytes: out.bytes,
        width,
        height,
    })
}

/// Checks the leading bytes of a Windows `CF_DIB` / `CF_DIBV5` header before reading pixel data.
#[cfg(any(windows, test))]
pub(crate) fn check_dib_header(header: &[u8]) -> Result<(), Error> {
    let Some((size_bytes, rest)) = header.split_at_checked(4) else {
        return Err(Error::Damaged);
    };
    let Some((width_bytes, rest)) = rest.split_at_checked(4) else {
        return Err(Error::Damaged);
    };
    let Some((height_bytes, _)) = rest.split_at_checked(4) else {
        return Err(Error::Damaged);
    };
    let size = u32::from_le_bytes(size_bytes.try_into().map_err(|_| Error::Damaged)?);
    if size < MIN_DIB_HEADER {
        return Err(Error::Damaged);
    }
    let width = i32::from_le_bytes(width_bytes.try_into().map_err(|_| Error::Damaged)?);
    let height = i32::from_le_bytes(height_bytes.try_into().map_err(|_| Error::Damaged)?);
    check_dimensions(width.unsigned_abs(), height.unsigned_abs())
}

fn decode_error(err: &png::DecodingError) -> Error {
    match err {
        png::DecodingError::LimitsExceeded => Error::TooLarge,
        _ => Error::Damaged,
    }
}

/// Stops PNG encoding once the output would exceed `limit` bytes.
#[cfg(any(windows, target_os = "macos", test))]
struct BoundedVec {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

#[cfg(any(windows, target_os = "macos", test))]
impl Write for BoundedVec {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.bytes.len().saturating_add(buf.len()) > self.limit {
            self.exceeded = true;
            return Err(io::Error::new(io::ErrorKind::FileTooLarge, "too large"));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Builds a minimal PNG header (signature + IHDR) with valid CRC and no IDAT payload.
    fn ihdr_only_png(width: u32, height: u32) -> Vec<u8> {
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        // 8-bit RGBA, deflate, adaptive filter, no interlace.
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        let mut out = Vec::new();
        out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        out.extend_from_slice(&(13u32).to_be_bytes());
        out.extend_from_slice(b"IHDR");
        out.extend_from_slice(&ihdr);
        let crc = crc32(&out[12..]);
        out.extend_from_slice(&crc.to_be_bytes());
        out
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = u32::MAX;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        !crc
    }

    fn make_png(
        width: u32,
        height: u32,
        color: png::ColorType,
        depth: png::BitDepth,
        palette: Option<&[u8]>,
        data: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, width, height);
            encoder.set_color(color);
            encoder.set_depth(depth);
            if let Some(palette) = palette {
                encoder.set_palette(palette);
            }
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(data).unwrap();
        }
        out
    }

    /// Tiny PNG headers claiming huge dimensions are refused before any pixel memory is allocated.
    #[gtest]
    fn huge_png_header_is_refused_without_allocating_pixels() {
        let bomb = ihdr_only_png(100_000, 100_000);
        expect_that!(
            matches!(Png::from_bytes(bomb), Err(Error::TooLarge)),
            eq(true)
        );

        let just_over = ihdr_only_png(4097, 4096);
        expect_that!(
            matches!(Png::from_bytes(just_over), Err(Error::TooLarge)),
            eq(true)
        );

        let zero = ihdr_only_png(0, 10);
        expect_that!(
            matches!(Png::from_bytes(zero), Err(Error::Damaged)),
            eq(true)
        );

        // 4K, 5K and dual-4K headers all fit within MAX_PIXELS.
        for (width, height) in [(3840, 2160), (5120, 2880), (7680, 2160)] {
            let valid = Png::from_bytes(ihdr_only_png(width, height)).unwrap();
            expect_that!(valid.width(), eq(width));
            expect_that!(valid.height(), eq(height));
        }

        // A valid header whose byte stream exceeds MAX_BYTES is refused before decoding.
        let mut oversized = ihdr_only_png(1, 1);
        oversized.resize(MAX_BYTES + 1, 0);
        expect_that!(
            matches!(Png::from_bytes(oversized), Err(Error::TooLarge)),
            eq(true)
        );
    }

    /// Every common PNG color type and depth decodes to 8-bit RGBA and round-trips through encoding.
    #[gtest]
    fn png_color_types_round_trip_to_rgba() {
        // RGBA 8-bit
        let rgba = [10, 20, 30, 200, 40, 50, 60, 255];
        let png = Png::from_bytes(make_png(
            2,
            1,
            png::ColorType::Rgba,
            png::BitDepth::Eight,
            None,
            &rgba,
        ))
        .unwrap();
        let decoded = decode_png(&png).unwrap();
        expect_that!(decoded.width, eq(2));
        expect_that!(decoded.height, eq(1));
        expect_that!(decoded.bytes.as_ref(), eq(&rgba));
        let reencoded = encode_png(&decoded).unwrap();
        let again = decode_png(&reencoded).unwrap();
        expect_that!(again.bytes.as_ref(), eq(&rgba));

        // RGB 8-bit gains opaque alpha
        let rgb = [10, 20, 30];
        let png = Png::from_bytes(make_png(
            1,
            1,
            png::ColorType::Rgb,
            png::BitDepth::Eight,
            None,
            &rgb,
        ))
        .unwrap();
        let decoded = decode_png(&png).unwrap();
        expect_that!(decoded.bytes.as_ref(), eq(&[10, 20, 30, 255]));

        // Grayscale 8-bit expands to RGBA
        let gray = [128];
        let png = Png::from_bytes(make_png(
            1,
            1,
            png::ColorType::Grayscale,
            png::BitDepth::Eight,
            None,
            &gray,
        ))
        .unwrap();
        let decoded = decode_png(&png).unwrap();
        expect_that!(decoded.bytes.as_ref(), eq(&[128, 128, 128, 255]));

        // Indexed palette expands to RGBA
        let palette = [7, 8, 9];
        let png = Png::from_bytes(make_png(
            1,
            1,
            png::ColorType::Indexed,
            png::BitDepth::Eight,
            Some(&palette),
            &[0],
        ))
        .unwrap();
        let decoded = decode_png(&png).unwrap();
        expect_that!(decoded.bytes.as_ref(), eq(&[7, 8, 9, 255]));

        // 16-bit RGBA strips cleanly to 8-bit RGBA
        let rgba16 = [0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0];
        let png = Png::from_bytes(make_png(
            1,
            1,
            png::ColorType::Rgba,
            png::BitDepth::Sixteen,
            None,
            &rgba16,
        ))
        .unwrap();
        let decoded = decode_png(&png).unwrap();
        expect_that!(decoded.bytes.as_ref(), eq(&[0x12, 0x56, 0x9a, 0xde]));

        // Non-PNG bytes and headers without image data are rejected as damaged
        expect_that!(
            matches!(Png::from_bytes(Vec::new()), Err(Error::Damaged)),
            eq(true)
        );
        expect_that!(
            matches!(Png::from_bytes(b"not a png".to_vec()), Err(Error::Damaged)),
            eq(true)
        );
        let header_only = Png::from_bytes(ihdr_only_png(2, 2)).unwrap();
        expect_that!(
            matches!(decode_png(&header_only), Err(Error::Damaged)),
            eq(true)
        );
    }

    /// Windows DIB headers with huge or negative extreme dimensions are refused before allocation.
    #[gtest]
    fn dib_header_rejects_huge_or_malformed_bitmaps() {
        let header = |size: u32, width: i32, height: i32| {
            let mut bytes = [0u8; 16];
            bytes[0..4].copy_from_slice(&size.to_le_bytes());
            bytes[4..8].copy_from_slice(&width.to_le_bytes());
            bytes[8..12].copy_from_slice(&height.to_le_bytes());
            bytes
        };

        // Valid bottom-up and top-down headers
        expect_that!(check_dib_header(&header(124, 3840, 2160)).is_ok(), eq(true));
        expect_that!(check_dib_header(&header(40, 1920, -1080)).is_ok(), eq(true));

        // Huge dimensions, including i32::MIN overflow edge
        expect_that!(
            matches!(
                check_dib_header(&header(124, 100_000, 100_000)),
                Err(Error::TooLarge)
            ),
            eq(true)
        );
        expect_that!(
            matches!(
                check_dib_header(&header(124, i32::MIN, 1)),
                Err(Error::TooLarge)
            ),
            eq(true)
        );

        // Truncated, small header size, or zero dimension
        expect_that!(
            matches!(check_dib_header(&[0; 8]), Err(Error::Damaged)),
            eq(true)
        );
        expect_that!(
            matches!(check_dib_header(&header(12, 10, 10)), Err(Error::Damaged)),
            eq(true)
        );
        expect_that!(
            matches!(check_dib_header(&header(40, 0, 10)), Err(Error::Damaged)),
            eq(true)
        );
    }

    /// Encoding checks dimensions and byte length before writing PNG data.
    #[gtest]
    fn encode_png_checks_size_and_pixel_buffer_length() {
        let huge = arboard::ImageData {
            width: 100_000,
            height: 100_000,
            bytes: (&[][..]).into(),
        };
        expect_that!(matches!(encode_png(&huge), Err(Error::TooLarge)), eq(true));

        let truncated = arboard::ImageData {
            width: 2,
            height: 2,
            bytes: (&[0u8; 4][..]).into(),
        };
        expect_that!(
            matches!(encode_png(&truncated), Err(Error::Damaged)),
            eq(true)
        );

        // Overflowing the byte limit during the trailing IEND chunk returns TooLarge
        let pixel = arboard::ImageData {
            width: 1,
            height: 1,
            bytes: (&[10u8, 20, 30, 255][..]).into(),
        };
        let encoded = encode_png(&pixel).unwrap();
        let exact = encoded.as_bytes().len();
        expect_that!(encode_png_within(&pixel, exact).is_ok(), eq(true));
        expect_that!(
            matches!(encode_png_within(&pixel, exact - 1), Err(Error::TooLarge)),
            eq(true)
        );
    }
}
