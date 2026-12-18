//! The decoder on platforms without a hardware implementation yet.

use crate::decode::GraphicsDevice;
use crate::frame::{AccessUnit, ColorSpace, DecodedFrame, FrameContent, FrameSize};

/// Decoding is not available on this platform.
#[derive(Debug, thiserror::Error)]
#[error("hardware decoding is not implemented on this platform")]
pub struct DecodeError;

/// Placeholder shared GPU context on platforms without a hardware decoder yet.
#[derive(Debug, Clone, Default)]
pub struct VideoContext;

/// Opens a standard `wgpu` device on platforms without shared hardware decoding yet.
///
/// # Errors
///
/// Returns [`wgpu::RequestDeviceError`] when the adapter cannot open a device.
pub async fn request_device(
    adapter: &wgpu::Adapter,
) -> Result<GraphicsDevice, wgpu::RequestDeviceError> {
    let (device, queue) = adapter
        .request_device(&wgpu::DeviceDescriptor {
            label: Some("jetkvm"),
            ..wgpu::DeviceDescriptor::default()
        })
        .await?;
    Ok(GraphicsDevice {
        device,
        queue,
        video: VideoContext,
    })
}

pub(crate) struct Decoder;

impl Decoder {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn with_context(_context: VideoContext) -> Self {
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

    pub(crate) fn content(&self) -> Option<FrameContent<'_>> {
        match *self {}
    }
}
