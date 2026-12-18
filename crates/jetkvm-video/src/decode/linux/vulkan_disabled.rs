//! The device and GPU pictures when the `vulkan` backend is disabled: an ordinary `wgpu`
//! device, beside which the other backends decode, and no GPU pictures.

use super::Backend;

pub(crate) use crate::decode::host_only::{GpuCopier, GpuPicture};
pub use crate::decode::host_only::{VideoContext, request_device};

pub(super) fn backend(_video: &VideoContext) -> Option<Box<dyn Backend>> {
    None
}
