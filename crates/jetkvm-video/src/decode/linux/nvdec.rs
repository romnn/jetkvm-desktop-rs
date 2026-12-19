//! The `nvdec` backend: NVIDIA's decoder through FFmpeg's CUDA device, with each picture
//! read back to host memory.
//!
//! It serves NVIDIA drivers without Vulkan video.

use ffmpeg_sys_next as ffi;

use super::readback::HostReadback;

pub(super) fn backend() -> HostReadback {
    HostReadback {
        name: "nvdec",
        device_type: ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA,
    }
}
