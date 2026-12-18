//! The decoder on platforms without a hardware implementation yet.

use crate::frame::{AccessUnit, ColorSpace, DecodedFrame, FrameSize, Nv12};

/// Decoding is not available on this platform.
#[derive(Debug, thiserror::Error)]
#[error("hardware decoding is not implemented on this platform")]
pub struct DecodeError;

pub(crate) struct Decoder;

impl Decoder {
    pub(crate) fn new() -> Self {
        Self
    }

    #[expect(
        clippy::unused_self,
        reason = "the stand-in keeps the platform decoders' methods, so shared code calls any \
                  platform the same way"
    )]
    pub(crate) fn decode(&mut self, _unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        Err(DecodeError)
    }

    #[expect(
        clippy::unused_self,
        reason = "the stand-in keeps the platform decoders' methods, so shared code calls any \
                  platform the same way"
    )]
    pub(crate) fn take_picture(&mut self) -> Result<Option<DecodedFrame>, DecodeError> {
        Err(DecodeError)
    }
}

/// No frame is ever decoded here, so the storage holds nothing.
pub(crate) enum Storage {}

impl Storage {
    pub(crate) fn size(&self) -> FrameSize {
        match *self {}
    }

    pub(crate) fn color_space(&self) -> ColorSpace {
        match *self {}
    }

    pub(crate) fn nv12(&self) -> Nv12<'_> {
        match *self {}
    }
}
