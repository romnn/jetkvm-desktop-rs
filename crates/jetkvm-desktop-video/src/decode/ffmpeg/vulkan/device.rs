//! Opening the `wgpu` device with the extensions, features and queues FFmpeg needs to
//! decode on it.

use std::ffi::CStr;
use std::sync::Arc;

use ash::vk;
use parking_lot::Mutex;
use wgpu::hal;

use super::queues::{FamilyCaps, QueuePlan, WGPU_FAMILY};
use super::{DeviceFeatures, SharedVulkan, VideoContext, own_queue};
use crate::decode::{Acceleration, GraphicsDevice};

const VIDEO_QUEUE: &CStr = c"VK_KHR_video_queue";
const VIDEO_DECODE_QUEUE: &CStr = c"VK_KHR_video_decode_queue";
const VIDEO_DECODE_H264: &CStr = c"VK_KHR_video_decode_h264";
const VIDEO_DECODE_H265: &CStr = c"VK_KHR_video_decode_h265";
const VIDEO_MAINTENANCE1: &CStr = c"VK_KHR_video_maintenance1";

/// Intel's PCI vendor ID.
const INTEL: u32 = 0x8086;

/// `wgpu`'s family and each planned family get one queue.
const QUEUE_PRIORITIES: [f32; 1] = [1.0];

/// Creates a `wgpu` device on `adapter`, shared with FFmpeg's Vulkan video decoder when
/// `acceleration` allows hardware and the adapter supports it.
///
/// Falls back to an ordinary `wgpu` device, which the other backends decode beside, when
/// the adapter has no Vulkan video decoding or no queues for FFmpeg beside `wgpu`'s.
/// Without hardware, the adapter's video support is not even probed.
///
/// # Errors
///
/// Returns [`wgpu::RequestDeviceError`] when the adapter cannot open a device.
pub async fn request_device(
    adapter: &wgpu::Adapter,
    acceleration: Acceleration,
) -> Result<GraphicsDevice, wgpu::RequestDeviceError> {
    let video = match acceleration {
        Acceleration::Hardware => {
            if let Some(graphics) = open_shared(adapter) {
                return Ok(graphics);
            }
            VideoContext::default()
        }
        Acceleration::Off => VideoContext::software(),
    };
    let (device, queue) = crate::decode::plain_device(adapter).await?;
    Ok(GraphicsDevice {
        device,
        queue,
        video,
    })
}

/// What a Vulkan adapter offers for decoding beside `wgpu`.
struct VideoSupport {
    extensions: Vec<&'static CStr>,
    features: DeviceFeatures,
    queues: QueuePlan,
}

/// Inspects `adapter` for Vulkan 1.3, Vulkan video decoding and queues for FFmpeg.
fn probe(adapter: &hal::vulkan::Adapter) -> Option<VideoSupport> {
    let instance = adapter.shared_instance();
    if instance.instance_api_version() < vk::API_VERSION_1_3 {
        tracing::debug!("vulkan instance below 1.3; no vulkan video");
        return None;
    }
    let raw_instance = instance.raw_instance();
    let physical = adapter.raw_physical_device();
    // SAFETY: the instance and physical device are valid handles owned by `adapter`.
    let properties = unsafe { raw_instance.get_physical_device_properties(physical) };
    if properties.api_version < vk::API_VERSION_1_3 {
        tracing::debug!("vulkan device below 1.3; no vulkan video");
        return None;
    }
    // Some of Intel's Windows drivers corrupt H.264 and H.265 pictures without an error:
    // <https://github.com/IGCIT/Intel-GPU-Community-Issue-Tracker-IGCIT/issues/1488>.
    if cfg!(windows) && properties.vendor_id == INTEL {
        tracing::debug!("no vulkan video with intel's driver for windows");
        return None;
    }

    // SAFETY: `physical` belongs to `raw_instance`, and `adapter` keeps both alive.
    let available = unsafe { raw_instance.enumerate_device_extension_properties(physical) }
        .inspect_err(|err| tracing::debug!(%err, "listing vulkan device extensions failed"))
        .ok()?;
    let has = |wanted: &CStr| {
        available
            .iter()
            .any(|extension| extension.extension_name_as_c_str() == Ok(wanted))
    };
    if !has(VIDEO_QUEUE) || !has(VIDEO_DECODE_QUEUE) {
        tracing::debug!("no vulkan video decode extensions");
        return None;
    }
    let mut extensions = vec![VIDEO_QUEUE, VIDEO_DECODE_QUEUE];
    let mut codec_ops = vk::VideoCodecOperationFlagsKHR::empty();
    for (extension, op) in [
        (
            VIDEO_DECODE_H265,
            vk::VideoCodecOperationFlagsKHR::DECODE_H265,
        ),
        (
            VIDEO_DECODE_H264,
            vk::VideoCodecOperationFlagsKHR::DECODE_H264,
        ),
    ] {
        if has(extension) {
            extensions.push(extension);
            codec_ops |= op;
        }
    }

    let mut synchronization2 = vk::PhysicalDeviceSynchronization2Features::default();
    let mut timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures::default();
    let mut ycbcr = vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default();
    let mut maintenance1 = vk::PhysicalDeviceVideoMaintenance1FeaturesKHR::default();
    let has_maintenance1 = has(VIDEO_MAINTENANCE1);
    {
        let mut features = vk::PhysicalDeviceFeatures2::default()
            .push_next(&mut synchronization2)
            .push_next(&mut timeline)
            .push_next(&mut ycbcr);
        if has_maintenance1 {
            features = features.push_next(&mut maintenance1);
        }
        // SAFETY: the handles are valid and `features` chains stack locals that outlive
        // the call.
        unsafe { raw_instance.get_physical_device_features2(physical, &mut features) };
    }
    if synchronization2.synchronization2 == vk::FALSE || timeline.timeline_semaphore == vk::FALSE {
        tracing::debug!("no vulkan synchronization2 or timeline semaphores");
        return None;
    }
    let features = DeviceFeatures {
        sampler_ycbcr_conversion: ycbcr.sampler_ycbcr_conversion == vk::TRUE,
        video_maintenance1: has_maintenance1 && maintenance1.video_maintenance1 == vk::TRUE,
    };
    if features.video_maintenance1 {
        extensions.push(VIDEO_MAINTENANCE1);
    }

    let queues = QueuePlan::new(&queue_families(raw_instance, physical), codec_ops)
        .inspect_err(|reason| tracing::info!(%reason, "no queues for vulkan video beside wgpu"))
        .ok()?;
    Some(VideoSupport {
        extensions,
        features,
        queues,
    })
}

/// Lists the device's queue families with their video codec operations.
fn queue_families(raw_instance: &ash::Instance, physical: vk::PhysicalDevice) -> Vec<FamilyCaps> {
    // SAFETY: the instance and physical device are valid.
    let count = unsafe { raw_instance.get_physical_device_queue_family_properties2_len(physical) };
    let mut video = vec![vk::QueueFamilyVideoPropertiesKHR::default(); count];
    let flags: Vec<vk::QueueFlags> = {
        let mut properties: Vec<vk::QueueFamilyProperties2<'_>> = video
            .iter_mut()
            .map(|video| vk::QueueFamilyProperties2::default().push_next(video))
            .collect();
        // SAFETY: `properties` has the queried length, each chaining its own `video` entry.
        unsafe {
            raw_instance.get_physical_device_queue_family_properties2(physical, &mut properties);
        };
        properties
            .iter()
            .map(|family| family.queue_family_properties.queue_flags)
            .collect()
    };
    (0_u32..)
        .zip(flags.into_iter().zip(video))
        .map(|(index, (flags, video))| FamilyCaps {
            index,
            flags,
            video_ops: video.video_codec_operations,
        })
        .collect()
}

/// Opens the `wgpu` device on `adapter` with Vulkan video enabled and FFmpeg's queues
/// created beside `wgpu`'s.
fn open_shared(adapter: &wgpu::Adapter) -> Option<GraphicsDevice> {
    let required_features = wgpu::Features::empty();
    let limits = wgpu::Limits::default();
    let memory_hints = wgpu::MemoryHints::default();
    // The adapter's HAL guard ends before `create_device_from_hal` takes the adapter again.
    let (
        open,
        instance_extensions,
        memory,
        VideoSupport {
            extensions,
            features,
            queues,
        },
    ) = {
        // SAFETY: the Vulkan adapter is only inspected and opened, never destroyed.
        let hal_adapter = unsafe { adapter.as_hal::<hal::api::Vulkan>() }?;
        let support = probe(&hal_adapter)?;
        let open = open_hal(
            &hal_adapter,
            &support,
            required_features,
            &limits,
            &memory_hints,
        )?;
        let instance = hal_adapter.shared_instance();
        // SAFETY: the instance and physical device are valid handles owned by the adapter.
        let memory = unsafe {
            instance
                .raw_instance()
                .get_physical_device_memory_properties(hal_adapter.raw_physical_device())
        };
        (open, instance.extensions().to_vec(), memory, support)
    };
    let raw = open.device.raw_device().clone();
    // SAFETY: the device was created with one queue of the compute family, as planned.
    let compute_queue = unsafe { raw.get_device_queue(queues.compute, 0) };

    let descriptor = wgpu::DeviceDescriptor {
        label: Some("jetkvm"),
        required_features,
        required_limits: limits,
        memory_hints,
        ..wgpu::DeviceDescriptor::default()
    };
    // SAFETY: `open` was just created from `adapter` with these features and limits.
    let (device, queue) = unsafe { adapter.create_device_from_hal(open, &descriptor) }
        .inspect_err(|err| tracing::warn!(%err, "wrapping the vulkan device in wgpu failed"))
        .ok()?;
    tracing::info!(
        decode = queues.decode,
        compute = queues.compute,
        transfer = queues.transfer,
        "shared vulkan video device ready"
    );
    let shared = Arc::new(SharedVulkan {
        device: device.clone(),
        raw,
        compute_queue,
        memory,
        instance_extensions,
        device_extensions: extensions,
        features,
        queues,
        decoder_queues: Mutex::new(()),
    });
    Some(GraphicsDevice {
        device,
        queue,
        video: VideoContext {
            shared: Some(shared),
            acceleration: Acceleration::Hardware,
        },
    })
}

/// Opens the HAL device with `wgpu`'s extensions, features and queue, the first of family 0,
/// and those `support` lists, and has `wgpu` wait for its own queue alone.
fn open_hal(
    hal_adapter: &hal::vulkan::Adapter,
    support: &VideoSupport,
    required_features: wgpu::Features,
    limits: &wgpu::Limits,
    memory_hints: &wgpu::MemoryHints,
) -> Option<hal::OpenDevice<hal::api::Vulkan>> {
    let VideoSupport {
        extensions,
        features,
        queues,
    } = support;
    let mut enabled_extensions = hal_adapter.required_device_extensions(required_features);
    let mut wgpu_features =
        hal_adapter.physical_device_features(&enabled_extensions, required_features);
    for extension in extensions {
        if !enabled_extensions.contains(extension) {
            enabled_extensions.push(extension);
        }
    }
    let extension_names: Vec<_> = enabled_extensions
        .iter()
        .map(|name| name.as_ptr())
        .collect();
    let queue_infos: Vec<_> = std::iter::once(WGPU_FAMILY)
        .chain(queues.families.iter().map(|family| family.index))
        .map(|index| {
            vk::DeviceQueueCreateInfo::default()
                .queue_family_index(index)
                .queue_priorities(&QUEUE_PRIORITIES)
        })
        .collect();
    let mut synchronization2 =
        vk::PhysicalDeviceSynchronization2Features::default().synchronization2(true);
    let mut ycbcr = vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default()
        .sampler_ycbcr_conversion(features.sampler_ycbcr_conversion);
    let mut maintenance1 = vk::PhysicalDeviceVideoMaintenance1FeaturesKHR::default()
        .video_maintenance1(features.video_maintenance1);
    let mut info = vk::DeviceCreateInfo::default()
        .queue_create_infos(&queue_infos)
        .enabled_extension_names(&extension_names)
        .push_next(&mut synchronization2);
    if features.sampler_ycbcr_conversion {
        info = info.push_next(&mut ycbcr);
    }
    if features.video_maintenance1 {
        info = info.push_next(&mut maintenance1);
    }
    let info = wgpu_features.add_to_device_create(info);

    let instance = hal_adapter.shared_instance();
    // SAFETY: `info` chains locals that outlive the call, and `probe` found every extension
    // and feature it adds to `wgpu`'s supported.
    let raw = unsafe {
        instance
            .raw_instance()
            .create_device(hal_adapter.raw_physical_device(), &info, None)
    }
    .inspect_err(|err| tracing::warn!(%err, "opening the shared vulkan device failed"))
    .ok()?;
    // SAFETY: the device was just created with `queue_infos`, and the plan keeps the decoder
    // out of `wgpu`'s family.
    let raw = unsafe { own_queue::wait_for_own_queue_only(&raw) };
    // SAFETY: the device was just created from this adapter with `wgpu`'s extensions and
    // features and a queue in its family, and `wgpu` takes it over.
    unsafe {
        hal_adapter.device_from_raw(
            raw,
            None,
            &enabled_extensions,
            required_features,
            limits,
            memory_hints,
            WGPU_FAMILY,
            0,
        )
    }
    .inspect_err(|err| tracing::warn!(%err, "wrapping the shared vulkan device failed"))
    .ok()
}
