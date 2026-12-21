//! The Linux hardware backends, one per Cargo feature, tried in this order before FFmpeg's
//! software decoder:
//!
//! - `vulkan`: Vulkan video on the device `wgpu` renders with, each picture copied on the
//!   GPU into images the renderer samples.
//! - `nvdec`: NVDEC through CUDA, each picture read back to host memory.
//! - `vaapi`: VAAPI, each picture read back to host memory.

cfg_select! {
    feature = "vulkan" => {
        mod vulkan;
    }
    _ => {
        mod vulkan_disabled;
        use vulkan_disabled as vulkan;
    }
}

#[cfg(feature = "nvdec")]
mod nvdec;
#[cfg(feature = "vaapi")]
mod vaapi;

use super::Backend;

pub(crate) use self::vulkan::GpuPicture;
pub use self::vulkan::{VideoContext, request_device};

/// Returns the enabled hardware backends, in the order the decoder prefers them.
pub(super) fn hardware_backends(video: &VideoContext) -> Vec<Box<dyn Backend>> {
    let mut backends: Vec<Box<dyn Backend>> = Vec::new();
    backends.extend(vulkan::backend(video));
    #[cfg(feature = "nvdec")]
    backends.push(Box::new(nvdec::backend()));
    #[cfg(feature = "vaapi")]
    backends.push(Box::new(vaapi::backend()));
    backends
}
