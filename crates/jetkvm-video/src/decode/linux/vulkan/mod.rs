//! The `vulkan` backend: FFmpeg decodes with Vulkan video on the device `wgpu` renders
//! with, and the render thread copies each picture on the GPU into the textures it samples.
//!
//! The copy keeps FFmpeg's decoded images, which it goes on decoding into and referencing,
//! apart from the textures `wgpu` tracks.
//!
//! Each queue of the device has one owner:
//!
//! - `wgpu` renders and presents on queue 0 of family 0, and the render thread records
//!   the picture copies on the same queue, so copy, barrier and sampling are ordered on
//!   it.
//! - FFmpeg decodes, and prepares new frames, on one queue in each other family it needs,
//!   and submits under the decoder-queue lock.
//! - Work that waits for the whole device to go idle, such as configuring or dropping a
//!   surface, holds that lock: [`VideoContext::with_decoder_queues_locked`].
//!
//! See [ADR 8](../../../../../../adr/0008-vulkan-video-on-linux.md).

mod copy;
mod device;
mod hwcontext;
mod queues;

use std::ffi::{CStr, c_int};
use std::ptr::NonNull;
use std::sync::Arc;

use ash::vk::{self, Handle as _};
use ffmpeg_sys_next as ffi;
use parking_lot::Mutex;

use self::queues::QueuePlan;
use super::ffmpeg::{BufferRef, Frame};
use super::{Backend, DecodeError, FramesSetup};
use crate::frame::{ColorSpace, FrameSize, Picture};

pub(crate) use self::copy::GpuCopier;
pub use self::device::request_device;

/// Handle to a Vulkan device shared between `wgpu` and FFmpeg.
///
/// Cloning is cheap and keeps the underlying `wgpu::Device` alive for as long as any
/// decoder or decoded frame needs it.
#[derive(Clone, Default)]
pub struct VideoContext {
    shared: Option<Arc<SharedVulkan>>,
}

impl VideoContext {
    /// Runs `operation` while the decoder cannot submit GPU work.
    ///
    /// `wgpu` waits for the whole device to go idle when it configures or drops a surface,
    /// which Vulkan allows only while no other thread submits to any of the device's
    /// queues; run such calls through this.
    pub fn with_decoder_queues_locked<R>(&self, operation: impl FnOnce() -> R) -> R {
        let _queues = self
            .shared
            .as_ref()
            .map(|shared| shared.decoder_queues.lock());
        operation()
    }
}

impl std::fmt::Debug for VideoContext {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VideoContext")
            .field("vulkan_video", &self.shared.is_some())
            .finish()
    }
}

/// The device features FFmpeg is told are enabled beyond those `wgpu` enables.
#[derive(Debug, Clone, Copy)]
struct DeviceFeatures {
    sampler_ycbcr_conversion: bool,
    video_maintenance1: bool,
}

/// The Vulkan device `wgpu` and FFmpeg share.
struct SharedVulkan {
    /// Keeps the `VkDevice` alive for FFmpeg and for the pictures in its pool.
    device: wgpu::Device,
    /// The device's function table, valid for as long as `device` lives.
    raw: ash::Device,
    /// `wgpu`'s queue, on which the render thread also copies pictures.
    graphics_queue: vk::Queue,
    instance_extensions: Vec<&'static CStr>,
    device_extensions: Vec<&'static CStr>,
    features: DeviceFeatures,
    queues: QueuePlan,
    /// Held by FFmpeg around each submission to its queues, and by the render thread
    /// around work that waits for the whole device.
    decoder_queues: Mutex<()>,
}

/// Returns the `vulkan` backend when `video` shares a device with Vulkan video.
pub(super) fn backend(video: &VideoContext) -> Option<Box<dyn Backend>> {
    let shared = Arc::clone(video.shared.as_ref()?);
    Some(Box::new(VulkanBackend { shared }))
}

struct VulkanBackend {
    shared: Arc<SharedVulkan>,
}

impl Backend for VulkanBackend {
    fn name(&self) -> &'static str {
        "vulkan"
    }

    fn device_type(&self) -> ffi::AVHWDeviceType {
        ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN
    }

    fn device(&self) -> Result<BufferRef, DecodeError> {
        hwcontext::create(&self.shared)
    }

    fn frames_setup(&self) -> Option<FramesSetup> {
        Some(hwcontext::create_frames)
    }

    fn picture(&self, frame: Frame) -> Result<Picture, DecodeError> {
        GpuPicture::new(frame, Arc::clone(&self.shared)).map(Picture::Gpu)
    }
}

/// A decoded picture still in FFmpeg's frame pool, to be copied by a [`GpuCopier`].
///
/// Holding it keeps FFmpeg from reusing the frame.
pub(crate) struct GpuPicture {
    frame: Frame,
    shared: Arc<SharedVulkan>,
    size: FrameSize,
    color_space: ColorSpace,
}

impl GpuPicture {
    /// Checks that `frame` is a single-image NV12 Vulkan frame.
    fn new(frame: Frame, shared: Arc<SharedVulkan>) -> Result<Self, DecodeError> {
        let raw = frame.get();
        if raw.format != ffi::AVPixelFormat::AV_PIX_FMT_VULKAN as c_int {
            return Err(DecodeError::PixelFormat(raw.format));
        }
        let (Ok(width), Ok(height)) = (u32::try_from(raw.width), u32::try_from(raw.height)) else {
            return Err(DecodeError::PixelFormat(raw.format));
        };
        // SAFETY: the frame's reference keeps its frames context alive, and nothing writes
        // the fields read here once the context is initialized.
        let frames = unsafe { frames_context(raw)?.as_ref() };
        let (Ok(pool_width), Ok(pool_height)) =
            (u32::try_from(frames.width), u32::try_from(frames.height))
        else {
            return Err(DecodeError::PixelFormat(raw.format));
        };
        let fits = width > 0 && height > 0 && width <= pool_width && height <= pool_height;
        if frames.sw_format != ffi::AVPixelFormat::AV_PIX_FMT_NV12 || !fits {
            return Err(DecodeError::PixelFormat(frames.sw_format as c_int));
        }
        let Some(&vk_frame) = raw.data.first().filter(|data| !data.is_null()) else {
            return Err(DecodeError::Gpu {
                step: "vulkan_frame",
                message: "the decoded frame has no AVVkFrame".into(),
            });
        };
        #[expect(
            clippy::cast_ptr_alignment,
            reason = "FFmpeg allocates the AVVkFrame behind data[0] with its own alignment"
        )]
        let vk_frame = vk_frame.cast::<ffi::AVVkFrame>();
        // SAFETY: a Vulkan frame's `data[0]` is the `AVVkFrame` FFmpeg allocated for it,
        // and only the image handles, which never change for a frame, are read here.
        let images = unsafe { (*vk_frame).img };
        if images
            .get(1)
            .is_some_and(|&image| vk::Image::from_raw(image) != vk::Image::null())
        {
            return Err(DecodeError::Gpu {
                step: "vulkan_frame",
                message: "the decoded frame keeps its planes in separate images".into(),
            });
        }
        let color_space = frame.color_space();
        Ok(Self {
            frame,
            shared,
            size: FrameSize { width, height },
            color_space,
        })
    }

    pub(crate) fn size(&self) -> FrameSize {
        self.size
    }

    pub(crate) fn color_space(&self) -> ColorSpace {
        self.color_space
    }
}

/// Returns the frames context of a hardware frame, which the frame's reference keeps alive.
fn frames_context(frame: &ffi::AVFrame) -> Result<NonNull<ffi::AVHWFramesContext>, DecodeError> {
    // SAFETY: a hardware frame's `hw_frames_ctx`, when set, is a buffer reference whose
    // data is the `AVHWFramesContext` the frame came from.
    let frames = unsafe { frame.hw_frames_ctx.as_ref() }.and_then(|reference| {
        #[expect(
            clippy::cast_ptr_alignment,
            reason = "FFmpeg allocates AVHWFramesContext with av_malloc's maximal alignment"
        )]
        let frames = reference.data.cast::<ffi::AVHWFramesContext>();
        NonNull::new(frames)
    });
    frames.ok_or_else(|| DecodeError::Gpu {
        step: "vulkan_frame",
        message: "the decoded frame has no frames context".into(),
    })
}

/// Wraps a failed Vulkan call as a [`DecodeError`].
fn vulkan_error(step: &'static str) -> impl FnOnce(vk::Result) -> DecodeError {
    move |result| DecodeError::Gpu {
        step,
        message: result.to_string(),
    }
}
