//! The Linux backends that read each picture back to host memory, one per Cargo feature,
//! tried in this order after Vulkan video:
//!
//! - `nvdec`: NVDEC through CUDA.
//! - `vaapi`: VAAPI.

#[cfg(feature = "nvdec")]
mod nvdec;
#[cfg(feature = "vaapi")]
mod vaapi;

use super::Backend;

/// Returns the enabled backends, in the order the decoder prefers them.
pub(super) fn readback_backends() -> Vec<Box<dyn Backend>> {
    vec![
        #[cfg(feature = "nvdec")]
        Box::new(nvdec::backend()),
        #[cfg(feature = "vaapi")]
        Box::new(vaapi::backend()),
    ]
}
