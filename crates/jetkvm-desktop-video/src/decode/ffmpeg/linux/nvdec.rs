//! The `nvdec` backend: NVIDIA's decoder through FFmpeg's CUDA device, with each picture
//! read back to host memory.
//!
//! It serves NVIDIA drivers without Vulkan video.

use jetkvm_desktop_ffmpeg_sys as ffi;

use crate::decode::ffmpeg::readback::HostReadback;

pub(super) fn backend() -> HostReadback {
    HostReadback {
        name: "nvdec",
        device_type: ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA,
    }
}
