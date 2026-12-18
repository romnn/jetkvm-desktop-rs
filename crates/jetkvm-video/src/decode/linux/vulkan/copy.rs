//! The render thread's copy of each decoded picture into the textures it samples.
//!
//! The copy runs on `wgpu`'s own queue, recorded and submitted on the render thread, the
//! only thread that submits to that queue, so the copy, its barriers and the render pass
//! that samples the result are ordered on one queue.

use std::collections::VecDeque;
use std::sync::Arc;

use ash::vk::{self, Handle as _};
use ffmpeg_sys_next as ffi;
use wgpu::hal;

use super::{GpuPicture, SharedVulkan, frames_context, vulkan_error};
use crate::decode::linux::DecodeError;
use crate::frame::{FrameSize, PlaneTextures};

/// Copies decoded pictures into textures the renderer samples.
///
/// Every texture it creates, and every texture it copies into, is in
/// `SHADER_READ_ONLY_OPTIMAL` between its submissions, which is the state `wgpu` tracks
/// for them.
pub(crate) struct GpuCopier {
    shared: Arc<SharedVulkan>,
    command_pool: vk::CommandPool,
    /// Submissions the GPU may still run, oldest first.
    in_flight: VecDeque<Submission>,
    /// Command buffers whose submissions finished, ready to record again.
    idle: Vec<Recorder>,
}

/// A command buffer and the fence that signals when its submission finished.
struct Recorder {
    commands: vk::CommandBuffer,
    fence: vk::Fence,
}

/// A submitted copy, owning what it reads and writes until the GPU has finished it.
struct Submission {
    recorder: Recorder,
    /// The picture copied from, which FFmpeg may not reuse before the copy ends; `None`
    /// for the submission that readies new textures.
    #[expect(
        dead_code,
        reason = "held, never read: it keeps FFmpeg's frame from reuse until the copy ran"
    )]
    source: Option<GpuPicture>,
    #[expect(
        dead_code,
        reason = "held, never read: it keeps the textures from destruction until the copy ran"
    )]
    destination: PlaneTextures,
}

impl GpuCopier {
    /// Prepares to copy pictures of the device `picture` was decoded on.
    pub(crate) fn new(picture: &GpuPicture) -> Result<Self, DecodeError> {
        let shared = Arc::clone(&picture.shared);
        let info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(0)
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        // SAFETY: the device is valid, and family 0 is `wgpu`'s, whose queue copies run on.
        let command_pool = unsafe { shared.raw.create_command_pool(&info, None) }
            .map_err(vulkan_error("vkCreateCommandPool"))?;
        Ok(Self {
            shared,
            command_pool,
            in_flight: VecDeque::new(),
            idle: Vec::new(),
        })
    }

    /// Creates the textures for pictures of `size`, ready to be sampled.
    pub(crate) fn create_planes(
        &mut self,
        device: &wgpu::Device,
        size: FrameSize,
    ) -> Result<PlaneTextures, DecodeError> {
        let max_dimension = device.limits().max_texture_dimension_2d;
        if size.width == 0
            || size.height == 0
            || size.width > max_dimension
            || size.height > max_dimension
        {
            return Err(DecodeError::Gpu {
                step: "vkCreateImage",
                message: format!("{}x{} exceeds the texture limits", size.width, size.height),
            });
        }
        let luma = PlaneImage::new(&self.shared, size.width, size.height, vk::Format::R8_UNORM)?;
        let chroma = match PlaneImage::new(
            &self.shared,
            size.width.div_ceil(2),
            size.height.div_ceil(2),
            vk::Format::R8G8_UNORM,
        ) {
            Ok(chroma) => chroma,
            Err(err) => {
                luma.destroy(&self.shared);
                return Err(err);
            }
        };

        // Ready both images for sampling before `wgpu` learns of them in that state.
        let readied = self.record(|raw, commands| {
            let barriers = [luma.image, chroma.image].map(|image| {
                image_barrier(image)
                    .src_stage_mask(vk::PipelineStageFlags2::NONE)
                    .src_access_mask(vk::AccessFlags2::NONE)
                    .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                    .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            });
            // SAFETY: `commands` is recording and both images are valid.
            unsafe {
                raw.cmd_pipeline_barrier2(
                    commands,
                    &vk::DependencyInfo::default().image_memory_barriers(&barriers),
                );
            }
            Ok(SubmitWaits::default())
        });
        let recorder = match readied {
            Ok(recorder) => recorder,
            Err(err) => {
                luma.destroy(&self.shared);
                chroma.destroy(&self.shared);
                return Err(err);
            }
        };
        let destination = PlaneTextures {
            luma: luma.into_texture(
                device,
                size.width,
                size.height,
                wgpu::TextureFormat::R8Unorm,
            )?,
            chroma: chroma.into_texture(
                device,
                size.width.div_ceil(2),
                size.height.div_ceil(2),
                wgpu::TextureFormat::Rg8Unorm,
            )?,
        };
        self.in_flight.push_back(Submission {
            recorder,
            source: None,
            destination: destination.clone(),
        });
        Ok(destination)
    }

    /// Copies `picture` into `destination`, which `create_planes` made for its size.
    ///
    /// The copy waits on the GPU until FFmpeg has decoded the picture, and FFmpeg's next
    /// use of the picture waits until the copy has read it.
    pub(crate) fn copy(
        &mut self,
        picture: GpuPicture,
        destination: &PlaneTextures,
    ) -> Result<(), DecodeError> {
        let luma = raw_image(&destination.luma)?;
        let chroma = raw_image(&destination.chroma)?;
        let frame = picture.frame.get();
        let frames = frames_context(frame)?.as_ptr();
        // SAFETY: `picture` keeps the frames context alive, and a Vulkan frames context's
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
        let vk_frame = frame.data.first().copied().unwrap_or(std::ptr::null_mut());
        #[expect(
            clippy::cast_ptr_alignment,
            reason = "FFmpeg allocates the AVVkFrame behind data[0] with its own alignment"
        )]
        let vk_frame = vk_frame.cast::<ffi::AVVkFrame>();

        // FFmpeg's contract: read and update a frame's layout and semaphore value only
        // while it is locked, and submit work on it before unlocking.
        // SAFETY: `picture` holds a reference to the frame, so the frame and its frames
        // context stay alive, and every lock is paired with the unlock below.
        unsafe { lock_frame(frames, vk_frame) };
        // SAFETY: the frame is locked, so FFmpeg's decoder thread does not touch it.
        let source = unsafe { SourceImage::read(&*vk_frame) };
        let size = picture.size;
        let recorded = self.record(|raw, commands| {
            record_copy(raw, commands, &source, size, [luma, chroma]);
            Ok(SubmitWaits {
                semaphore: source.semaphore,
                value: source.value,
            })
        });
        if recorded.is_ok() {
            // SAFETY: the frame is still locked and the copy that moved it to
            // `TRANSFER_SRC_OPTIMAL` and signals `value + 1` is submitted.
            unsafe { source.publish(&mut *vk_frame) };
        }
        // SAFETY: balances the lock above.
        unsafe { unlock_frame(frames, vk_frame) };

        self.in_flight.push_back(Submission {
            recorder: recorded?,
            source: Some(picture),
            destination: destination.clone(),
        });
        Ok(())
    }

    /// Records a command buffer with `record` and submits it on `wgpu`'s queue, returning
    /// the recorder that now belongs to the submission.
    fn record(
        &mut self,
        record: impl FnOnce(&ash::Device, vk::CommandBuffer) -> Result<SubmitWaits, DecodeError>,
    ) -> Result<Recorder, DecodeError> {
        self.retire_finished()?;
        let recorder = match self.idle.pop() {
            Some(recorder) => recorder,
            None => self.new_recorder()?,
        };
        match self.submit(&recorder, record) {
            Ok(()) => Ok(recorder),
            Err(err) => {
                // A recorder that was not submitted is idle again, its fence unsignalled.
                self.idle.push(recorder);
                Err(err)
            }
        }
    }

    fn submit(
        &self,
        recorder: &Recorder,
        record: impl FnOnce(&ash::Device, vk::CommandBuffer) -> Result<SubmitWaits, DecodeError>,
    ) -> Result<(), DecodeError> {
        let raw = &self.shared.raw;
        let begin = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: the command buffer is idle: new, or its last submission finished.
        unsafe { raw.begin_command_buffer(recorder.commands, &begin) }
            .map_err(vulkan_error("vkBeginCommandBuffer"))?;
        let waits = record(raw, recorder.commands)?;
        // SAFETY: the command buffer is recording.
        unsafe { raw.end_command_buffer(recorder.commands) }
            .map_err(vulkan_error("vkEndCommandBuffer"))?;

        let wait_infos: Vec<vk::SemaphoreSubmitInfo<'_>> = waits
            .wait()
            .map(|(semaphore, value)| {
                vk::SemaphoreSubmitInfo::default()
                    .semaphore(semaphore)
                    .value(value)
                    .stage_mask(vk::PipelineStageFlags2::COPY)
            })
            .collect();
        let signal_infos: Vec<vk::SemaphoreSubmitInfo<'_>> = waits
            .wait()
            .map(|(semaphore, value)| {
                vk::SemaphoreSubmitInfo::default()
                    .semaphore(semaphore)
                    .value(value + 1)
                    .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            })
            .collect();
        let command_infos =
            [vk::CommandBufferSubmitInfo::default().command_buffer(recorder.commands)];
        let submit = vk::SubmitInfo2::default()
            .wait_semaphore_infos(&wait_infos)
            .command_buffer_infos(&command_infos)
            .signal_semaphore_infos(&signal_infos);
        // SAFETY: the queue is `wgpu`'s, which only the render thread, running this,
        // submits to; the fence is unsignalled and the semaphore belongs to a frame this
        // copier's caller keeps locked.
        unsafe { raw.queue_submit2(self.shared.graphics_queue, &[submit], recorder.fence) }
            .map_err(vulkan_error("vkQueueSubmit2"))
    }

    fn new_recorder(&self) -> Result<Recorder, DecodeError> {
        let raw = &self.shared.raw;
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(self.command_pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        // SAFETY: the pool is valid and used by this thread only.
        let commands = unsafe { raw.allocate_command_buffers(&info) }
            .map_err(vulkan_error("vkAllocateCommandBuffers"))?
            .into_iter()
            .next()
            .ok_or_else(|| vulkan_error("vkAllocateCommandBuffers")(vk::Result::ERROR_UNKNOWN))?;
        // SAFETY: the device is valid.
        let fence = unsafe { raw.create_fence(&vk::FenceCreateInfo::default(), None) }
            .map_err(vulkan_error("vkCreateFence"));
        match fence {
            Ok(fence) => Ok(Recorder { commands, fence }),
            Err(err) => {
                // SAFETY: the command buffer was never submitted.
                unsafe { raw.free_command_buffers(self.command_pool, &[commands]) };
                Err(err)
            }
        }
    }

    /// Releases the submissions the GPU has finished, without waiting for the others.
    fn retire_finished(&mut self) -> Result<(), DecodeError> {
        let raw = &self.shared.raw;
        while let Some(oldest) = self.in_flight.front() {
            // SAFETY: the fence is valid and belongs to a submitted command buffer.
            let finished = unsafe { raw.get_fence_status(oldest.recorder.fence) }
                .map_err(vulkan_error("vkGetFenceStatus"))?;
            if !finished {
                break;
            }
            let Some(Submission { recorder, .. }) = self.in_flight.pop_front() else {
                break;
            };
            // SAFETY: the fence's submission finished, so the fence and its command buffer
            // are idle.
            unsafe { raw.reset_fences(&[recorder.fence]) }
                .map_err(vulkan_error("vkResetFences"))?;
            self.idle.push(recorder);
        }
        Ok(())
    }
}

impl Drop for GpuCopier {
    fn drop(&mut self) {
        let raw = &self.shared.raw;
        let fences: Vec<vk::Fence> = self
            .in_flight
            .iter()
            .map(|submission| submission.recorder.fence)
            .collect();
        // The submissions own pictures and textures the GPU may still use, so they end
        // only after their fences.
        if !fences.is_empty()
            // SAFETY: the fences are valid and belong to submitted command buffers.
            && let Err(err) = unsafe { raw.wait_for_fences(&fences, true, u64::MAX) }
        {
            tracing::warn!(%err, "waiting for picture copies failed");
        }
        for Recorder { fence, .. } in self.idle.drain(..).chain(
            self.in_flight
                .drain(..)
                .map(|submission| submission.recorder),
        ) {
            // SAFETY: no submission is pending on the fence any more.
            unsafe { raw.destroy_fence(fence, None) };
        }
        // SAFETY: every command buffer of the pool is idle; destroying the pool frees them.
        unsafe { raw.destroy_command_pool(self.command_pool, None) };
    }
}

/// The semaphore a copy waits on at `value` and signals at `value + 1`, if any.
#[derive(Default)]
struct SubmitWaits {
    semaphore: vk::Semaphore,
    value: u64,
}

impl SubmitWaits {
    fn wait(&self) -> impl Iterator<Item = (vk::Semaphore, u64)> {
        (self.semaphore != vk::Semaphore::null())
            .then_some((self.semaphore, self.value))
            .into_iter()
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
        if self.semaphore != vk::Semaphore::null() {
            let [value, ..] = &mut frame.sem_value;
            *value = self.value + 1;
        }
    }
}

/// Records the copy of `source`'s two planes into the `[luma, chroma]` images.
fn record_copy(
    raw: &ash::Device,
    commands: vk::CommandBuffer,
    source: &SourceImage,
    size: FrameSize,
    destination: [vk::Image; 2],
) {
    // The source moves to a transfer layout once the decode has signalled; each
    // destination waits for the last render pass that sampled it.
    let to_transfer = [image_barrier(source.image)
        .src_stage_mask(vk::PipelineStageFlags2::COPY)
        .src_access_mask(vk::AccessFlags2::NONE)
        .dst_stage_mask(vk::PipelineStageFlags2::COPY)
        .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
        .old_layout(source.layout)
        .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)]
    .into_iter()
    .chain(destination.map(|image| {
        image_barrier(image)
            .src_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
            .src_access_mask(vk::AccessFlags2::NONE)
            .dst_stage_mask(vk::PipelineStageFlags2::COPY)
            .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .old_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
    }))
    .collect::<Vec<_>>();
    let [luma, chroma] = destination;
    let chroma_size = FrameSize {
        width: size.width.div_ceil(2),
        height: size.height.div_ceil(2),
    };
    let to_sampled = destination.map(|image| {
        image_barrier(image)
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
            .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
    });
    // SAFETY: `commands` is recording, the images are valid, and the barriers leave each in
    // the layout its copy names: plane 0 of the NV12 source is compatible with `R8_UNORM`,
    // plane 1 with `R8G8_UNORM`.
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
            &[plane_copy(vk::ImageAspectFlags::PLANE_0, size)],
        );
        raw.cmd_copy_image(
            commands,
            source.image,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            chroma,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &[plane_copy(vk::ImageAspectFlags::PLANE_1, chroma_size)],
        );
        raw.cmd_pipeline_barrier2(
            commands,
            &vk::DependencyInfo::default().image_memory_barriers(&to_sampled),
        );
    }
}

/// A barrier on the single colour subresource of `image`, used by one queue family.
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

fn plane_copy(aspect: vk::ImageAspectFlags, size: FrameSize) -> vk::ImageCopy {
    let layers = |aspect_mask| vk::ImageSubresourceLayers {
        aspect_mask,
        mip_level: 0,
        base_array_layer: 0,
        layer_count: 1,
    };
    vk::ImageCopy {
        src_subresource: layers(aspect),
        src_offset: vk::Offset3D::default(),
        dst_subresource: layers(vk::ImageAspectFlags::COLOR),
        dst_offset: vk::Offset3D::default(),
        extent: vk::Extent3D {
            width: size.width,
            height: size.height,
            depth: 1,
        },
    }
}

/// Returns the Vulkan image behind a texture this copier created.
fn raw_image(texture: &wgpu::Texture) -> Result<vk::Image, DecodeError> {
    // SAFETY: the image is only read as a handle, while `texture` keeps it alive.
    let hal_texture = unsafe { texture.as_hal::<hal::api::Vulkan>() };
    hal_texture
        // SAFETY: as above.
        .map(|texture| unsafe { texture.raw_handle() })
        .ok_or_else(|| DecodeError::Gpu {
            step: "vulkan_texture",
            message: "the texture is not a vulkan texture".into(),
        })
}

/// A device-local image for one plane, with its own memory, not yet handed to `wgpu`.
struct PlaneImage {
    image: vk::Image,
    memory: vk::DeviceMemory,
}

impl PlaneImage {
    fn new(
        shared: &SharedVulkan,
        width: u32,
        height: u32,
        format: vk::Format,
    ) -> Result<Self, DecodeError> {
        let raw = &shared.raw;
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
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
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: the device is valid and `info` describes a plain 2D image.
        let image =
            unsafe { raw.create_image(&info, None) }.map_err(vulkan_error("vkCreateImage"))?;
        let allocated = allocate_memory(shared, image);
        match allocated {
            Ok(memory) => Ok(Self { image, memory }),
            Err(err) => {
                // SAFETY: the image was just created and is used by nothing.
                unsafe { raw.destroy_image(image, None) };
                Err(err)
            }
        }
    }

    /// Destroys an image that was never submitted or handed to `wgpu`.
    fn destroy(self, shared: &SharedVulkan) {
        // SAFETY: nothing uses the image or its memory.
        unsafe {
            shared.raw.destroy_image(self.image, None);
            shared.raw.free_memory(self.memory, None);
        }
    }

    /// Hands the image and its memory to `wgpu`, which frees them with the texture.
    fn into_texture(
        self,
        device: &wgpu::Device,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> Result<wgpu::Texture, DecodeError> {
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let hal_descriptor = hal::TextureDescriptor {
            label: Some("video plane"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUses::RESOURCE | wgpu::TextureUses::COPY_DST,
            memory_flags: hal::MemoryFlags::empty(),
            view_formats: Vec::new(),
        };
        let hal_texture = {
            // SAFETY: the device is only used to wrap the image.
            let Some(hal_device) = (unsafe { device.as_hal::<hal::api::Vulkan>() }) else {
                return Err(DecodeError::Gpu {
                    step: "vulkan_device",
                    message: "the wgpu device is not a vulkan device".into(),
                });
            };
            // SAFETY: the image was created on this device as `hal_descriptor` describes,
            // and `wgpu` takes ownership of it and of its dedicated memory.
            unsafe {
                hal_device.texture_from_raw(
                    self.image,
                    &hal_descriptor,
                    None,
                    hal::vulkan::TextureMemory::Dedicated(self.memory),
                )
            }
        };
        let descriptor = wgpu::TextureDescriptor {
            label: Some("video plane"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        };
        // SAFETY: the texture belongs to this device and matches `descriptor`.
        // The submission that moves it to `SHADER_READ_ONLY_OPTIMAL`, the layout
        // `RESOURCE` stands for, is already on `wgpu`'s queue, ahead of anything `wgpu`
        // submits.
        Ok(unsafe {
            device.create_texture_from_hal::<hal::api::Vulkan>(
                hal_texture,
                &descriptor,
                wgpu::TextureUses::RESOURCE,
            )
        })
    }
}

/// Allocates and binds device-local memory for `image`.
fn allocate_memory(
    shared: &SharedVulkan,
    image: vk::Image,
) -> Result<vk::DeviceMemory, DecodeError> {
    let raw = &shared.raw;
    // SAFETY: the image is valid.
    let requirements = unsafe { raw.get_image_memory_requirements(image) };
    let properties = {
        // SAFETY: the device's instance and physical device stay valid while it lives.
        let Some(hal_device) = (unsafe { shared.device.as_hal::<hal::api::Vulkan>() }) else {
            return Err(DecodeError::Gpu {
                step: "vulkan_device",
                message: "the wgpu device is not a vulkan device".into(),
            });
        };
        // SAFETY: as above.
        unsafe {
            hal_device
                .shared_instance()
                .raw_instance()
                .get_physical_device_memory_properties(hal_device.raw_physical_device())
        }
    };
    let memory_type = properties
        .memory_types_as_slice()
        .iter()
        .zip(0_u32..)
        .find(|(memory_type, index)| {
            requirements.memory_type_bits & (1 << index) != 0
                && memory_type
                    .property_flags
                    .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
        })
        .map(|(_, index)| index)
        .ok_or_else(|| DecodeError::Gpu {
            step: "vkAllocateMemory",
            message: "no device-local memory for a video plane".into(),
        })?;
    let info = vk::MemoryAllocateInfo::default()
        .allocation_size(requirements.size)
        .memory_type_index(memory_type);
    // SAFETY: the size and type come from the image's requirements.
    let memory =
        unsafe { raw.allocate_memory(&info, None) }.map_err(vulkan_error("vkAllocateMemory"))?;
    // SAFETY: the memory satisfies the image's requirements and neither is bound yet.
    if let Err(err) = unsafe { raw.bind_image_memory(image, memory, 0) } {
        // SAFETY: the memory was just allocated and is bound to nothing.
        unsafe { raw.free_memory(memory, None) };
        return Err(vulkan_error("vkBindImageMemory")(err));
    }
    Ok(memory)
}
