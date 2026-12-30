//! Limits and conversions for clipboard pictures.

use std::io::Cursor;

use image::{DynamicImage, ImageError, codecs::png::PngDecoder};

use crate::{Error, Held, LARGEST_PNG};

const LARGEST_PIXELS: u64 = 16 << 20;

pub fn check_size(size: usize, png: bool) -> Result<(), Error> {
    let limit = if png {
        LARGEST_PNG
    } else {
        (128 << 20) + (1 << 20)
    };
    (size <= limit).then_some(()).ok_or(Error::PictureTooLarge)
}

pub enum Reading<'a> {
    Held { secrets: bool },
    Picture(&'a mut Vec<u8>),
}

impl Reading<'_> {
    pub fn secrets(&self) -> bool {
        matches!(self, Self::Held { secrets: true })
    }

    pub fn picture(self, read: impl FnOnce() -> Result<Vec<u8>, Error>) -> Result<Held, Error> {
        if let Self::Picture(png) = self {
            *png = read()?;
            check_png(png)?;
        }
        Ok(Held::Picture)
    }
}

fn check_png(bytes: &[u8]) -> Result<(), Error> {
    check_size(bytes.len(), true)?;
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    let info = decoder.read_header_info().map_err(|_| Error::Damaged)?;
    dimensions(info.width, info.height)
}

pub fn decode_png(bytes: &[u8]) -> Result<arboard::ImageData<'static>, Error> {
    check_png(bytes)?;
    let decoder = PngDecoder::with_limits(Cursor::new(bytes), image::Limits::default())?;
    let image = DynamicImage::from_decoder(decoder)?.into_rgba8();
    Ok(arboard::ImageData {
        width: image.width() as usize,
        height: image.height() as usize,
        bytes: image.into_raw().into(),
    })
}

fn dimensions(width: u32, height: u32) -> Result<(), Error> {
    (u64::from(width) * u64::from(height) <= LARGEST_PIXELS)
        .then_some(())
        .ok_or(Error::PictureTooLarge)
}

#[cfg(any(windows, target_os = "macos"))]
pub fn encode(decoder: impl image::ImageDecoder) -> Result<Vec<u8>, Error> {
    use image::{ExtendedColorType, ImageEncoder as _, codecs::png::PngEncoder};

    let (width, height) = decoder.dimensions();
    dimensions(width, height)?;
    let rgba = DynamicImage::from_decoder(decoder)?.into_rgba8();
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes).write_image(
        &rgba,
        rgba.width(),
        rgba.height(),
        ExtendedColorType::Rgba8,
    )?;
    Ok(bytes)
}

impl From<ImageError> for Error {
    fn from(error: ImageError) -> Self {
        match error {
            ImageError::Limits(_) => Self::PictureTooLarge,
            _ => Self::Damaged,
        }
    }
}

#[test]
fn rejects_a_picture_above_either_limit() {
    assert!(dimensions(4096, 4096).is_ok());
    assert!(dimensions(4097, 4096).is_err());
    assert!(check_size(LARGEST_PNG + 1, true).is_err());
}
