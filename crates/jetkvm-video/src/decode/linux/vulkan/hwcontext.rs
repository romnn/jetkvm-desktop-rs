//! FFmpeg's hardware device and frames contexts on the shared Vulkan device.

use std::ffi::{c_char, c_int, c_void};
use std::sync::Arc;

use ash::vk::{self, Handle as _};
use ffmpeg_sys_next as ffi;
use wgpu::hal;

use super::SharedVulkan;
use super::queues::Owner;
use crate::decode::linux::DecodeError;
use crate::decode::linux::ffmpeg::{BufferRef, check};

/// What FFmpeg's device context points at, owned through its `user_opaque` until FFmpeg
/// frees the context.
struct DeviceData {
    /// The device the context runs on, and the lock FFmpeg submits under.
    shared: Arc<SharedVulkan>,
    instance_extensions: Vec<*const c_char>,
    device_extensions: Vec<*const c_char>,
    /// The enabled features FFmpeg reads through `device_features`, chained by `p_next`.
    synchronization2: vk::PhysicalDeviceSynchronization2Features<'static>,
    timeline: vk::PhysicalDeviceTimelineSemaphoreFeatures<'static>,
    ycbcr: vk::PhysicalDeviceSamplerYcbcrConversionFeatures<'static>,
    video_maintenance1: vk::PhysicalDeviceVideoMaintenance1FeaturesKHR<'static>,
}

/// Creates FFmpeg's `AV_HWDEVICE_TYPE_VULKAN` context on `shared`.
pub(super) fn create(shared: &Arc<SharedVulkan>) -> Result<BufferRef, DecodeError> {
    // SAFETY: `av_hwdevice_ctx_alloc` returns a new reference or null.
    let raw = unsafe { ffi::av_hwdevice_ctx_alloc(ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN) };
    // `device` owns the reference from here on, and `raw` stays valid while it lives.
    let device = BufferRef::new(raw, "av_hwdevice_ctx_alloc")?;
    let mut data = Box::new(DeviceData {
        shared: Arc::clone(shared),
        instance_extensions: shared
            .instance_extensions
            .iter()
            .map(|extension| extension.as_ptr())
            .collect(),
        device_extensions: shared
            .device_extensions
            .iter()
            .map(|extension| extension.as_ptr())
            .collect(),
        synchronization2: vk::PhysicalDeviceSynchronization2Features::default()
            .synchronization2(true),
        timeline: vk::PhysicalDeviceTimelineSemaphoreFeatures::default().timeline_semaphore(true),
        ycbcr: vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default()
            .sampler_ycbcr_conversion(shared.features.sampler_ycbcr_conversion),
        video_maintenance1: vk::PhysicalDeviceVideoMaintenance1FeaturesKHR::default()
            .video_maintenance1(shared.features.video_maintenance1),
    });
    // The chain points into the box, whose address stays fixed until FFmpeg frees it.
    data.ycbcr.p_next = (&raw mut data.video_maintenance1).cast();
    data.timeline.p_next = (&raw mut data.ycbcr).cast();
    data.synchronization2.p_next = (&raw mut data.timeline).cast();
    let features = (&raw mut data.synchronization2).cast::<c_void>();

    // SAFETY: the device's handles stay valid while `shared` keeps the `wgpu` device alive.
    let hal_device =
        unsafe { shared.device.as_hal::<hal::api::Vulkan>() }.ok_or_else(|| DecodeError::Gpu {
            step: "vulkan_device",
            message: "the wgpu device is not a vulkan device".into(),
        })?;
    let instance = hal_device.shared_instance();
    let get_instance_proc_addr = instance.entry().static_fn().get_instance_proc_addr;
    let raw_instance = instance.raw_instance().handle().as_raw();
    let raw_physical = hal_device.raw_physical_device().as_raw();
    let raw_device = hal_device.raw_device().handle().as_raw();

    // SAFETY: `device` was allocated for Vulkan, so its data is an `AVHWDeviceContext`
    // whose `hwctx` is an `AVVulkanDeviceContext`, and nothing else uses it yet.
    // The extension lists and feature chain live in `data`, which the context owns from
    // here on and frees through `free_device_data`.
    unsafe {
        #[expect(
            clippy::cast_ptr_alignment,
            reason = "FFmpeg allocates AVHWDeviceContext with av_malloc's maximal alignment"
        )]
        let context = (*raw).data.cast::<ffi::AVHWDeviceContext>();
        let vulkan = &mut *(*context).hwctx.cast::<ffi::AVVulkanDeviceContext>();
        // Both are `PFN_vkGetInstanceProcAddr`, the same C function pointer.
        vulkan.get_proc_addr = std::mem::transmute::<
            vk::PFN_vkGetInstanceProcAddr,
            ffi::PFN_vkGetInstanceProcAddr,
        >(get_instance_proc_addr);
        vulkan.alloc = std::ptr::null();
        vulkan.inst = usize::try_from(raw_instance).unwrap_or(0) as ffi::VkInstance;
        vulkan.phys_dev = usize::try_from(raw_physical).unwrap_or(0) as ffi::VkPhysicalDevice;
        vulkan.act_dev = usize::try_from(raw_device).unwrap_or(0) as ffi::VkDevice;
        let mut device_features: ffi::VkPhysicalDeviceFeatures2 = std::mem::zeroed();
        device_features.sType = vk::StructureType::PHYSICAL_DEVICE_FEATURES_2.as_raw();
        device_features.pNext = features;
        vulkan.device_features = device_features;
        vulkan.enabled_inst_extensions = data.instance_extensions.as_ptr();
        vulkan.nb_enabled_inst_extensions = count(data.instance_extensions.len());
        vulkan.enabled_dev_extensions = data.device_extensions.as_ptr();
        vulkan.nb_enabled_dev_extensions = count(data.device_extensions.len());
        vulkan.lock_queue = Some(lock_queue);
        vulkan.unlock_queue = Some(unlock_queue);
        describe_queues(shared, vulkan);
        (*context).user_opaque = Box::into_raw(data).cast();
        (*context).free = Some(free_device_data);
    }
    // SAFETY: the context is completely populated for `AV_HWDEVICE_TYPE_VULKAN`; on
    // failure, dropping `device` frees it, `data` included.
    check("av_hwdevice_ctx_init", unsafe {
        ffi::av_hwdevice_ctx_init(raw)
    })?;
    Ok(device)
}

/// Creates the frames FFmpeg decodes into and gives them to `context`, with only the uses
/// this crate makes of them: decoding, referencing and being copied from.
///
/// FFmpeg would otherwise also make them storage, sampled and, with video maintenance 1,
/// encode-source images, which the multi-planar video formats do not support.
///
/// # Safety
///
/// `context` must be a codec context inside its `get_format` callback, with a Vulkan
/// hardware device.
pub(super) unsafe fn create_frames(context: *mut ffi::AVCodecContext) -> Result<(), DecodeError> {
    let mut raw = std::ptr::null_mut();
    // SAFETY: the caller passes a context being configured, as this call requires.
    check("avcodec_get_hw_frames_parameters", unsafe {
        ffi::avcodec_get_hw_frames_parameters(
            context,
            (*context).hw_device_ctx,
            ffi::AVPixelFormat::AV_PIX_FMT_VULKAN,
            &raw mut raw,
        )
    })?;
    // `frames` owns the reference from here on, and `raw` stays valid while it lives.
    let frames = BufferRef::new(raw, "avcodec_get_hw_frames_parameters")?;
    // SAFETY: the frames context was just allocated for Vulkan and is not initialized, so
    // its `hwctx` is an `AVVulkanFramesContext` nothing else uses yet.
    unsafe {
        #[expect(
            clippy::cast_ptr_alignment,
            reason = "FFmpeg allocates AVHWFramesContext with av_malloc's maximal alignment"
        )]
        let frames_context = (*raw).data.cast::<ffi::AVHWFramesContext>();
        let vulkan = &mut *(*frames_context).hwctx.cast::<ffi::AVVulkanFramesContext>();
        let wanted = vk::ImageUsageFlags::TRANSFER_SRC
            | vk::ImageUsageFlags::VIDEO_DECODE_DST_KHR
            | vk::ImageUsageFlags::VIDEO_DECODE_DPB_KHR;
        vulkan.usage = (vk::ImageUsageFlags::from_raw(vulkan.usage.cast_unsigned()) & wanted)
            .as_raw()
            .cast_signed();
    }
    // SAFETY: the frames context is fully described.
    check("av_hwframe_ctx_init", unsafe {
        ffi::av_hwframe_ctx_init(raw)
    })?;
    // SAFETY: the context is being configured, so its frames reference is FFmpeg's to set
    // and the codec context owns the new one.
    unsafe {
        ffi::av_buffer_unref(&raw mut (*context).hw_frames_ctx);
        (*context).hw_frames_ctx = frames.into_raw();
    }
    Ok(())
}

fn count(length: usize) -> c_int {
    c_int::try_from(length).unwrap_or(c_int::MAX)
}

/// Fills FFmpeg's queue family table from the shared device's queue plan.
///
/// FFmpeg uses queues `0..num` of the first family that serves each purpose, and shares
/// its frames with every listed family; `wgpu`'s family comes last with no queues for
/// FFmpeg, listed so the render thread may read the frames.
fn describe_queues(shared: &SharedVulkan, vulkan: &mut ffi::AVVulkanDeviceContext) {
    let plan = &shared.queues;
    let mut listed: c_int = 0;
    for (slot, planned) in vulkan.qf.iter_mut().zip(&plan.families) {
        slot.idx = planned.caps.index.cast_signed();
        slot.num = match planned.owner {
            Owner::Ffmpeg => 1,
            Owner::Wgpu => 0,
        };
        slot.flags = planned.caps.flags.as_raw();
        slot.video_caps = planned.caps.video_ops.as_raw().cast_signed();
        listed += 1;
    }
    // FFmpeg 7 and 8 also read the deprecated per-purpose queue fields, which FFmpeg 9
    // removed; left zero, they name no queues and FFmpeg takes the table alone.
    vulkan.nb_qf = listed;
}

/// Returns the shared device of FFmpeg's device context.
///
/// # Safety
///
/// `context` must be a device context `create` populated and FFmpeg has not freed.
unsafe fn shared<'a>(context: *mut ffi::AVHWDeviceContext) -> &'a SharedVulkan {
    // SAFETY: the caller passes a live context whose `user_opaque` is the `DeviceData`
    // `create` installed.
    unsafe { &(*(*context).user_opaque.cast::<DeviceData>()).shared }
}

/// FFmpeg's lock around each submission to one of its queues.
unsafe extern "C" fn lock_queue(context: *mut ffi::AVHWDeviceContext, _family: u32, _index: u32) {
    // SAFETY: FFmpeg calls this with the context it was installed on.
    let shared = unsafe { shared(context) };
    // The lock stays held until FFmpeg calls `unlock_queue` after the submission.
    std::mem::forget(shared.decoder_queues.lock());
}

unsafe extern "C" fn unlock_queue(context: *mut ffi::AVHWDeviceContext, _family: u32, _index: u32) {
    // SAFETY: FFmpeg calls this with the context it was installed on, after `lock_queue`
    // on the same context, whose guard was forgotten there.
    unsafe {
        shared(context)
            .decoder_queues
            .force_unlock(parking_lot::lock_api::GuardNoSend::new());
    };
}

unsafe extern "C" fn free_device_data(context: *mut ffi::AVHWDeviceContext) {
    if context.is_null() {
        return;
    }
    // SAFETY: `user_opaque` is the box `create` leaked, and FFmpeg frees the context once.
    unsafe {
        let data = std::mem::replace(&mut (*context).user_opaque, std::ptr::null_mut());
        if !data.is_null() {
            drop(Box::from_raw(data.cast::<DeviceData>()));
        }
    }
}
