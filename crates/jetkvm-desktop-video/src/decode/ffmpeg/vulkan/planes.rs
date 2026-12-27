//! The images the decoder thread copies pictures into and the renderer samples.
//!
//! They come in sets of a luma and a chroma image, and the decoder thread owns every set.
//! A picture is two `wgpu` textures that refer to the set it was copied into, and that `wgpu` keeps
//! until the GPU has finished the draws.
//! The next copy of the same size takes a set that nothing else refers to.
//!
//! So the thread that draws lets go of a picture without a lock, and while there is a decoder,
//! it alone destroys the sets, in a driver call that may never return.

use std::sync::Arc;

use ash::vk;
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

/// The sets of images of one decoder thread.
#[derive(Default)]
pub(super) struct PlanePool {
    sets: Vec<Arc<PlaneSet>>,
}

impl PlanePool {
    /// Returns a set for pictures of `size` that no one refers to, creating one when there is
    /// none, and destroys such sets of other sizes.
    ///
    /// The decoder copies into one set while the frame slot refers to another and the renderer
    /// to a third, so a size mostly has three.
    /// It has a fourth when the renderer takes a new picture and still holds the last one.
    pub(super) fn take(
        &mut self,
        shared: &Arc<SharedVulkan>,
        size: FrameSize,
    ) -> Result<Arc<PlaneSet>, DecodeError> {
        self.sets
            .retain_mut(|set| set.size == size || !is_free(set));
        for set in &mut self.sets {
            if set.size == size && is_free(set) {
                return Ok(Arc::clone(set));
            }
        }
        let set = Arc::new(PlaneSet::new(shared, size)?);
        self.sets.push(Arc::clone(&set));
        Ok(set)
    }
}

/// Whether nothing but the pool refers to `set`.
fn is_free(set: &mut Arc<PlaneSet>) -> bool {
    Arc::get_mut(set).is_some()
}

/// The two images a picture is copied into, destroyed once nothing refers to them.
pub(super) struct PlaneSet {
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

impl PlaneSet {
    /// Creates the images for pictures of `size`, which the decoder thread's compute family
    /// writes and `wgpu`'s family samples.
    fn new(shared: &Arc<SharedVulkan>, size: FrameSize) -> Result<Self, DecodeError> {
        let mut set = Self {
            shared: Arc::clone(shared),
            size,
            planes: Default::default(),
        };
        let families = [shared.queues.compute, 0];
        let Self { shared, planes, .. } = &mut set;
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
        Ok(set)
    }

    /// Returns the luma and chroma images.
    pub(super) fn images(&self) -> [vk::Image; 2] {
        self.planes.each_ref().map(|plane| plane.image)
    }
}

impl Drop for PlaneSet {
    fn drop(&mut self) {
        for PlaneImage { image, memory } in &self.planes {
            // SAFETY: no GPU work uses the image any more: a copy into it refers to the set
            // until it has finished, and `wgpu` until the last submission that sampled it has.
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

/// Wraps the images of `set` as `wgpu` textures in the sampled state, which they are in after
/// every completed copy; each texture refers to the set for as long as `wgpu` uses it.
///
/// # Errors
///
/// Returns [`DecodeError::Gpu`] when the device is not one of Vulkan.
/// `wgpu` returns no error of its own here, but panics, as for any that nobody handles.
pub(super) fn import(set: &Arc<PlaneSet>) -> Result<PlaneTextures, DecodeError> {
    let device = &set.shared.device;
    let [luma, chroma] = layouts(set.size).map(descriptor);
    let [luma_image, chroma_image] = set.images();
    // The HAL guard ends before `create_texture_from_hal` takes the device again.
    let (luma_texture, chroma_texture) = {
        // SAFETY: the images are only wrapped, on the device they were created on.
        let hal_device =
            unsafe { device.as_hal::<hal::api::Vulkan>() }.ok_or_else(|| DecodeError::Gpu {
                step: "vulkan_device",
                message: "the graphics device does not use Vulkan".into(),
            })?;
        let wrap = |image: vk::Image, descriptor: &wgpu::TextureDescriptor<'_>| {
            let owner = Arc::clone(set);
            // `wgpu` calls this once it destroyed the texture, which then lets go of the set.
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
            // format, and stays valid until the callback runs, as the callback refers to the
            // set; the memory stays the set's.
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
