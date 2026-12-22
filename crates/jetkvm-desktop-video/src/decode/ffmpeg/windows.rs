//! The Windows hardware backend: `d3d11va`, the GPU's decoder through FFmpeg's Direct3D 11
//! device, with each picture read back to host memory.
//!
//! FFmpeg drives the GPU's DXVA decoder itself, so H.265 needs no decoder from the Microsoft
//! Store, and it loads Direct3D 11 when the backend opens.

use jetkvm_desktop_ffmpeg_sys as ffi;

use super::Backend;
use super::readback::HostReadback;

pub(crate) use crate::decode::host_only::GpuPicture;
pub use crate::decode::host_only::{VideoContext, request_device};

/// Returns the hardware backends, in the order the decoder prefers them.
pub(super) fn hardware_backends(_video: &VideoContext) -> Vec<Box<dyn Backend>> {
    vec![Box::new(HostReadback {
        name: "d3d11va",
        device_type: ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA,
    })]
}
