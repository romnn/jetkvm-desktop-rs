//! The Windows backend that reads each picture back to host memory, tried after Vulkan video:
//! `d3d11va`, the GPU's decoder through FFmpeg's Direct3D 11 device.
//!
//! FFmpeg drives the GPU's DXVA decoder itself, so H.265 needs no decoder from the Microsoft
//! Store, and it loads Direct3D 11 when the backend opens.

use jetkvm_desktop_ffmpeg_sys as ffi;

use super::Backend;
use super::readback::HostReadback;

/// Returns the backends, in the order the decoder prefers them.
pub(super) fn readback_backends() -> Vec<Box<dyn Backend>> {
    vec![Box::new(HostReadback {
        name: "d3d11va",
        device_type: ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA,
    })]
}
