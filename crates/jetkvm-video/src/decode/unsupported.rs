//! The decoder on platforms without a hardware implementation yet.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use crate::frame::{AccessUnit, ColorSpace, DecodedFrame, FrameSize, HostPlanes};

/// Decoding is not available on this platform.
#[derive(Debug, thiserror::Error)]
#[error("hardware decoding is not implemented on this platform")]
pub struct DecodeError;

pub(crate) use crate::decode::host_only::GpuPicture;
pub use crate::decode::host_only::{VideoContext, request_device};

pub(crate) struct Decoder;

impl Decoder {
    pub(crate) fn with_context(_context: &VideoContext, _pictures: Arc<AtomicU64>) -> Self {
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
    pub(crate) fn skip(&mut self, _unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        Err(DecodeError)
    }

    #[expect(
        clippy::unused_self,
        reason = "the stand-in keeps the platform decoders' methods, so shared code calls any \
                  platform the same way"
    )]
    pub(crate) fn needs_keyframe(&self) -> bool {
        false
    }

    #[expect(
        clippy::unused_self,
        reason = "the stand-in keeps the platform decoders' methods, so shared code calls any \
                  platform the same way"
    )]
    pub(crate) fn backend(&self) -> Option<&'static str> {
        None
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

/// A host-memory picture, which no decoder produces here.
pub(crate) enum HostPicture {}

impl HostPicture {
    pub(crate) fn size(&self) -> FrameSize {
        match *self {}
    }

    pub(crate) fn color_space(&self) -> ColorSpace {
        match *self {}
    }

    pub(crate) fn planes(&self) -> HostPlanes<'_> {
        match *self {}
    }
}
