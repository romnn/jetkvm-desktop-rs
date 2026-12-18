//! Shared Vulkan device setup and zero-copy GPU frame transfer for Linux video decoding.
//!
//! Creates the `wgpu` Vulkan device with Vulkan Video decode extensions and a dedicated
//! video decode queue family, wraps it as an FFmpeg `AV_HWDEVICE_TYPE_VULKAN` device
//! context, and copies each decoded `AVVkFrame` directly in VRAM into pooled `wgpu`
//! textures without touching host memory.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ash::vk::{self, Handle as _};
use ffmpeg_sys_next as ffi;
use parking_lot::Mutex;
use wgpu::hal;

use crate::decode::GraphicsDevice;
use crate::frame::{Codec, ColorMatrix, ColorSpace, FrameSize};

use super::{DecodeError, check};

/// Timeout for waiting on one GPU decode + VRAM copy fence (5 seconds).
const FENCE_TIMEOUT_NS: u64 = 5_000_000_000;

/// Maximum free pooled GPU frame slots retained per resolution.
const MAX_POOLED_SLOTS: usize = 6;

const VK_KHR_VIDEO_QUEUE: &CStr = c"VK_KHR_video_queue";
const VK_KHR_VIDEO_DECODE_QUEUE: &CStr = c"VK_KHR_video_decode_queue";
const VK_KHR_VIDEO_DECODE_H264: &CStr = c"VK_KHR_video_decode_h264";
const VK_KHR_VIDEO_DECODE_H265: &CStr = c"VK_KHR_video_decode_h265";
const VK_KHR_VIDEO_MAINTENANCE1: &CStr = c"VK_KHR_video_maintenance1";

/// Handle to a Vulkan device shared between `wgpu` and FFmpeg.
///
/// Cloning is cheap and keeps the underlying `wgpu::Device` alive for as long as any
/// decoder or decoded frame needs it.
#[derive(Clone, Default)]
pub struct VideoContext {
    pub(super) shared: Option<Arc<SharedVulkan>>,
}

impl std::fmt::Debug for VideoContext {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VideoContext")
            .field("vulkan_video", &self.shared.is_some())
            .finish()
    }
}

/// Creates a `wgpu` device, enabling Vulkan Video decode extensions and queue families
/// when the adapter supports them so decoded frames stay in GPU memory.
///
/// Falls back to a standard `wgpu` device (using CUDA/VAAPI host readback) when Vulkan
/// Video decode is unavailable.
///
/// # Errors
///
/// Returns [`wgpu::RequestDeviceError`] when the adapter cannot open a device.
pub async fn request_device(
    adapter: &wgpu::Adapter,
) -> Result<GraphicsDevice, wgpu::RequestDeviceError> {
    if let Some(graphics) = try_open_shared_vulkan(adapter) {
        return Ok(graphics);
    }
    let (device, queue) = adapter
        .request_device(&wgpu::DeviceDescriptor {
            label: Some("jetkvm"),
            ..wgpu::DeviceDescriptor::default()
        })
        .await?;
    Ok(GraphicsDevice {
        device,
        queue,
        video: VideoContext::default(),
    })
}

/// Queue families and capabilities discovered on a Vulkan physical device.
struct VulkanVideoCaps {
    decode_family: u32,
    decode_video_caps: vk::VideoCodecOperationFlagsKHR,
    supports_h264: bool,
    supports_h265: bool,
    copy_family: u32,
    copy_queue_index: u32,
    copy_is_graphics: bool,
    graphics_queues_needed: usize,
    transfer_family: Option<u32>,
    compute_family: Option<u32>,
    extra_extensions: Vec<&'static CStr>,
    has_video_maintenance1: bool,
    has_sampler_ycbcr: bool,
}

/// Inspects `hal_adapter` for Vulkan 1.3 + Vulkan Video decode + a non-wgpu copy queue.
fn probe_vulkan_video(hal_adapter: &hal::vulkan::Adapter) -> Option<VulkanVideoCaps> {
    let shared_inst = hal_adapter.shared_instance();
    if shared_inst.instance_api_version() < vk::API_VERSION_1_3 {
        tracing::debug!("vulkan instance below 1.3; skipping vulkan video");
        return None;
    }
    let raw_inst = shared_inst.raw_instance();
    let phys_dev = hal_adapter.raw_physical_device();

    // SAFETY: `raw_inst` and `phys_dev` are valid Vulkan handles owned by `hal_adapter`.
    let props = unsafe { raw_inst.get_physical_device_properties(phys_dev) };
    if props.api_version < vk::API_VERSION_1_3 {
        tracing::debug!("vulkan physical device below 1.3; skipping vulkan video");
        return None;
    }

    // Enumerate supported device extensions.
    // SAFETY: `raw_inst` and `phys_dev` are valid.
    let ext_props = unsafe { raw_inst.enumerate_device_extension_properties(phys_dev) }.ok()?;
    let has_ext = |wanted: &CStr| {
        ext_props.iter().any(|prop| {
            // SAFETY: Vulkan guarantees `extension_name` is a NUL-terminated C string.
            let name = unsafe { CStr::from_ptr(prop.extension_name.as_ptr()) };
            name == wanted
        })
    };

    if !has_ext(VK_KHR_VIDEO_QUEUE) || !has_ext(VK_KHR_VIDEO_DECODE_QUEUE) {
        tracing::debug!("vulkan video decode extensions absent");
        return None;
    }
    let supports_h265 = has_ext(VK_KHR_VIDEO_DECODE_H265);
    let supports_h264 = has_ext(VK_KHR_VIDEO_DECODE_H264);
    if !supports_h265 && !supports_h264 {
        tracing::debug!("no vulkan h264/h265 decode extension");
        return None;
    }

    // Query required features (synchronization2, timelineSemaphore, samplerYcbcrConversion,
    // and optional videoMaintenance1).
    let mut sync2_feat = vk::PhysicalDeviceSynchronization2Features::default();
    let mut timeline_feat = vk::PhysicalDeviceTimelineSemaphoreFeatures::default();
    let mut ycbcr_feat = vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default();
    let mut maint1_feat = vk::PhysicalDeviceVideoMaintenance1FeaturesKHR::default();
    let has_maint1_ext = has_ext(VK_KHR_VIDEO_MAINTENANCE1);
    {
        let mut features2 = vk::PhysicalDeviceFeatures2::default()
            .push_next(&mut sync2_feat)
            .push_next(&mut timeline_feat)
            .push_next(&mut ycbcr_feat);
        if has_maint1_ext {
            features2 = features2.push_next(&mut maint1_feat);
        }
        // SAFETY: `raw_inst` and `phys_dev` are valid and `features2` points to stack locals.
        unsafe { raw_inst.get_physical_device_features2(phys_dev, &mut features2) };
    }
    if sync2_feat.synchronization2 == vk::FALSE || timeline_feat.timeline_semaphore == vk::FALSE {
        tracing::debug!("vulkan synchronization2 or timelineSemaphore unsupported");
        return None;
    }
    let has_video_maintenance1 = has_maint1_ext && maint1_feat.video_maintenance1 == vk::TRUE;
    let has_sampler_ycbcr = ycbcr_feat.sampler_ycbcr_conversion == vk::TRUE;

    // Query queue families including video codec operations.
    let queues = probe_queue_families(raw_inst, phys_dev)?;

    let mut extra_extensions = vec![VK_KHR_VIDEO_QUEUE, VK_KHR_VIDEO_DECODE_QUEUE];
    if supports_h265 {
        extra_extensions.push(VK_KHR_VIDEO_DECODE_H265);
    }
    if supports_h264 {
        extra_extensions.push(VK_KHR_VIDEO_DECODE_H264);
    }
    if has_video_maintenance1 {
        extra_extensions.push(VK_KHR_VIDEO_MAINTENANCE1);
    }

    Some(VulkanVideoCaps {
        decode_family: queues.decode_family,
        decode_video_caps: queues.decode_video_caps,
        supports_h264: supports_h264
            && queues
                .decode_video_caps
                .contains(vk::VideoCodecOperationFlagsKHR::DECODE_H264),
        supports_h265: supports_h265
            && queues
                .decode_video_caps
                .contains(vk::VideoCodecOperationFlagsKHR::DECODE_H265),
        copy_family: queues.copy_family,
        copy_queue_index: queues.copy_queue_index,
        copy_is_graphics: queues.copy_is_graphics,
        graphics_queues_needed: queues.graphics_queues_needed,
        transfer_family: queues.transfer_family,
        compute_family: queues.compute_family,
        extra_extensions,
        has_video_maintenance1,
        has_sampler_ycbcr,
    })
}

struct ProbedQueues {
    decode_family: u32,
    decode_video_caps: vk::VideoCodecOperationFlagsKHR,
    copy_family: u32,
    copy_queue_index: u32,
    copy_is_graphics: bool,
    graphics_queues_needed: usize,
    transfer_family: Option<u32>,
    compute_family: Option<u32>,
}

fn probe_queue_families(
    raw_inst: &ash::Instance,
    phys_dev: vk::PhysicalDevice,
) -> Option<ProbedQueues> {
    // SAFETY: `raw_inst` and `phys_dev` are valid.
    let qf_count = unsafe { raw_inst.get_physical_device_queue_family_properties2_len(phys_dev) };
    if qf_count == 0 {
        return None;
    }
    let mut video_props = vec![vk::QueueFamilyVideoPropertiesKHR::default(); qf_count];
    let qf_list: Vec<vk::QueueFamilyProperties> = {
        let mut qf_props: Vec<vk::QueueFamilyProperties2<'_>> = video_props
            .iter_mut()
            .map(|vp| vk::QueueFamilyProperties2::default().push_next(vp))
            .collect();
        // SAFETY: `qf_props` matches the queried length and borrows `video_props` for this call.
        unsafe { raw_inst.get_physical_device_queue_family_properties2(phys_dev, &mut qf_props) };
        qf_props
            .into_iter()
            .map(|qf| qf.queue_family_properties)
            .collect()
    };

    let family0 = *qf_list.first()?;
    if !family0.queue_flags.contains(vk::QueueFlags::GRAPHICS) {
        return None;
    }

    let mut decode_family = None;
    let mut decode_video_caps = vk::VideoCodecOperationFlagsKHR::empty();
    let mut transfer_family = None;
    let mut compute_family = None;
    for (idx, (qf, vp)) in qf_list.iter().zip(&video_props).enumerate() {
        let Ok(family_idx) = u32::try_from(idx) else {
            break;
        };
        let flags = qf.queue_flags;
        if flags.contains(vk::QueueFlags::VIDEO_DECODE_KHR) {
            let ops = vp.video_codec_operations;
            let has_needed = ops.contains(vk::VideoCodecOperationFlagsKHR::DECODE_H265)
                || ops.contains(vk::VideoCodecOperationFlagsKHR::DECODE_H264);
            if has_needed && decode_family.is_none() {
                decode_family = Some(family_idx);
                decode_video_caps = ops;
            }
        }
        if family_idx != 0
            && flags.contains(vk::QueueFlags::TRANSFER)
            && !flags.contains(vk::QueueFlags::GRAPHICS)
            && !flags.contains(vk::QueueFlags::COMPUTE)
            && transfer_family.is_none()
        {
            transfer_family = Some(family_idx);
        }
        if family_idx != 0
            && flags.contains(vk::QueueFlags::COMPUTE)
            && !flags.contains(vk::QueueFlags::GRAPHICS)
            && compute_family.is_none()
        {
            compute_family = Some(family_idx);
        }
    }
    let decode_family = decode_family?;

    // Choose a copy queue that never collides with wgpu's `(family 0, index 0)` queue.
    // Prefer a second queue in graphics family 0; otherwise use a dedicated compute family.
    let (copy_family, copy_queue_index, copy_is_graphics, graphics_queues_needed) =
        if family0.queue_count >= 2 {
            (0, 1, true, 2)
        } else if let Some(comp) = compute_family {
            (comp, 0, false, 1)
        } else {
            tracing::debug!("no spare graphics or compute queue for zero-copy transfer");
            return None;
        };

    Some(ProbedQueues {
        decode_family,
        decode_video_caps,
        copy_family,
        copy_queue_index,
        copy_is_graphics,
        graphics_queues_needed,
        transfer_family,
        compute_family,
    })
}

fn append_video_extensions_and_queues(
    caps: &VulkanVideoCaps,
    extensions: &mut Vec<&'static CStr>,
    queue_create_infos: &mut Vec<vk::DeviceQueueCreateInfo<'_>>,
) {
    for &ext in &caps.extra_extensions {
        if !extensions.contains(&ext) {
            extensions.push(ext);
        }
    }
    if caps.graphics_queues_needed == 2
        && let Some(first_queue) = queue_create_infos.first_mut()
    {
        *first_queue = vk::DeviceQueueCreateInfo::default()
            .queue_family_index(0)
            .queue_priorities(&[1.0_f32, 1.0_f32]);
    }
    queue_create_infos.push(
        vk::DeviceQueueCreateInfo::default()
            .queue_family_index(caps.decode_family)
            .queue_priorities(&[1.0_f32]),
    );
    if let Some(tx) = caps.transfer_family
        && tx != caps.decode_family
    {
        queue_create_infos.push(
            vk::DeviceQueueCreateInfo::default()
                .queue_family_index(tx)
                .queue_priorities(&[1.0_f32]),
        );
    }
    if let Some(comp) = caps.compute_family
        && comp != caps.decode_family
        && Some(comp) != caps.transfer_family
    {
        queue_create_infos.push(
            vk::DeviceQueueCreateInfo::default()
                .queue_family_index(comp)
                .queue_priorities(&[1.0_f32]),
        );
    }
}

/// Opens a `wgpu` device on `adapter` with Vulkan Video extensions and queues enabled.
fn try_open_shared_vulkan(adapter: &wgpu::Adapter) -> Option<GraphicsDevice> {
    // SAFETY: we inspect the underlying Vulkan adapter without destroying or mutating it.
    let hal_adapter = unsafe { adapter.as_hal::<hal::api::Vulkan>() }?;
    let caps = probe_vulkan_video(&hal_adapter)?;

    let features = wgpu::Features::empty();
    let limits = wgpu::Limits::default();
    let memory_hints = wgpu::MemoryHints::default();

    // Feature structs live on the stack across `open_with_callback` so `p_next` stays valid.
    let mut sync2 = vk::PhysicalDeviceSynchronization2Features::default().synchronization2(true);
    let mut ycbcr = vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default()
        .sampler_ycbcr_conversion(caps.has_sampler_ycbcr);
    let mut video_maint1 = vk::PhysicalDeviceVideoMaintenance1FeaturesKHR::default()
        .video_maintenance1(caps.has_video_maintenance1);

    // SAFETY: every extension and feature enabled here was verified supported by
    // `probe_vulkan_video`, and we never remove features or extensions `wgpu-hal` requires.
    let open_device = unsafe {
        hal_adapter.open_with_callback(
            features,
            &limits,
            &memory_hints,
            Some(Box::new(|args| {
                append_video_extensions_and_queues(&caps, args.extensions, args.queue_create_infos);
                *args.create_info = args.create_info.push_next(&mut sync2);
                if caps.has_sampler_ycbcr {
                    *args.create_info = args.create_info.push_next(&mut ycbcr);
                }
                if caps.has_video_maintenance1 {
                    *args.create_info = args.create_info.push_next(&mut video_maint1);
                }
            })),
        )
    }
    .inspect_err(|err| tracing::warn!(%err, "shared vulkan device creation failed; falling back"))
    .ok()?;

    let inst_extensions = hal_adapter.shared_instance().extensions().to_vec();
    let dev_extensions = open_device.device.enabled_device_extensions().to_vec();

    // Drop the adapter HAL guard before calling `create_device_from_hal`.
    let desc = wgpu::DeviceDescriptor {
        label: Some("jetkvm"),
        required_features: features,
        required_limits: limits,
        memory_hints,
        ..wgpu::DeviceDescriptor::default()
    };
    // SAFETY: `open_device` was just created from `adapter` with matching `features` and `limits`.
    let (device, queue) = unsafe { adapter.create_device_from_hal(open_device, &desc) }
        .inspect_err(|err| tracing::warn!(%err, "wrapping vulkan device in wgpu failed"))
        .ok()?;

    tracing::info!(
        decode_family = caps.decode_family,
        copy_family = caps.copy_family,
        copy_queue_index = caps.copy_queue_index,
        h265 = caps.supports_h265,
        h264 = caps.supports_h264,
        "shared vulkan video device ready"
    );

    let shared = Arc::new(SharedVulkan {
        device: device.clone(),
        copy_family: caps.copy_family,
        copy_queue_index: caps.copy_queue_index,
        copy_is_graphics: caps.copy_is_graphics,
        decode_family: caps.decode_family,
        decode_video_caps: caps.decode_video_caps,
        transfer_family: caps.transfer_family,
        compute_family: caps.compute_family,
        supports_h264: caps.supports_h264,
        supports_h265: caps.supports_h265,
        has_video_maintenance1: caps.has_video_maintenance1,
        has_sampler_ycbcr: caps.has_sampler_ycbcr,
        inst_extensions,
        dev_extensions,
        pool: Mutex::new(SlotPool::default()),
        next_slot_id: AtomicU64::new(1),
    });

    Some(GraphicsDevice {
        device,
        queue,
        video: VideoContext {
            shared: Some(shared),
        },
    })
}

/// Shared Vulkan device metadata and GPU texture slot pool.
pub(super) struct SharedVulkan {
    /// Cloned `wgpu::Device` keeping the `VkDevice` alive for as long as any FFmpeg context
    /// or pooled GPU frame exists.
    device: wgpu::Device,
    copy_family: u32,
    copy_queue_index: u32,
    copy_is_graphics: bool,
    decode_family: u32,
    decode_video_caps: vk::VideoCodecOperationFlagsKHR,
    transfer_family: Option<u32>,
    compute_family: Option<u32>,
    supports_h264: bool,
    supports_h265: bool,
    has_video_maintenance1: bool,
    has_sampler_ycbcr: bool,
    inst_extensions: Vec<&'static CStr>,
    dev_extensions: Vec<&'static CStr>,
    pool: Mutex<SlotPool>,
    next_slot_id: AtomicU64,
}

#[derive(Default)]
struct SlotPool {
    size: Option<FrameSize>,
    free: Vec<GpuSlot>,
}

/// One pooled pair of GPU-resident NV12 textures (`R8Unorm` luma + `Rg8Unorm` chroma).
struct GpuSlot {
    id: u64,
    size: FrameSize,
    luma: wgpu::Texture,
    chroma: wgpu::Texture,
    raw_luma: vk::Image,
    raw_chroma: vk::Image,
    initialized: AtomicBool,
}

/// A zero-copy decoded picture residing in GPU VRAM.
///
/// Dropping it returns the texture pair to [`SharedVulkan`]'s pool for reuse.
pub(super) struct GpuFrame {
    shared: Arc<SharedVulkan>,
    slot: Option<GpuSlot>,
    size: FrameSize,
    color_space: ColorSpace,
}

impl GpuFrame {
    pub(super) fn size(&self) -> FrameSize {
        self.size
    }

    pub(super) fn color_space(&self) -> ColorSpace {
        self.color_space
    }

    pub(super) fn textures(&self) -> Option<crate::frame::GpuTextures<'_>> {
        self.slot.as_ref().map(|slot| crate::frame::GpuTextures {
            id: slot.id,
            luma: &slot.luma,
            chroma: &slot.chroma,
        })
    }
}

impl Drop for GpuFrame {
    fn drop(&mut self) {
        if let Some(slot) = self.slot.take() {
            let mut pool = self.shared.pool.lock();
            if pool.size == Some(slot.size) && pool.free.len() < MAX_POOLED_SLOTS {
                pool.free.push(slot);
            }
        }
    }
}

impl SharedVulkan {
    pub(super) fn supports(&self, codec: Codec) -> bool {
        match codec {
            Codec::H264 => self.supports_h264,
            Codec::H265 => self.supports_h265,
        }
    }

    /// Acquires a free GPU texture slot for `size`, allocating one if the pool is empty.
    fn acquire_slot(&self, size: FrameSize) -> Result<GpuSlot, DecodeError> {
        {
            let mut pool = self.pool.lock();
            if pool.size != Some(size) {
                pool.free.clear();
                pool.size = Some(size);
            }
            if let Some(slot) = pool.free.pop() {
                return Ok(slot);
            }
        }
        self.allocate_slot(size)
    }

    fn allocate_slot(&self, size: FrameSize) -> Result<GpuSlot, DecodeError> {
        let max_dim = self.device.limits().max_texture_dimension_2d;
        if size.width == 0 || size.height == 0 || size.width > max_dim || size.height > max_dim {
            return Err(DecodeError::PixelFormat(
                ffi::AVPixelFormat::AV_PIX_FMT_VULKAN as i32,
            ));
        }
        let chroma_width = size.width.div_ceil(2);
        let chroma_height = size.height.div_ceil(2);

        let (luma, raw_luma) = self.create_plane_texture(
            "vk-luma",
            size.width,
            size.height,
            wgpu::TextureFormat::R8Unorm,
        )?;
        let (chroma, raw_chroma) = self.create_plane_texture(
            "vk-chroma",
            chroma_width,
            chroma_height,
            wgpu::TextureFormat::Rg8Unorm,
        )?;
        let id = self.next_slot_id.fetch_add(1, Ordering::Relaxed);
        Ok(GpuSlot {
            id,
            size,
            luma,
            chroma,
            raw_luma,
            raw_chroma,
            initialized: AtomicBool::new(false),
        })
    }

    /// Allocates a device-local Vulkan image and wraps it in a `wgpu::Texture` whose
    /// tracked initial state is `RESOURCE` (`SHADER_READ_ONLY_OPTIMAL`).
    ///
    /// Ownership of both the `VkImage` and its `VkDeviceMemory` moves into `wgpu-hal`
    /// (`TextureMemory::Dedicated`, `drop_callback: None`), so `wgpu-hal` destroys both
    /// safely once GPU work finishes.
    fn create_plane_texture(
        &self,
        label: &'static str,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> Result<(wgpu::Texture, vk::Image), DecodeError> {
        let vk_format = match format {
            wgpu::TextureFormat::R8Unorm => vk::Format::R8_UNORM,
            wgpu::TextureFormat::Rg8Unorm => vk::Format::R8G8_UNORM,
            _ => {
                return Err(DecodeError::PixelFormat(
                    ffi::AVPixelFormat::AV_PIX_FMT_VULKAN as i32,
                ));
            }
        };
        let queue_families = [0_u32, self.copy_family];
        let mut image_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk_format)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        if self.copy_family == 0 {
            image_info = image_info.sharing_mode(vk::SharingMode::EXCLUSIVE);
        } else {
            image_info = image_info
                .sharing_mode(vk::SharingMode::CONCURRENT)
                .queue_family_indices(&queue_families);
        }

        let (raw_image, hal_texture) = {
            // SAFETY: we borrow the Vulkan HAL device temporarily to create and wrap an image.
            let hal_device =
                unsafe { self.device.as_hal::<hal::api::Vulkan>() }.ok_or_else(|| {
                    DecodeError::Ffmpeg {
                        step: "vulkan_device",
                        message: "wgpu device is not backed by vulkan".into(),
                    }
                })?;
            let (raw_image, memory) = allocate_vk_image(&hal_device, &image_info)?;

            let hal_desc = hal::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUses::RESOURCE | wgpu::TextureUses::COPY_DST,
                memory_flags: hal::MemoryFlags::empty(),
                view_formats: Vec::new(),
            };
            // SAFETY: `raw_image` and `memory` were created on `hal_device` matching `hal_desc`,
            // and `drop_callback: None` + `Dedicated(memory)` transfers ownership to `wgpu-hal`.
            let hal_texture = unsafe {
                hal_device.texture_from_raw(
                    raw_image,
                    &hal_desc,
                    None,
                    hal::vulkan::TextureMemory::Dedicated(memory),
                )
            };
            (raw_image, hal_texture)
        };

        let wgpu_desc = wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        };
        // SAFETY: `hal_texture` belongs to `self.device`, matches `wgpu_desc`, and our copy
        // command buffer transitions it to `SHADER_READ_ONLY_OPTIMAL` (`RESOURCE`) before
        // `wgpu` ever samples it.
        let texture = unsafe {
            self.device.create_texture_from_hal::<hal::api::Vulkan>(
                hal_texture,
                &wgpu_desc,
                wgpu::TextureUses::RESOURCE,
            )
        };
        Ok((texture, raw_image))
    }
}

fn allocate_vk_image(
    hal_device: &hal::vulkan::Device,
    image_info: &vk::ImageCreateInfo<'_>,
) -> Result<(vk::Image, vk::DeviceMemory), DecodeError> {
    let raw_device = hal_device.raw_device();
    let raw_inst = hal_device.shared_instance().raw_instance();
    let phys_dev = hal_device.raw_physical_device();

    // SAFETY: `raw_device` is valid and `image_info` describes a valid 2D image.
    let raw_image = unsafe { raw_device.create_image(image_info, None) }.map_err(|err| {
        DecodeError::Ffmpeg {
            step: "vkCreateImage",
            message: err.to_string(),
        }
    })?;
    // SAFETY: `raw_image` was just created on `raw_device`.
    let reqs = unsafe { raw_device.get_image_memory_requirements(raw_image) };
    // SAFETY: `raw_inst` and `phys_dev` are valid.
    let mem_props = unsafe { raw_inst.get_physical_device_memory_properties(phys_dev) };
    let Some(memory_type_index) = find_device_local_memory(&mem_props, reqs.memory_type_bits)
    else {
        // SAFETY: clean up `raw_image` on allocation failure.
        unsafe { raw_device.destroy_image(raw_image, None) };
        return Err(DecodeError::Ffmpeg {
            step: "vkAllocateMemory",
            message: "no device-local memory type for video plane".into(),
        });
    };
    let alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(reqs.size)
        .memory_type_index(memory_type_index);
    // SAFETY: `alloc_info` uses valid size and memory type from `get_image_memory_requirements`.
    let memory = match unsafe { raw_device.allocate_memory(&alloc_info, None) } {
        Ok(memory) => memory,
        Err(err) => {
            // SAFETY: clean up `raw_image` on allocation failure.
            unsafe { raw_device.destroy_image(raw_image, None) };
            return Err(DecodeError::Ffmpeg {
                step: "vkAllocateMemory",
                message: err.to_string(),
            });
        }
    };
    // SAFETY: `memory` satisfies `raw_image`'s requirements and is not yet bound.
    if let Err(err) = unsafe { raw_device.bind_image_memory(raw_image, memory, 0) } {
        // SAFETY: clean up both handles on bind failure.
        unsafe {
            raw_device.destroy_image(raw_image, None);
            raw_device.free_memory(memory, None);
        }
        return Err(DecodeError::Ffmpeg {
            step: "vkBindImageMemory",
            message: err.to_string(),
        });
    }
    Ok((raw_image, memory))
}

/// Owned data kept alive inside `AVHWDeviceContext::user_opaque` until FFmpeg frees it.
struct FfmpegVulkanUserData {
    /// Keeps the `wgpu::Device` (and thus `VkDevice`) alive until FFmpeg finishes teardown.
    #[expect(
        dead_code,
        reason = "held for its Drop impl so VkDevice outlives FFmpeg's AVHWDeviceContext"
    )]
    device: wgpu::Device,
    inst_ext_ptrs: Vec<*const c_char>,
    dev_ext_ptrs: Vec<*const c_char>,
    sync2: vk::PhysicalDeviceSynchronization2Features<'static>,
    timeline: vk::PhysicalDeviceTimelineSemaphoreFeatures<'static>,
    ycbcr: vk::PhysicalDeviceSamplerYcbcrConversionFeatures<'static>,
    video_maint1: vk::PhysicalDeviceVideoMaintenance1FeaturesKHR<'static>,
}

/// Builds the heap-allocated FFmpeg user data and wires its `pNext` feature chain.
fn build_ffmpeg_user_data(
    shared: &Arc<SharedVulkan>,
) -> (
    Box<FfmpegVulkanUserData>,
    *mut vk::PhysicalDeviceSynchronization2Features<'static>,
) {
    let mut user_data = Box::new(FfmpegVulkanUserData {
        device: shared.device.clone(),
        inst_ext_ptrs: shared
            .inst_extensions
            .iter()
            .map(|ext| ext.as_ptr())
            .collect(),
        dev_ext_ptrs: shared
            .dev_extensions
            .iter()
            .map(|ext| ext.as_ptr())
            .collect(),
        sync2: vk::PhysicalDeviceSynchronization2Features::default().synchronization2(true),
        timeline: vk::PhysicalDeviceTimelineSemaphoreFeatures::default().timeline_semaphore(true),
        ycbcr: vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default()
            .sampler_ycbcr_conversion(shared.has_sampler_ycbcr),
        video_maint1: vk::PhysicalDeviceVideoMaintenance1FeaturesKHR::default()
            .video_maintenance1(shared.has_video_maintenance1),
    });

    // Build the pNext chain inside the heap-allocated `user_data` so its addresses stay
    // stable for the entire lifetime of `AVHWDeviceContext`.
    let p_sync2: *mut vk::PhysicalDeviceSynchronization2Features<'static> =
        &raw mut user_data.sync2;
    let p_timeline: *mut vk::PhysicalDeviceTimelineSemaphoreFeatures<'static> =
        &raw mut user_data.timeline;
    let p_ycbcr: *mut vk::PhysicalDeviceSamplerYcbcrConversionFeatures<'static> =
        &raw mut user_data.ycbcr;
    let p_maint1: *mut vk::PhysicalDeviceVideoMaintenance1FeaturesKHR<'static> =
        &raw mut user_data.video_maint1;

    // SAFETY: pointers all reference disjoint fields of the heap-allocated `user_data`.
    unsafe {
        (*p_sync2).p_next = p_timeline.cast();
        if shared.has_sampler_ycbcr {
            (*p_timeline).p_next = p_ycbcr.cast();
            if shared.has_video_maintenance1 {
                (*p_ycbcr).p_next = p_maint1.cast();
            }
        } else if shared.has_video_maintenance1 {
            (*p_timeline).p_next = p_maint1.cast();
        }
    }

    (user_data, p_sync2)
}

/// Creates and initializes an FFmpeg `AV_HWDEVICE_TYPE_VULKAN` context backed by `shared`.
pub(super) fn create_ffmpeg_device_ctx(
    shared: &Arc<SharedVulkan>,
) -> Result<*mut ffi::AVBufferRef, DecodeError> {
    // SAFETY: `av_hwdevice_ctx_alloc` returns a newly allocated `AVBufferRef` or null.
    let device_ref =
        unsafe { ffi::av_hwdevice_ctx_alloc(ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN) };
    if device_ref.is_null() {
        return Err(DecodeError::Ffmpeg {
            step: "av_hwdevice_ctx_alloc",
            message: "out of memory".into(),
        });
    }

    let setup = (|| -> Result<(), DecodeError> {
        // SAFETY: we borrow `shared.device`'s Vulkan handles only to copy raw handles.
        let hal_device =
            unsafe { shared.device.as_hal::<hal::api::Vulkan>() }.ok_or_else(|| {
                DecodeError::Ffmpeg {
                    step: "av_hwdevice_ctx_init",
                    message: "wgpu device is not backed by vulkan".into(),
                }
            })?;
        let shared_inst = hal_device.shared_instance();
        let (user_data, p_sync2) = build_ffmpeg_user_data(shared);

        let inst_ext_ptr = user_data.inst_ext_ptrs.as_ptr();
        let inst_ext_len = c_int::try_from(user_data.inst_ext_ptrs.len()).unwrap_or(0);
        let dev_ext_ptr = user_data.dev_ext_ptrs.as_ptr();
        let dev_ext_len = c_int::try_from(user_data.dev_ext_ptrs.len()).unwrap_or(0);

        let get_proc_addr_fn = shared_inst.entry().static_fn().get_instance_proc_addr;
        // SAFETY: `PFN_vkGetInstanceProcAddr` in `ash` and `ffmpeg_sys_next` share the exact
        // same C function pointer ABI (`PFN_vkVoidFunction (*)(VkInstance, const char *)`).
        let get_proc_addr: ffi::PFN_vkGetInstanceProcAddr =
            unsafe { std::mem::transmute(get_proc_addr_fn) };

        let raw_inst = shared_inst.raw_instance().handle().as_raw();
        let raw_phys = hal_device.raw_physical_device().as_raw();
        let raw_dev = hal_device.raw_device().handle().as_raw();

        // Populate `AVHWDeviceContext` and `AVVulkanDeviceContext`.
        // SAFETY: `device_ref` was freshly allocated by `av_hwdevice_ctx_alloc` for Vulkan,
        // so `data` points to an aligned `AVHWDeviceContext` and `hwctx` to `AVVulkanDeviceContext`.
        unsafe {
            #[expect(
                clippy::cast_ptr_alignment,
                reason = "FFmpeg allocates AVHWDeviceContext via av_malloc with max alignment"
            )]
            let hw_dev_ctx = (*device_ref).data.cast::<ffi::AVHWDeviceContext>();
            let vk_ctx = (*hw_dev_ctx).hwctx.cast::<ffi::AVVulkanDeviceContext>();

            (*vk_ctx).alloc = ptr::null();
            (*vk_ctx).get_proc_addr = get_proc_addr;
            (*vk_ctx).inst = usize::try_from(raw_inst).unwrap_or(0) as ffi::VkInstance;
            (*vk_ctx).phys_dev = usize::try_from(raw_phys).unwrap_or(0) as ffi::VkPhysicalDevice;
            (*vk_ctx).act_dev = usize::try_from(raw_dev).unwrap_or(0) as ffi::VkDevice;

            // Zero-initialize `device_features` and point `pNext` at our Vulkan 1.2/1.3/video chain.
            let mut features2: ffi::VkPhysicalDeviceFeatures2 = std::mem::zeroed();
            features2.sType = vk::StructureType::PHYSICAL_DEVICE_FEATURES_2.as_raw();
            features2.pNext = p_sync2.cast();
            (*vk_ctx).device_features = features2;
            (*vk_ctx).enabled_inst_extensions = inst_ext_ptr;
            (*vk_ctx).nb_enabled_inst_extensions = inst_ext_len;
            (*vk_ctx).enabled_dev_extensions = dev_ext_ptr;
            (*vk_ctx).nb_enabled_dev_extensions = dev_ext_len;
            (*vk_ctx).lock_queue = None;
            (*vk_ctx).unlock_queue = None;

            populate_queue_families(shared, &mut *vk_ctx);

            // Attach `user_data` before `av_hwdevice_ctx_init` so `free` owns it on error too.
            (*hw_dev_ctx).user_opaque = Box::into_raw(user_data).cast::<c_void>();
            (*hw_dev_ctx).free = Some(free_user_data_cb);
        }

        // SAFETY: `device_ref` has been completely populated for `AV_HWDEVICE_TYPE_VULKAN`.
        check("av_hwdevice_ctx_init", unsafe {
            ffi::av_hwdevice_ctx_init(device_ref)
        })
    })();

    if let Err(err) = setup {
        // SAFETY: `device_ref` is non-null; `av_buffer_unref` also invokes `free_user_data_cb`.
        unsafe {
            let mut ptr_ref = device_ref;
            ffi::av_buffer_unref(&raw mut ptr_ref);
        }
        return Err(err);
    }
    Ok(device_ref)
}

fn populate_queue_families(shared: &SharedVulkan, vk_ctx: &mut ffi::AVVulkanDeviceContext) {
    let mut nb_qf = 0_usize;
    let mut push_qf = |idx: u32,
                       num: c_int,
                       flags: vk::QueueFlags,
                       video_caps: vk::VideoCodecOperationFlagsKHR| {
        if let Some(slot) = vk_ctx.qf.get_mut(nb_qf) {
            slot.idx = idx.cast_signed();
            slot.num = num;
            slot.flags = flags.as_raw();
            slot.video_caps = video_caps.as_raw().cast_signed();
            nb_qf += 1;
        }
    };

    push_qf(
        shared.decode_family,
        1,
        vk::QueueFlags::VIDEO_DECODE_KHR,
        shared.decode_video_caps,
    );
    if let Some(tx) = shared.transfer_family
        && tx != shared.decode_family
    {
        push_qf(
            tx,
            1,
            vk::QueueFlags::TRANSFER,
            vk::VideoCodecOperationFlagsKHR::empty(),
        );
    }
    if let Some(comp) = shared.compute_family
        && comp != shared.decode_family
        && Some(comp) != shared.transfer_family
    {
        push_qf(
            comp,
            1,
            vk::QueueFlags::COMPUTE | vk::QueueFlags::TRANSFER,
            vk::VideoCodecOperationFlagsKHR::empty(),
        );
    }
    // Include graphics family 0 so decoded images are created CONCURRENT with wgpu.
    let family0_flags = if shared.transfer_family.is_some() || shared.compute_family.is_some() {
        vk::QueueFlags::GRAPHICS
    } else {
        vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE | vk::QueueFlags::TRANSFER
    };
    push_qf(
        0,
        1,
        family0_flags,
        vk::VideoCodecOperationFlagsKHR::empty(),
    );
    vk_ctx.nb_qf = c_int::try_from(nb_qf).unwrap_or(0);

    // Populate the deprecated fixed queue fields to match `qf[]` (FFmpeg 8.0 still
    // validates `queue_family_tx_index` and `queue_family_comp_index`).
    let tx_idx = shared
        .transfer_family
        .or(shared.compute_family)
        .unwrap_or(0);
    let comp_idx = shared.compute_family.unwrap_or(0);
    vk_ctx.queue_family_index = 0;
    vk_ctx.nb_graphics_queues = 1;
    vk_ctx.queue_family_tx_index = tx_idx.cast_signed();
    vk_ctx.nb_tx_queues = 1;
    vk_ctx.queue_family_comp_index = comp_idx.cast_signed();
    vk_ctx.nb_comp_queues = 1;
    vk_ctx.queue_family_encode_index = -1;
    vk_ctx.nb_encode_queues = 0;
    vk_ctx.queue_family_decode_index = shared.decode_family.cast_signed();
    vk_ctx.nb_decode_queues = 1;
}

unsafe extern "C" fn free_user_data_cb(ctx: *mut ffi::AVHWDeviceContext) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: `user_opaque` was created by `Box::into_raw` in `create_ffmpeg_device_ctx` and
    // is freed at most once by FFmpeg when the hardware device context is destroyed.
    unsafe {
        let opaque = (*ctx).user_opaque;
        if !opaque.is_null() {
            (*ctx).user_opaque = ptr::null_mut();
            let _reclaimed = Box::from_raw(opaque.cast::<FfmpegVulkanUserData>());
        }
    }
}

/// Decoder-thread command pool, command buffer, and fence for GPU-to-GPU VRAM copies.
pub(super) struct VulkanCopier {
    shared: Arc<SharedVulkan>,
    queue: vk::Queue,
    cmd_pool: vk::CommandPool,
    cmd_buf: vk::CommandBuffer,
    fence: vk::Fence,
}

// SAFETY: `VulkanCopier` is exclusively owned by the decoder thread, and Vulkan command
// pools / command buffers / fences have no thread affinity when externally synchronized.
unsafe impl Send for VulkanCopier {}

impl VulkanCopier {
    pub(super) fn new(shared: Arc<SharedVulkan>) -> Result<Self, DecodeError> {
        let (queue, cmd_pool, cmd_buf, fence) = {
            // SAFETY: we borrow `shared.device`'s Vulkan handles to allocate our copy pool.
            let hal_device =
                unsafe { shared.device.as_hal::<hal::api::Vulkan>() }.ok_or_else(|| {
                    DecodeError::Ffmpeg {
                        step: "vulkan_copier",
                        message: "wgpu device is not backed by vulkan".into(),
                    }
                })?;
            let raw_device = hal_device.raw_device();
            // SAFETY: `(copy_family, copy_queue_index)` was requested during `vkCreateDevice`.
            let queue =
                unsafe { raw_device.get_device_queue(shared.copy_family, shared.copy_queue_index) };

            let pool_info = vk::CommandPoolCreateInfo::default()
                .queue_family_index(shared.copy_family)
                .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
            // SAFETY: `raw_device` and `pool_info` are valid.
            let cmd_pool =
                unsafe { raw_device.create_command_pool(&pool_info, None) }.map_err(|err| {
                    DecodeError::Ffmpeg {
                        step: "vkCreateCommandPool",
                        message: err.to_string(),
                    }
                })?;

            let alloc_info = vk::CommandBufferAllocateInfo::default()
                .command_pool(cmd_pool)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(1);
            // SAFETY: `cmd_pool` is valid and exclusively owned here.
            let Some(cmd_buf) = unsafe { raw_device.allocate_command_buffers(&alloc_info) }
                .ok()
                .and_then(|list| list.into_iter().next())
            else {
                // SAFETY: destroy `cmd_pool` before returning error.
                unsafe { raw_device.destroy_command_pool(cmd_pool, None) };
                return Err(DecodeError::Ffmpeg {
                    step: "vkAllocateCommandBuffers",
                    message: "failed to allocate copy command buffer".into(),
                });
            };

            let fence_info = vk::FenceCreateInfo::default();
            // SAFETY: `raw_device` is valid.
            let fence = match unsafe { raw_device.create_fence(&fence_info, None) } {
                Ok(fence) => fence,
                Err(err) => {
                    // SAFETY: destroy `cmd_pool` before returning error.
                    unsafe { raw_device.destroy_command_pool(cmd_pool, None) };
                    return Err(DecodeError::Ffmpeg {
                        step: "vkCreateFence",
                        message: err.to_string(),
                    });
                }
            };
            (queue, cmd_pool, cmd_buf, fence)
        };

        Ok(Self {
            shared,
            queue,
            cmd_pool,
            cmd_buf,
            fence,
        })
    }

    /// Copies the decoded `AV_PIX_FMT_VULKAN` picture in VRAM into a pooled [`GpuFrame`].
    ///
    /// Waits on FFmpeg's decode timeline semaphore on the GPU, copies the luma and chroma
    /// planes directly in VRAM, transitions the destination planes to
    /// `SHADER_READ_ONLY_OPTIMAL`, signals FFmpeg's timeline semaphore, and waits for the
    /// copy fence so the caller can immediately unreference the FFmpeg frame.
    pub(super) fn copy_frame(&mut self, av_frame: &ffi::AVFrame) -> Result<GpuFrame, DecodeError> {
        let ValidatedVkFrame {
            size,
            vkf_ptr,
            frames_ctx,
            frames_hwctx,
        } = validate_vulkan_frame(av_frame)?;

        let slot = self.shared.acquire_slot(size)?;
        let chroma_width = size.width.div_ceil(2);
        let chroma_height = size.height.div_ceil(2);
        let color_space = color_space_from(av_frame);

        // Lock the AVVkFrame for reading/updating its layout and timeline semaphore values.
        // SAFETY: `frames_ctx` and `vkf_ptr` are valid; `lock_frame`/`unlock_frame` come from
        // FFmpeg's `AVVulkanFramesContext`.
        let lock_fn = unsafe { (*frames_hwctx).lock_frame };
        let unlock_fn = unsafe { (*frames_hwctx).unlock_frame };
        if let Some(lock) = lock_fn {
            // SAFETY: balanced with `unlock_fn` below before returning.
            unsafe { lock(frames_ctx, vkf_ptr.as_ptr()) };
        }

        let copy_result = self.submit_copy_locked(
            vkf_ptr.as_ptr(),
            &slot,
            size.width,
            size.height,
            chroma_width,
            chroma_height,
        );

        if let Some(unlock) = unlock_fn {
            // SAFETY: balances the `lock_frame` call above.
            unsafe { unlock(frames_ctx, vkf_ptr.as_ptr()) };
        }

        copy_result?;

        // Wait on the copy fence so the VRAM copy has finished and `av_frame` can be
        // immediately returned to FFmpeg's DPB pool.
        {
            // SAFETY: `self.fence` was submitted above on `self.shared.device`.
            let hal_device = unsafe { self.shared.device.as_hal::<hal::api::Vulkan>() }
                .ok_or_else(|| DecodeError::Ffmpeg {
                    step: "vkWaitForFences",
                    message: "wgpu device is not backed by vulkan".into(),
                })?;
            // SAFETY: `self.fence` is valid and owned exclusively by `self`.
            unsafe {
                hal_device
                    .raw_device()
                    .wait_for_fences(&[self.fence], true, FENCE_TIMEOUT_NS)
            }
            .map_err(|err| DecodeError::Ffmpeg {
                step: "vkWaitForFences",
                message: err.to_string(),
            })?;
        }
        slot.initialized.store(true, Ordering::Relaxed);

        Ok(GpuFrame {
            shared: Arc::clone(&self.shared),
            slot: Some(slot),
            size,
            color_space,
        })
    }

    /// Records and submits the GPU-to-GPU VRAM copy while `vkf` is locked via `lock_frame`.
    fn submit_copy_locked(
        &self,
        vkf: *mut ffi::AVVkFrame,
        slot: &GpuSlot,
        width: u32,
        height: u32,
        chroma_width: u32,
        chroma_height: u32,
    ) -> Result<(), DecodeError> {
        // SAFETY: `vkf` is locked via `lock_frame` and valid for this scope.
        let src = unsafe { read_vk_frame_source(&*vkf) }?;

        // SAFETY: borrow `self.shared.device`'s raw Vulkan device for command recording.
        let hal_device =
            unsafe { self.shared.device.as_hal::<hal::api::Vulkan>() }.ok_or_else(|| {
                DecodeError::Ffmpeg {
                    step: "vulkan_copy",
                    message: "wgpu device is not backed by vulkan".into(),
                }
            })?;
        let raw_device = hal_device.raw_device();

        // Reset fence and command buffer (idle because `copy_frame` waits on `self.fence`).
        // SAFETY: `self.fence` and `self.cmd_buf` are idle and exclusively owned by `self`.
        unsafe {
            raw_device
                .reset_fences(&[self.fence])
                .map_err(|err| DecodeError::Ffmpeg {
                    step: "vkResetFences",
                    message: err.to_string(),
                })?;
            raw_device
                .reset_command_buffer(self.cmd_buf, vk::CommandBufferResetFlags::empty())
                .map_err(|err| DecodeError::Ffmpeg {
                    step: "vkResetCommandBuffer",
                    message: err.to_string(),
                })?;
        }

        record_copy_commands(
            raw_device,
            self.cmd_buf,
            &src,
            slot,
            CopyDimensions {
                width,
                height,
                chroma_width,
                chroma_height,
                copy_is_graphics: self.shared.copy_is_graphics,
            },
        )?;

        submit_with_timeline_sync(raw_device, self.queue, self.cmd_buf, self.fence, &src)?;

        // SAFETY: `vkf` is still locked via `lock_frame` and submission succeeded.
        unsafe { mark_vk_frame_copied(&mut *vkf, &src) };
        Ok(())
    }
}

struct ValidatedVkFrame {
    size: FrameSize,
    vkf_ptr: NonNull<ffi::AVVkFrame>,
    frames_ctx: *mut ffi::AVHWFramesContext,
    frames_hwctx: *mut ffi::AVVulkanFramesContext,
}

fn validate_vulkan_frame(av_frame: &ffi::AVFrame) -> Result<ValidatedVkFrame, DecodeError> {
    if av_frame.format != ffi::AVPixelFormat::AV_PIX_FMT_VULKAN as c_int {
        return Err(DecodeError::PixelFormat(av_frame.format));
    }
    let (Ok(width), Ok(height)) = (
        u32::try_from(av_frame.width),
        u32::try_from(av_frame.height),
    ) else {
        return Err(DecodeError::PixelFormat(av_frame.format));
    };
    if width == 0 || height == 0 {
        return Err(DecodeError::PixelFormat(av_frame.format));
    }
    if av_frame.hw_frames_ctx.is_null() {
        return Err(DecodeError::Ffmpeg {
            step: "vulkan_copy",
            message: "decoded vulkan frame has no hw_frames_ctx".into(),
        });
    }
    let raw_vkf = av_frame.data.first().copied().unwrap_or(ptr::null_mut());
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "FFmpeg allocates AVVkFrame via av_vk_frame_alloc with struct alignment"
    )]
    let Some(vkf_ptr) = NonNull::new(raw_vkf.cast::<ffi::AVVkFrame>()) else {
        return Err(DecodeError::Ffmpeg {
            step: "vulkan_copy",
            message: "decoded vulkan frame has null AVVkFrame".into(),
        });
    };

    // SAFETY: `hw_frames_ctx` is a valid `AVBufferRef` wrapping `AVHWFramesContext` whose
    // `hwctx` is `AVVulkanFramesContext`.
    let (frames_ctx, frames_hwctx) = unsafe {
        #[expect(
            clippy::cast_ptr_alignment,
            reason = "FFmpeg allocates AVHWFramesContext via av_malloc with max alignment"
        )]
        let fc = (*av_frame.hw_frames_ctx)
            .data
            .cast::<ffi::AVHWFramesContext>();
        if fc.is_null() {
            return Err(DecodeError::Ffmpeg {
                step: "vulkan_copy",
                message: "null AVHWFramesContext".into(),
            });
        }
        if (*fc).sw_format != ffi::AVPixelFormat::AV_PIX_FMT_NV12 {
            return Err(DecodeError::PixelFormat((*fc).sw_format as i32));
        }
        let (Ok(fc_width), Ok(fc_height)) =
            (u32::try_from((*fc).width), u32::try_from((*fc).height))
        else {
            return Err(DecodeError::PixelFormat(av_frame.format));
        };
        if width > fc_width || height > fc_height {
            return Err(DecodeError::PixelFormat(av_frame.format));
        }
        let fhc = (*fc).hwctx.cast::<ffi::AVVulkanFramesContext>();
        if fhc.is_null() {
            return Err(DecodeError::Ffmpeg {
                step: "vulkan_copy",
                message: "null AVVulkanFramesContext".into(),
            });
        }
        (fc, fhc)
    };

    Ok(ValidatedVkFrame {
        size: FrameSize { width, height },
        vkf_ptr,
        frames_ctx,
        frames_hwctx,
    })
}

struct VkFrameSource {
    img0: vk::Image,
    img1: vk::Image,
    old_layout0: vk::ImageLayout,
    old_layout1: vk::ImageLayout,
    sem0: vk::Semaphore,
    sem1: vk::Semaphore,
    val0: u64,
    val1: u64,
    multi_image: bool,
}

#[derive(Clone, Copy)]
struct CopyDimensions {
    width: u32,
    height: u32,
    chroma_width: u32,
    chroma_height: u32,
    copy_is_graphics: bool,
}

fn read_vk_frame_source(frame: &ffi::AVVkFrame) -> Result<VkFrameSource, DecodeError> {
    let [img0, img1, ..] = frame.img;
    let [layout0, layout1, ..] = frame.layout;
    let [sem0, sem1, ..] = frame.sem;
    let [val0, val1, ..] = frame.sem_value;
    let img0 = vk::Image::from_raw(img0);
    if img0 == vk::Image::null() {
        return Err(DecodeError::Ffmpeg {
            step: "vulkan_copy",
            message: "AVVkFrame has null img[0]".into(),
        });
    }
    let img1 = vk::Image::from_raw(img1);
    Ok(VkFrameSource {
        img0,
        img1,
        old_layout0: vk::ImageLayout::from_raw(layout0),
        old_layout1: vk::ImageLayout::from_raw(layout1),
        sem0: vk::Semaphore::from_raw(sem0),
        sem1: vk::Semaphore::from_raw(sem1),
        val0,
        val1,
        multi_image: img1 != vk::Image::null(),
    })
}

fn plane_copy_region(aspect: vk::ImageAspectFlags, width: u32, height: u32) -> vk::ImageCopy {
    vk::ImageCopy {
        src_subresource: vk::ImageSubresourceLayers {
            aspect_mask: aspect,
            mip_level: 0,
            base_array_layer: 0,
            layer_count: 1,
        },
        src_offset: vk::Offset3D::default(),
        dst_subresource: vk::ImageSubresourceLayers {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            mip_level: 0,
            base_array_layer: 0,
            layer_count: 1,
        },
        dst_offset: vk::Offset3D::default(),
        extent: vk::Extent3D {
            width,
            height,
            depth: 1,
        },
    }
}

fn build_pre_copy_barriers(
    src: &VkFrameSource,
    slot: &GpuSlot,
    subresource: vk::ImageSubresourceRange,
) -> Vec<vk::ImageMemoryBarrier2<'static>> {
    let dst_old_layout = if slot.initialized.load(Ordering::Relaxed) {
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
    } else {
        vk::ImageLayout::UNDEFINED
    };
    let src_barrier = |image, old_layout| {
        vk::ImageMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::COPY)
            .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
            .old_layout(old_layout)
            .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(image)
            .subresource_range(subresource)
    };
    let mut barriers = Vec::with_capacity(4);
    barriers.push(src_barrier(src.img0, src.old_layout0));
    if src.multi_image {
        barriers.push(src_barrier(src.img1, src.old_layout1));
    }
    for dst_image in [slot.raw_luma, slot.raw_chroma] {
        barriers.push(
            vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
                .src_access_mask(vk::AccessFlags2::NONE)
                .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .old_layout(dst_old_layout)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(dst_image)
                .subresource_range(subresource),
        );
    }
    barriers
}

fn record_copy_commands(
    raw_device: &ash::Device,
    cmd_buf: vk::CommandBuffer,
    src: &VkFrameSource,
    slot: &GpuSlot,
    dims: CopyDimensions,
) -> Result<(), DecodeError> {
    let begin_info =
        vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
    // SAFETY: `cmd_buf` was just reset.
    unsafe { raw_device.begin_command_buffer(cmd_buf, &begin_info) }.map_err(|err| {
        DecodeError::Ffmpeg {
            step: "vkBeginCommandBuffer",
            message: err.to_string(),
        }
    })?;

    let subresource_color = vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    };

    // Barrier 1: source image(s) -> TRANSFER_SRC_OPTIMAL, destination planes -> TRANSFER_DST_OPTIMAL.
    let pre_barriers = build_pre_copy_barriers(src, slot, subresource_color);
    let pre_dep = vk::DependencyInfo::default().image_memory_barriers(&pre_barriers);
    // SAFETY: `cmd_buf` is recording and all images in `pre_barriers` are valid.
    unsafe { raw_device.cmd_pipeline_barrier2(cmd_buf, &pre_dep) };

    // Copy luma (Plane 0) and chroma (Plane 1) directly in VRAM.
    let (luma_aspect, chroma_aspect, chroma_src) = if src.multi_image {
        (
            vk::ImageAspectFlags::COLOR,
            vk::ImageAspectFlags::COLOR,
            src.img1,
        )
    } else {
        (
            vk::ImageAspectFlags::PLANE_0,
            vk::ImageAspectFlags::PLANE_1,
            src.img0,
        )
    };
    // SAFETY: images are in TRANSFER_SRC/TRANSFER_DST layouts with compatible plane formats.
    unsafe {
        raw_device.cmd_copy_image(
            cmd_buf,
            src.img0,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            slot.raw_luma,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &[plane_copy_region(luma_aspect, dims.width, dims.height)],
        );
        raw_device.cmd_copy_image(
            cmd_buf,
            chroma_src,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            slot.raw_chroma,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &[plane_copy_region(
                chroma_aspect,
                dims.chroma_width,
                dims.chroma_height,
            )],
        );
    }

    // Barrier 2: destination planes -> SHADER_READ_ONLY_OPTIMAL for wgpu sampling.
    let dst_stage = if dims.copy_is_graphics {
        vk::PipelineStageFlags2::FRAGMENT_SHADER
    } else {
        vk::PipelineStageFlags2::ALL_COMMANDS
    };
    let post_barrier = |image| {
        vk::ImageMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(dst_stage)
            .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(image)
            .subresource_range(subresource_color)
    };
    let post_barriers = [post_barrier(slot.raw_luma), post_barrier(slot.raw_chroma)];
    let post_dep = vk::DependencyInfo::default().image_memory_barriers(&post_barriers);
    // SAFETY: `cmd_buf` is recording and both destination images are valid.
    unsafe { raw_device.cmd_pipeline_barrier2(cmd_buf, &post_dep) };

    // SAFETY: `cmd_buf` was begun above.
    unsafe { raw_device.end_command_buffer(cmd_buf) }.map_err(|err| DecodeError::Ffmpeg {
        step: "vkEndCommandBuffer",
        message: err.to_string(),
    })
}

fn submit_with_timeline_sync(
    raw_device: &ash::Device,
    queue: vk::Queue,
    cmd_buf: vk::CommandBuffer,
    fence: vk::Fence,
    src: &VkFrameSource,
) -> Result<(), DecodeError> {
    let mut waits = Vec::with_capacity(2);
    let mut signals = Vec::with_capacity(2);
    if src.sem0 != vk::Semaphore::null() {
        waits.push(
            vk::SemaphoreSubmitInfo::default()
                .semaphore(src.sem0)
                .value(src.val0)
                .stage_mask(vk::PipelineStageFlags2::COPY),
        );
        signals.push(
            vk::SemaphoreSubmitInfo::default()
                .semaphore(src.sem0)
                .value(src.val0.saturating_add(1))
                .stage_mask(vk::PipelineStageFlags2::COPY),
        );
    }
    if src.multi_image && src.sem1 != vk::Semaphore::null() && src.sem1 != src.sem0 {
        waits.push(
            vk::SemaphoreSubmitInfo::default()
                .semaphore(src.sem1)
                .value(src.val1)
                .stage_mask(vk::PipelineStageFlags2::COPY),
        );
        signals.push(
            vk::SemaphoreSubmitInfo::default()
                .semaphore(src.sem1)
                .value(src.val1.saturating_add(1))
                .stage_mask(vk::PipelineStageFlags2::COPY),
        );
    }
    let cmd_infos = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd_buf)];
    let submit = vk::SubmitInfo2::default()
        .wait_semaphore_infos(&waits)
        .command_buffer_infos(&cmd_infos)
        .signal_semaphore_infos(&signals);

    // SAFETY: `queue` is exclusively used by this copier, all semaphores/images are locked
    // and valid, and `fence` was reset.
    unsafe { raw_device.queue_submit2(queue, &[submit], fence) }.map_err(|err| {
        DecodeError::Ffmpeg {
            step: "vkQueueSubmit2",
            message: err.to_string(),
        }
    })
}

fn mark_vk_frame_copied(frame: &mut ffi::AVVkFrame, src: &VkFrameSource) {
    let transfer_src_layout = vk::ImageLayout::TRANSFER_SRC_OPTIMAL.as_raw();
    let transfer_read_access = vk::AccessFlags::TRANSFER_READ.as_raw().cast_signed();
    if let Some(layout) = frame.layout.first_mut() {
        *layout = transfer_src_layout;
    }
    if let Some(access) = frame.access.first_mut() {
        *access = transfer_read_access;
    }
    if src.sem0 != vk::Semaphore::null()
        && let Some(value) = frame.sem_value.first_mut()
    {
        *value = src.val0.saturating_add(1);
    }
    if src.multi_image {
        if let Some(layout) = frame.layout.get_mut(1) {
            *layout = transfer_src_layout;
        }
        if let Some(access) = frame.access.get_mut(1) {
            *access = transfer_read_access;
        }
        if src.sem1 != vk::Semaphore::null()
            && src.sem1 != src.sem0
            && let Some(value) = frame.sem_value.get_mut(1)
        {
            *value = src.val1.saturating_add(1);
        }
    }
}

impl Drop for VulkanCopier {
    fn drop(&mut self) {
        // SAFETY: `self.shared.device` is still alive; wait for our dedicated copy queue to
        // drain before destroying our command pool and fence.
        if let Some(hal_device) = unsafe { self.shared.device.as_hal::<hal::api::Vulkan>() } {
            let raw_device = hal_device.raw_device();
            // SAFETY: `self.queue`, `cmd_pool` and `fence` belong to `raw_device` and are
            // exclusively owned by this copier.
            unsafe {
                if let Err(err) = raw_device.queue_wait_idle(self.queue) {
                    tracing::debug!(%err, "queue_wait_idle failed during vulkan copier teardown");
                }
                raw_device.destroy_fence(self.fence, None);
                raw_device.destroy_command_pool(self.cmd_pool, None);
            }
        }
    }
}

fn find_device_local_memory(
    props: &vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
) -> Option<u32> {
    let count = usize::try_from(props.memory_type_count).ok()?;
    let types = props.memory_types.get(..count)?;
    // Prefer DEVICE_LOCAL memory; fall back to any matching type.
    types
        .iter()
        .enumerate()
        .find(|(idx, ty)| {
            type_bits & (1_u32 << idx) != 0
                && ty
                    .property_flags
                    .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
        })
        .or_else(|| {
            types
                .iter()
                .enumerate()
                .find(|(idx, _)| type_bits & (1_u32 << idx) != 0)
        })
        .and_then(|(idx, _)| u32::try_from(idx).ok())
}

pub(super) fn color_space_from(raw: &ffi::AVFrame) -> ColorSpace {
    let matrix = match raw.colorspace {
        ffi::AVColorSpace::AVCOL_SPC_BT470BG | ffi::AVColorSpace::AVCOL_SPC_SMPTE170M => {
            ColorMatrix::Bt601
        }
        _ => ColorMatrix::Bt709,
    };
    ColorSpace {
        matrix,
        full_range: raw.color_range == ffi::AVColorRange::AVCOL_RANGE_JPEG,
    }
}
