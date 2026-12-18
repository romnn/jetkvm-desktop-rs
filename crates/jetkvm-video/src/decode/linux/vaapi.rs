//! The `vaapi` backend: Intel and AMD decoders through VAAPI, with each picture read back
//! to host memory.

use ffmpeg_sys_next as ffi;

use super::readback::HostReadback;

pub(super) fn backend() -> HostReadback {
    HostReadback {
        name: "vaapi",
        device_type: ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
    }
}
