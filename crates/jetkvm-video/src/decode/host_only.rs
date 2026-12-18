//! The device and GPU picture types of a decoder that hands every picture over in host
//! memory: an ordinary `wgpu` device, and no GPU pictures.

use crate::decode::{DecodeError, GraphicsDevice};
use crate::frame::{ColorSpace, FrameSize, PlaneTextures};

/// The GPU context the decoder shares with the renderer, which is empty when the decoder
/// shares no GPU work with it.
#[derive(Debug, Clone, Default)]
pub struct VideoContext {}

impl VideoContext {
    /// Runs `operation` while the decoder cannot submit GPU work.
    ///
    /// `wgpu` waits for the whole device to go idle when it configures or drops a surface,
    /// which Vulkan allows only while no other thread submits to any of the device's
    /// queues; run such calls through this.
    pub fn with_decoder_queues_locked<R>(&self, operation: impl FnOnce() -> R) -> R {
        operation()
    }
}

/// Opens an ordinary `wgpu` device.
///
/// # Errors
///
/// Returns [`wgpu::RequestDeviceError`] when the adapter cannot open a device.
pub async fn request_device(
    adapter: &wgpu::Adapter,
) -> Result<GraphicsDevice, wgpu::RequestDeviceError> {
    let (device, queue) = crate::decode::plain_device(adapter).await?;
    Ok(GraphicsDevice {
        device,
        queue,
        video: VideoContext {},
    })
}

/// A picture in GPU memory, which this decoder never produces.
pub(crate) enum GpuPicture {}

impl GpuPicture {
    pub(crate) fn size(&self) -> FrameSize {
        match *self {}
    }

    pub(crate) fn color_space(&self) -> ColorSpace {
        match *self {}
    }
}

/// Copies GPU pictures, of which there are none.
pub(crate) enum GpuCopier {}

impl GpuCopier {
    pub(crate) fn new(picture: &GpuPicture) -> Result<Self, DecodeError> {
        match *picture {}
    }

    pub(crate) fn create_planes(
        &mut self,
        _device: &wgpu::Device,
        _size: FrameSize,
    ) -> Result<PlaneTextures, DecodeError> {
        match *self {}
    }

    pub(crate) fn copy(
        &mut self,
        _picture: GpuPicture,
        _destination: &PlaneTextures,
    ) -> Result<(), DecodeError> {
        match *self {}
    }
}
