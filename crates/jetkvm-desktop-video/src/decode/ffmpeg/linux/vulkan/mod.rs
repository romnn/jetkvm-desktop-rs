//! The `vulkan` backend: FFmpeg decodes with Vulkan video on the device `wgpu` renders
//! with, and the decoder thread copies each picture it hands out, on the GPU, into images
//! the renderer samples.
//!
//! The copy keeps FFmpeg's decoded images, which it goes on decoding into and referencing,
//! apart from the images `wgpu` samples, and the copy's place on the decoder thread keeps
//! decoding from ever waiting for the render thread.
//!
//! Each queue of the device has one owner:
//!
//! - `wgpu` renders and presents on queue 0 of family 0.
//! - The decoder thread decodes and prepares new frames through FFmpeg, and copies pictures
//!   out, on one queue in each other family it needs, and submits under the decoder-queue
//!   lock.
//! - Work that waits for the whole device to go idle, such as configuring or dropping a
//!   surface, holds that lock: [`VideoContext::with_decoder_queues_locked`].
//!
//! See [ADR 8](../../../../../../adr/0008-vulkan-video-on-linux.md).

mod copy;
mod device;
mod hwcontext;
mod planes;
mod queues;

use std::ffi::{CStr, c_int};
use std::ptr::NonNull;
use std::sync::Arc;

use ash::vk;
use jetkvm_desktop_ffmpeg_sys as ffi;
use parking_lot::Mutex;

use self::copy::Copier;
use self::planes::PlaneSet;
use self::queues::QueuePlan;
use crate::decode::Acceleration;
use crate::decode::ffmpeg::owned::Frame;
use crate::decode::ffmpeg::visible::Visible;
use crate::decode::ffmpeg::{Backend, DecodeError, Hardware};
use crate::frame::{Codec, ColorSpace, FrameSize, Picture, PlaneTextures};

pub use self::device::request_device;

/// Handle to a Vulkan device shared between `wgpu` and FFmpeg.
///
/// Cloning is cheap and keeps the underlying `wgpu::Device` alive for as long as any
/// decoder or decoded frame needs it.
#[derive(Clone, Default)]
pub struct VideoContext {
    shared: Option<Arc<SharedVulkan>>,
    acceleration: Acceleration,
}

impl VideoContext {
    /// Returns the context of a decoder that decodes only in software, beside no GPU.
    #[must_use]
    pub fn software() -> Self {
        Self {
            shared: None,
            acceleration: Acceleration::Off,
        }
    }

    pub(crate) fn acceleration(&self) -> Acceleration {
        self.acceleration
    }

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
            .field("acceleration", &self.acceleration)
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
    /// The decoder thread's compute queue, which FFmpeg and the picture copies share.
    compute_queue: vk::Queue,
    /// The device's memory types, for the images pictures are copied into.
    memory: vk::PhysicalDeviceMemoryProperties,
    instance_extensions: Vec<&'static CStr>,
    device_extensions: Vec<&'static CStr>,
    features: DeviceFeatures,
    queues: QueuePlan,
    /// Held by the decoder thread around each submission to its queues, and by the render
    /// thread around work that waits for the whole device.
    decoder_queues: Mutex<()>,
}

/// Returns the `vulkan` backend when `video` shares a device with Vulkan video.
pub(super) fn backend(video: &VideoContext) -> Option<Box<dyn Backend>> {
    let shared = Arc::clone(video.shared.as_ref()?);
    let copier = Copier::new(&shared)
        .inspect_err(|err| tracing::warn!(%err, "preparing the picture copies failed"))
        .ok()?;
    Some(Box::new(VulkanBackend { shared, copier }))
}

struct VulkanBackend {
    shared: Arc<SharedVulkan>,
    copier: Copier,
}

impl Backend for VulkanBackend {
    fn name(&self) -> &'static str {
        "vulkan"
    }

    fn decodes(&self, codec: Codec) -> bool {
        self.shared.queues.decodes(codec)
    }

    fn hardware(&self) -> Result<Option<Hardware>, DecodeError> {
        Ok(Some(Hardware {
            device_type: ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN,
            device: hwcontext::create(&self.shared)?,
            frames: Some(hwcontext::init_frames),
        }))
    }

    fn picture(&mut self, frame: Frame) -> Result<Picture, DecodeError> {
        let visible = visible_picture(&frame)?;
        let color_space = frame.color_space();
        let planes = self.copier.copy(frame, visible)?;
        Ok(Picture::Gpu(GpuPicture {
            planes,
            size: visible.size(),
            color_space,
        }))
    }
}

/// A decoded picture in the set of images the decoder copied it into; dropping it gives the
/// set back to the decoder.
pub(crate) struct GpuPicture {
    planes: PlaneSet,
    size: FrameSize,
    color_space: ColorSpace,
}

impl GpuPicture {
    pub(crate) fn size(&self) -> FrameSize {
        self.size
    }

    pub(crate) fn color_space(&self) -> ColorSpace {
        self.color_space
    }

    /// Returns the bind group the renderer samples the picture through, which `bind` makes
    /// from the picture's textures the first time the renderer meets its set of images.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::Gpu`] when `device` is not the Vulkan device the picture was
    /// decoded on.
    pub(crate) fn bind_group(
        &mut self,
        device: &wgpu::Device,
        bind: impl FnOnce(&PlaneTextures) -> wgpu::BindGroup,
    ) -> Result<wgpu::BindGroup, DecodeError> {
        self.planes.bind_group(device, bind)
    }
}

/// Returns the visible part of the picture in `frame` after checking that it is a Vulkan
/// frame with its `AVVkFrame`, whose picture lies within the frames of its pool; the decoder
/// accepted only single-image NV12 pools.
fn visible_picture(frame: &Frame) -> Result<Visible, DecodeError> {
    let raw = frame.get();
    if raw.format != ffi::AVPixelFormat::AV_PIX_FMT_VULKAN as c_int {
        return Err(DecodeError::PixelFormat(raw.format));
    }
    let (Ok(width), Ok(height)) = (u32::try_from(raw.width), u32::try_from(raw.height)) else {
        return Err(DecodeError::PictureLayout);
    };
    // SAFETY: the frame's reference keeps its frames context alive, and nothing writes the
    // fields read here once the context is initialized.
    let frames = unsafe { frames_context(raw)?.as_ref() };
    let (Ok(pool_width), Ok(pool_height)) =
        (u32::try_from(frames.width), u32::try_from(frames.height))
    else {
        return Err(DecodeError::PictureLayout);
    };
    // The visible part lies within the frame's width and height, and so within the pool's.
    if width > pool_width || height > pool_height {
        return Err(DecodeError::PictureLayout);
    }
    if raw.data.first().is_none_or(|data| data.is_null()) {
        return Err(DecodeError::Gpu {
            step: "vulkan_frame",
            message: "the decoded frame has no AVVkFrame".into(),
        });
    }
    Visible::of(raw)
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
