//! The device and GPU picture types of a decoder that hands every picture over in host
//! memory: an ordinary `wgpu` device, and no GPU pictures.

use crate::decode::{Acceleration, DecodeError, GraphicsDevice};
use crate::frame::{ColorSpace, FrameSize, PlaneTextures};

/// The GPU context the decoder shares with the renderer, which holds only whether it may
/// decode in hardware, as the decoder shares no GPU work with it.
#[derive(Debug, Clone, Default)]
pub struct VideoContext {
    acceleration: Acceleration,
}

impl VideoContext {
    /// Returns the context of a decoder that decodes only in software.
    #[must_use]
    pub fn software() -> Self {
        Self {
            acceleration: Acceleration::Off,
        }
    }

    #[cfg_attr(
        windows,
        expect(
            dead_code,
            reason = "Windows has no software decoder yet, so it decodes in hardware whatever \
                      is asked"
        )
    )]
    pub(crate) fn acceleration(&self) -> Acceleration {
        self.acceleration
    }

    /// Runs `operation` while the decoder cannot submit GPU work.
    ///
    /// `wgpu` waits for the whole device to go idle when it configures or drops a surface,
    /// which Vulkan allows only while no other thread submits to any of the device's
    /// queues; run such calls through this.
    pub fn with_decoder_queues_locked<R>(&self, operation: impl FnOnce() -> R) -> R {
        operation()
    }
}

/// Opens an ordinary `wgpu` device, beside which the decoder decodes as `acceleration`
/// allows.
///
/// # Errors
///
/// Returns [`wgpu::RequestDeviceError`] when the adapter cannot open a device.
pub async fn request_device(
    adapter: &wgpu::Adapter,
    acceleration: Acceleration,
) -> Result<GraphicsDevice, wgpu::RequestDeviceError> {
    let (device, queue) = crate::decode::plain_device(adapter).await?;
    Ok(GraphicsDevice {
        device,
        queue,
        video: VideoContext { acceleration },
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

    pub(crate) fn bind_group(
        &mut self,
        _device: &wgpu::Device,
        _bind: impl FnOnce(&PlaneTextures) -> wgpu::BindGroup,
    ) -> Result<wgpu::BindGroup, DecodeError> {
        match *self {}
    }
}
