//! The decoder thread's copy of each picture it hands out, from FFmpeg's frame into a set of
//! images the renderer samples.
//!
//! The copy runs on the decoder thread's compute queue, right after FFmpeg submitted the
//! picture's decode and before it decodes the next one, so every image FFmpeg decodes into is
//! decoded, copied and decoded into again in that order.
//! The thread waits until the GPU has finished the copy, so a picture leaves the decoder only
//! complete, and FFmpeg's frame goes back to it at once.

use std::sync::Arc;
use std::time::Duration;

use ash::vk::{self, Handle as _};
use ffmpeg_sys_next as ffi;

use super::planes::{PlanePool, PlaneSet};
use super::{SharedVulkan, frames_context, vulkan_error};
use crate::decode::linux::DecodeError;
use crate::decode::linux::ffmpeg::Frame;
use crate::decode::linux::visible::{Region, Visible};
use crate::frame::FrameSize;

/// How long the decoder thread waits for a copy, far beyond the milliseconds a decode and a
/// copy take on a working GPU.
const COPY_DEADLINE: Duration = Duration::from_secs(1);

/// Copies pictures out of FFmpeg's frames, one at a time.
pub(super) struct Copier {
    shared: Arc<SharedVulkan>,
    command_pool: vk::CommandPool,
    /// The one command buffer, recorded again for every copy.
    commands: vk::CommandBuffer,
    planes: PlanePool,
    /// A copy that missed its deadline, which owns what it reads and writes until the GPU
    /// has run it.
    stalled: Option<Running>,
}

/// A submitted copy and what it reads and writes.
struct Running {
    /// FFmpeg's frame, which it must not reuse before the copy has read it.
    _source: Frame,
    planes: PlaneSet,
    /// The frame's timeline semaphore, which reaches `done` when the copy has run.
    semaphore: vk::Semaphore,
    done: u64,
}

impl Running {
    fn finished(&self, raw: &ash::Device) -> bool {
        // SAFETY: the semaphore belongs to the frame the copy holds.
        unsafe { raw.get_semaphore_counter_value(self.semaphore) }
            .is_ok_and(|value| value >= self.done)
    }
}

impl Copier {
    pub(super) fn new(shared: &Arc<SharedVulkan>) -> Result<Self, DecodeError> {
        let raw = &shared.raw;
        let info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(shared.queues.compute)
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        // SAFETY: the device is valid and has a queue of the compute family.
        let command_pool = unsafe { raw.create_command_pool(&info, None) }
            .map_err(vulkan_error("vkCreateCommandPool"))?;
        let mut copier = Self {
            shared: Arc::clone(shared),
            command_pool,
            commands: vk::CommandBuffer::null(),
            planes: PlanePool::default(),
            stalled: None,
        };
        let allocate = vk::CommandBufferAllocateInfo::default()
            .command_pool(command_pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        // SAFETY: the pool is valid and used by this copier only.
        copier.commands = unsafe { raw.allocate_command_buffers(&allocate) }
            .map_err(vulkan_error("vkAllocateCommandBuffers"))?
            .into_iter()
            .next()
            .ok_or_else(|| vulkan_error("vkAllocateCommandBuffers")(vk::Result::ERROR_UNKNOWN))?;
        Ok(copier)
    }

    /// Copies the `visible` part of the picture of `frame` into a set of images of its size
    /// and returns the set once the GPU has written it.
    ///
    /// A copy that misses its deadline is an error, and so is every copy after it until the
    /// GPU has run that one.
    pub(super) fn copy(&mut self, frame: Frame, visible: Visible) -> Result<PlaneSet, DecodeError> {
        if let Some(stalled) = &self.stalled {
            if !stalled.finished(&self.shared.raw) {
                return Err(stalled_error());
            }
            self.stalled = None;
        }
        let planes = self.planes.take(&self.shared, visible.size())?;
        let running = self.submit(frame, planes, visible)?;

        let semaphores = [running.semaphore];
        let values = [running.done];
        let wait = vk::SemaphoreWaitInfo::default()
            .semaphores(&semaphores)
            .values(&values);
        let deadline = u64::try_from(COPY_DEADLINE.as_nanos()).unwrap_or(u64::MAX);
        // SAFETY: the semaphore belongs to the frame `running` holds, and no lock is held.
        let waited = unsafe { self.shared.raw.wait_semaphores(&wait, deadline) };
        if waited.is_ok() {
            let Running { planes, .. } = running;
            return Ok(planes);
        }
        // The GPU may still run the copy, so it keeps its frame, images and command buffer.
        self.stalled = Some(running);
        Err(stalled_error())
    }

    /// Records and submits the copy of `frame` into `planes`, following FFmpeg's contract for
    /// its frames: read and update a frame's layout and semaphore value only while it is
    /// locked, and submit work on it before unlocking.
    fn submit(
        &self,
        frame: Frame,
        planes: PlaneSet,
        visible: Visible,
    ) -> Result<Running, DecodeError> {
        let raw_frame = frame.get();
        let frames = frames_context(raw_frame)?.as_ptr();
        // SAFETY: `frame` keeps the frames context alive, and a Vulkan frames context's
        // `hwctx` is its `AVVulkanFramesContext`, whose lock functions are only read here.
        let vulkan_frames = unsafe { &*(*frames).hwctx.cast::<ffi::AVVulkanFramesContext>() };
        let (Some(lock_frame), Some(unlock_frame)) =
            (vulkan_frames.lock_frame, vulkan_frames.unlock_frame)
        else {
            return Err(DecodeError::Gpu {
                step: "lock_frame",
                message: "the frames context cannot lock its frames".into(),
            });
        };
        let vk_frame = raw_frame
            .data
            .first()
            .copied()
            .unwrap_or(std::ptr::null_mut());
        #[expect(
            clippy::cast_ptr_alignment,
            reason = "FFmpeg allocates the AVVkFrame behind data[0] with its own alignment"
        )]
        let vk_frame = vk_frame.cast::<ffi::AVVkFrame>();

        // SAFETY: `frame` holds a reference to the frame, which the backend checked has an
        // `AVVkFrame`, and the lock is paired with the unlock below.
        unsafe { lock_frame(frames, vk_frame) };
        // SAFETY: the frame is locked, so FFmpeg does not touch it.
        let source = unsafe { SourceImage::read(&*vk_frame) };
        let submitted = self.record_and_submit(&source, visible, planes.images());
        if submitted.is_ok() {
            // SAFETY: the frame is still locked and the copy that moves it to
            // `TRANSFER_SRC_OPTIMAL` and signals `value + 1` is submitted.
            unsafe { source.publish(&mut *vk_frame) };
        }
        // SAFETY: balances the lock above.
        unsafe { unlock_frame(frames, vk_frame) };
        submitted?;
        Ok(Running {
            _source: frame,
            planes,
            semaphore: source.semaphore,
            done: source.value + 1,
        })
    }

    /// Records the copy into the command buffer and submits it on the compute queue, waiting
    /// on the frame's semaphore at its value and signalling the next.
    fn record_and_submit(
        &self,
        source: &SourceImage,
        visible: Visible,
        destination: [vk::Image; 2],
    ) -> Result<(), DecodeError> {
        if source.semaphore == vk::Semaphore::null() {
            return Err(DecodeError::Gpu {
                step: "vulkan_frame",
                message: "the decoded frame has no timeline semaphore".into(),
            });
        }
        let raw = &self.shared.raw;
        let begin = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: the command buffer is idle: new, or the copy it last held has finished.
        unsafe { raw.begin_command_buffer(self.commands, &begin) }
            .map_err(vulkan_error("vkBeginCommandBuffer"))?;
        record_copy(raw, self.commands, source, visible, destination);
        // SAFETY: the command buffer is recording.
        unsafe { raw.end_command_buffer(self.commands) }
            .map_err(vulkan_error("vkEndCommandBuffer"))?;

        let waits = [vk::SemaphoreSubmitInfo::default()
            .semaphore(source.semaphore)
            .value(source.value)
            .stage_mask(vk::PipelineStageFlags2::COPY)];
        let signals = [vk::SemaphoreSubmitInfo::default()
            .semaphore(source.semaphore)
            .value(source.value + 1)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(self.commands)];
        let submit = vk::SubmitInfo2::default()
            .wait_semaphore_infos(&waits)
            .command_buffer_infos(&commands)
            .signal_semaphore_infos(&signals);
        // FFmpeg submits to the same queue under this lock.
        let _queues = self.shared.decoder_queues.lock();
        // SAFETY: the queue is the decoder thread's compute queue, submitted to only under
        // the lock held here, and the semaphore belongs to a frame the caller keeps locked.
        unsafe { raw.queue_submit2(self.shared.compute_queue, &[submit], vk::Fence::null()) }
            .map_err(vulkan_error("vkQueueSubmit2"))
    }
}

impl Drop for Copier {
    fn drop(&mut self) {
        if let Some(stalled) = self.stalled.take()
            && !stalled.finished(&self.shared.raw)
        {
            // The GPU may still run the copy, and a GPU that does not progress cannot be
            // waited for, so its frame, images and command buffer are left behind.
            tracing::warn!("leaving a stalled picture copy behind");
            std::mem::forget(stalled);
            return;
        }
        // SAFETY: no copy is pending, so the pool's command buffer is idle; destroying the
        // pool frees it.
        unsafe {
            self.shared
                .raw
                .destroy_command_pool(self.command_pool, None);
        }
    }
}

fn stalled_error() -> DecodeError {
    DecodeError::Gpu {
        step: "picture copy",
        message: format!("the GPU has not run it after {COPY_DEADLINE:?}"),
    }
}

/// What a copy needs of an FFmpeg frame, read while it is locked.
struct SourceImage {
    image: vk::Image,
    layout: vk::ImageLayout,
    semaphore: vk::Semaphore,
    value: u64,
}

impl SourceImage {
    fn read(frame: &ffi::AVVkFrame) -> Self {
        let [image, ..] = frame.img;
        let [layout, ..] = frame.layout;
        let [semaphore, ..] = frame.sem;
        let [value, ..] = frame.sem_value;
        Self {
            image: vk::Image::from_raw(image),
            layout: vk::ImageLayout::from_raw(layout),
            semaphore: vk::Semaphore::from_raw(semaphore),
            value,
        }
    }

    /// Records in `frame` the state the copy leaves the image in.
    fn publish(&self, frame: &mut ffi::AVVkFrame) {
        let [layout, ..] = &mut frame.layout;
        *layout = vk::ImageLayout::TRANSFER_SRC_OPTIMAL.as_raw();
        // FFmpeg 7 and 8 store `VkAccessFlags` here and FFmpeg 9 `VkAccessFlags2`, in which
        // the transfer-read bit has the same value.
        let [access, ..] = &mut frame.access;
        *access = TryFrom::try_from(vk::AccessFlags::TRANSFER_READ.as_raw()).unwrap_or(0);
        let [value, ..] = &mut frame.sem_value;
        *value = self.value + 1;
    }
}

/// Records the copy of the `visible` part of `source`'s two planes into the `[luma, chroma]`
/// images.
///
/// The destination images are overwritten whole, so their old contents are discarded.
/// They end in `SHADER_READ_ONLY_OPTIMAL`, where the renderer samples them, and the
/// semaphore signal the decoder thread waits for makes the writes available to the
/// renderer's next submission.
fn record_copy(
    raw: &ash::Device,
    commands: vk::CommandBuffer,
    source: &SourceImage,
    visible: Visible,
    destination: [vk::Image; 2],
) {
    // The source moves to a transfer layout once the decode has signalled.
    let [luma, chroma] = destination;
    let to_destination = |image| {
        image_barrier(image)
            .src_stage_mask(vk::PipelineStageFlags2::NONE)
            .src_access_mask(vk::AccessFlags2::NONE)
            .dst_stage_mask(vk::PipelineStageFlags2::COPY)
            .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
    };
    let to_transfer = [
        image_barrier(source.image)
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::NONE)
            .dst_stage_mask(vk::PipelineStageFlags2::COPY)
            .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
            .old_layout(source.layout)
            .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL),
        to_destination(luma),
        to_destination(chroma),
    ];
    let to_sampled = destination.map(|image| {
        image_barrier(image)
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::NONE)
            .dst_access_mask(vk::AccessFlags2::NONE)
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
    });
    // SAFETY: `commands` is recording, the images are valid, and the barriers leave each in
    // the layout its copy names: plane 0 of the NV12 source is compatible with `R8_UNORM`,
    // plane 1 with `R8G8_UNORM`, and each copy's region lies within its plane.
    unsafe {
        raw.cmd_pipeline_barrier2(
            commands,
            &vk::DependencyInfo::default().image_memory_barriers(&to_transfer),
        );
        raw.cmd_copy_image(
            commands,
            source.image,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            luma,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &[plane_copy(vk::ImageAspectFlags::PLANE_0, visible.luma())],
        );
        raw.cmd_copy_image(
            commands,
            source.image,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            chroma,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &[plane_copy(vk::ImageAspectFlags::PLANE_1, visible.chroma())],
        );
        raw.cmd_pipeline_barrier2(
            commands,
            &vk::DependencyInfo::default().image_memory_barriers(&to_sampled),
        );
    }
}

/// A barrier on the single colour subresource of `image`, which every queue family that
/// uses it shares concurrently.
fn image_barrier(image: vk::Image) -> vk::ImageMemoryBarrier2<'static> {
    vk::ImageMemoryBarrier2::default()
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        })
}

/// The copy of `region` of the source's plane `aspect` to the top-left corner of an image of
/// its size; a plane's offsets count its own samples, so chroma's are half luma's.
fn plane_copy(aspect: vk::ImageAspectFlags, region: Region) -> vk::ImageCopy {
    let Region {
        left,
        top,
        size: FrameSize { width, height },
    } = region;
    let layers = |aspect_mask| vk::ImageSubresourceLayers {
        aspect_mask,
        mip_level: 0,
        base_array_layer: 0,
        layer_count: 1,
    };
    vk::ImageCopy {
        src_subresource: layers(aspect),
        // The region lies within the frame, whose size is a `c_int`, so it fits an `i32`.
        src_offset: vk::Offset3D {
            x: left.cast_signed(),
            y: top.cast_signed(),
            z: 0,
        },
        dst_subresource: layers(vk::ImageAspectFlags::COLOR),
        dst_offset: vk::Offset3D::default(),
        extent: vk::Extent3D {
            width,
            height,
            depth: 1,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// A frame with eight columns and two rows to crop at the left and the top is copied
    /// from that origin, in chroma from half of it, and stops before the right and bottom
    /// crop.
    #[test]
    fn copy_starts_at_the_cropped_origin() -> googletest::Result<()> {
        // SAFETY: an `AVFrame` is plain data, for which all zeroes is a valid value.
        let mut frame: ffi::AVFrame = unsafe { std::mem::zeroed() };
        frame.width = 1936;
        frame.height = 1096;
        frame.crop_left = 8;
        frame.crop_top = 2;
        frame.crop_right = 8;
        frame.crop_bottom = 6;
        let visible = Visible::of(&frame)?;

        let luma = plane_copy(vk::ImageAspectFlags::PLANE_0, visible.luma());
        assert_that!(luma.src_offset, eq(vk::Offset3D { x: 8, y: 2, z: 0 }));
        assert_that!(luma.dst_offset, eq(vk::Offset3D::default()));
        assert_that!(
            luma.extent,
            eq(vk::Extent3D {
                width: 1920,
                height: 1088,
                depth: 1
            })
        );
        let chroma = plane_copy(vk::ImageAspectFlags::PLANE_1, visible.chroma());
        assert_that!(chroma.src_offset, eq(vk::Offset3D { x: 4, y: 1, z: 0 }));
        assert_that!(
            chroma.extent,
            eq(vk::Extent3D {
                width: 960,
                height: 544,
                depth: 1
            })
        );
        Ok(())
    }
}
