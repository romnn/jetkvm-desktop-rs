//! The images the decoder thread copies pictures into and the renderer samples.
//!
//! They come in sets of a luma and a chroma image, and each set has one holder at a time:
//! the decoder thread while it copies into the set, the frame slot, or the renderer while it
//! draws the set.
//! Dropping a set gives it back to its pool, from which the next copy of the same size takes
//! it again.

use std::sync::Arc;

use ash::vk;
use parking_lot::Mutex;
use wgpu::hal;

use super::{SharedVulkan, vulkan_error};
use crate::decode::ffmpeg::DecodeError;
use crate::frame::{FrameSize, PlaneTextures};

/// How a plane of a picture is stored.
#[derive(Clone, Copy)]
struct Layout {
    vulkan: vk::Format,
    wgpu: wgpu::TextureFormat,
    size: FrameSize,
}

/// Returns the layouts of the luma and chroma planes of a picture of `size`.
fn layouts(size: FrameSize) -> [Layout; 2] {
    [
        Layout {
            vulkan: vk::Format::R8_UNORM,
            wgpu: wgpu::TextureFormat::R8Unorm,
            size,
        },
        Layout {
            vulkan: vk::Format::R8G8_UNORM,
            wgpu: wgpu::TextureFormat::Rg8Unorm,
            size: size.chroma(),
        },
    ]
}

/// The sets no one holds.
#[derive(Clone, Default)]
pub(super) struct PlanePool {
    free: Arc<Mutex<Vec<Set>>>,
}

impl PlanePool {
    /// Takes a free set for pictures of `size`, or creates one, and lets go of free sets of
    /// other sizes.
    ///
    /// With one holder per set, a size never has more than three sets.
    pub(super) fn take(
        &self,
        shared: &Arc<SharedVulkan>,
        size: FrameSize,
    ) -> Result<PlaneSet, DecodeError> {
        let free = {
            let mut free = self.free.lock();
            free.retain(|set| set.images.size == size);
            free.pop()
        };
        let set = match free {
            Some(set) => set,
            None => Set {
                images: Arc::new(Images::new(shared, size)?),
                bind_group: None,
            },
        };
        Ok(PlaneSet {
            set,
            pool: self.clone(),
        })
    }
}

/// A set held by one holder, which goes back to its pool when dropped.
pub(super) struct PlaneSet {
    set: Set,
    pool: PlanePool,
}

/// A set's images, with the bind group the renderer samples them through once it made one.
struct Set {
    images: Arc<Images>,
    bind_group: Option<wgpu::BindGroup>,
}

impl PlaneSet {
    /// Returns the luma and chroma images.
    pub(super) fn images(&self) -> [vk::Image; 2] {
        self.set.images.planes.each_ref().map(|plane| plane.image)
    }

    /// Returns the bind group the renderer samples the set through, which `bind` makes from
    /// the set's textures the first time the renderer asks.
    ///
    /// The textures wrap the images for `wgpu` as sampled textures, which they are after
    /// every completed copy; `wgpu` only ever samples them.
    pub(super) fn bind_group(
        &mut self,
        device: &wgpu::Device,
        bind: impl FnOnce(&PlaneTextures) -> wgpu::BindGroup,
    ) -> Result<wgpu::BindGroup, DecodeError> {
        if let Some(bind_group) = &self.set.bind_group {
            return Ok(bind_group.clone());
        }
        let bind_group = bind(&import(&self.set.images, device)?);
        self.set.bind_group = Some(bind_group.clone());
        Ok(bind_group)
    }
}

impl Drop for PlaneSet {
    fn drop(&mut self) {
        let set = Set {
            images: Arc::clone(&self.set.images),
            bind_group: self.set.bind_group.take(),
        };
        self.pool.free.lock().push(set);
    }
}

/// A set's two images, destroyed once neither a set nor a `wgpu` texture refers to them.
struct Images {
    shared: Arc<SharedVulkan>,
    size: FrameSize,
    /// Luma, then chroma.
    planes: [PlaneImage; 2],
}

/// An image and its memory; null handles stand for what was not created.
#[derive(Default)]
struct PlaneImage {
    image: vk::Image,
    memory: vk::DeviceMemory,
}

impl Images {
    /// Creates the images for pictures of `size`, which the decoder thread's compute family
    /// writes and `wgpu`'s family samples.
    fn new(shared: &Arc<SharedVulkan>, size: FrameSize) -> Result<Self, DecodeError> {
        let mut images = Self {
            shared: Arc::clone(shared),
            size,
            planes: Default::default(),
        };
        let families = [shared.queues.compute, 0];
        let Self { shared, planes, .. } = &mut images;
        for (plane, layout) in planes.iter_mut().zip(layouts(size)) {
            let info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(layout.vulkan)
                .extent(vk::Extent3D {
                    width: layout.size.width,
                    height: layout.size.height,
                    depth: 1,
                })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED)
                .sharing_mode(vk::SharingMode::CONCURRENT)
                .queue_family_indices(&families)
                .initial_layout(vk::ImageLayout::UNDEFINED);
            // SAFETY: the device is valid and the two families are distinct, as the queue
            // plan keeps the compute family outside family 0.
            plane.image = unsafe { shared.raw.create_image(&info, None) }
                .map_err(vulkan_error("vkCreateImage"))?;
            // SAFETY: the image was just created.
            let requirements = unsafe { shared.raw.get_image_memory_requirements(plane.image) };
            let memory_type = device_local_type(&shared.memory, requirements.memory_type_bits)
                .ok_or_else(|| vulkan_error("vkAllocateMemory")(vk::Result::ERROR_UNKNOWN))?;
            let allocate = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(memory_type);
            // SAFETY: the allocation has the size and a type the image requires.
            plane.memory = unsafe { shared.raw.allocate_memory(&allocate, None) }
                .map_err(vulkan_error("vkAllocateMemory"))?;
            // SAFETY: the memory is unbound and fits the image.
            unsafe { shared.raw.bind_image_memory(plane.image, plane.memory, 0) }
                .map_err(vulkan_error("vkBindImageMemory"))?;
        }
        Ok(images)
    }
}

impl Drop for Images {
    fn drop(&mut self) {
        for PlaneImage { image, memory } in &self.planes {
            // SAFETY: no GPU work uses the image any more: a copy into it finished before
            // its set went to the next holder, and `wgpu` lets go of it only after the last
            // submission that sampled it.
            // Destroying null handles does nothing.
            unsafe {
                self.shared.raw.destroy_image(*image, None);
                self.shared.raw.free_memory(*memory, None);
            }
        }
    }
}

/// Returns the first device-local memory type among `allowed`, a bit per type.
fn device_local_type(memory: &vk::PhysicalDeviceMemoryProperties, allowed: u32) -> Option<u32> {
    (0_u32..)
        .zip(memory.memory_types_as_slice())
        .find(|(index, kind)| {
            allowed & (1 << index) != 0
                && kind
                    .property_flags
                    .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
        })
        .map(|(index, _)| index)
}

/// Wraps `images` as `wgpu` textures in the sampled state, each keeping the images alive.
fn import(images: &Arc<Images>, device: &wgpu::Device) -> Result<PlaneTextures, DecodeError> {
    let wrong_device = || DecodeError::Gpu {
        step: "vulkan_device",
        message: "the picture was decoded on another device".into(),
    };
    if *device != images.shared.device {
        return Err(wrong_device());
    }
    let [luma, chroma] = layouts(images.size).map(descriptor);
    let [luma_image, chroma_image] = images.planes.each_ref().map(|plane| plane.image);
    // The HAL guard ends before `create_texture_from_hal` takes the device again.
    let (luma_texture, chroma_texture) = {
        // SAFETY: the images are only wrapped, on the device they were created on.
        let hal_device = unsafe { device.as_hal::<hal::api::Vulkan>() }.ok_or_else(wrong_device)?;
        let wrap = |image: vk::Image, descriptor: &wgpu::TextureDescriptor<'_>| {
            let owner = Arc::clone(images);
            // `wgpu` calls this once it destroyed the texture, which then lets go of the
            // images.
            // ast-grep-ignore: no-explicit-drop
            let release: hal::DropCallback = Box::new(move || drop(owner));
            let hal_descriptor = hal::TextureDescriptor {
                label: descriptor.label,
                size: descriptor.size,
                mip_level_count: descriptor.mip_level_count,
                sample_count: descriptor.sample_count,
                dimension: descriptor.dimension,
                format: descriptor.format,
                usage: wgpu::TextureUses::RESOURCE,
                memory_flags: hal::MemoryFlags::empty(),
                view_formats: Vec::new(),
            };
            // SAFETY: the image was created as the descriptor says, without a mutable
            // format, and stays valid until the callback runs, as the callback holds the
            // images; the memory stays theirs.
            unsafe {
                hal_device.texture_from_raw(
                    image,
                    &hal_descriptor,
                    Some(release),
                    hal::vulkan::TextureMemory::External,
                )
            }
        };
        (wrap(luma_image, &luma), wrap(chroma_image, &chroma))
    };
    let adopt = |texture: hal::vulkan::Texture, descriptor: &wgpu::TextureDescriptor<'_>| {
        // SAFETY: the texture was made from this device's image as `descriptor` says, and a
        // set reaches the renderer only after a copy wrote every texel and left the image
        // in `SHADER_READ_ONLY_OPTIMAL`, the layout of the sampled state.
        unsafe {
            device.create_texture_from_hal::<hal::api::Vulkan>(
                texture,
                descriptor,
                wgpu::TextureUses::RESOURCE,
            )
        }
    };
    Ok(PlaneTextures {
        luma: adopt(luma_texture, &luma),
        chroma: adopt(chroma_texture, &chroma),
    })
}

/// Describes a sampled texture of `layout`.
fn descriptor(layout: Layout) -> wgpu::TextureDescriptor<'static> {
    wgpu::TextureDescriptor {
        label: Some("decoded plane"),
        size: wgpu::Extent3d {
            width: layout.size.width,
            height: layout.size.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: layout.wgpu,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    }
}
