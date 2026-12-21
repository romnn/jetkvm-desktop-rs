//! The `software` backend: FFmpeg's own H.264 and H.265 decoders on the CPU, with their
//! hand-written SIMD, tried after every hardware backend.
//!
//! It is always built, so every Linux build decodes something; FFmpeg hands its pictures
//! out in host memory, which the renderer uploads as they are.

use super::ffmpeg::Frame;
use super::host::HostPicture;
use super::{Backend, DecodeError, Hardware};
use crate::frame::Picture;

pub(super) struct Software;

impl Backend for Software {
    fn name(&self) -> &'static str {
        "software"
    }

    fn hardware(&self) -> Result<Option<Hardware>, DecodeError> {
        Ok(None)
    }

    fn picture(&mut self, frame: Frame) -> Result<Picture, DecodeError> {
        Ok(Picture::Host(HostPicture::new(frame)?))
    }
}
