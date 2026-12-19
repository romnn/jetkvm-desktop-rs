//! The wgpu pass that draws a decoded frame.
//!
//! The renderer knows nothing about windows: the app creates the device and the surface,
//! uploads each new frame, and records the draw into its own render pass.

use wgpu::util::DeviceExt as _;

use crate::decode::{DecodeError, platform};
use crate::frame::{
    ColorMatrix, ColorSpace, DecodedFrame, FrameSize, Nv12, Picture, Plane, PlaneTextures,
};

/// A rectangle of the render target, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub width: f32,
    /// Height.
    pub height: f32,
}

impl Viewport {
    /// Returns the largest rectangle of `frame`'s aspect ratio centred in a target of
    /// `target_width` by `target_height` pixels.
    #[must_use]
    pub fn fit(frame: FrameSize, target_width: f32, target_height: f32) -> Self {
        let frame_width = f64::from(frame.width.max(1));
        let frame_height = f64::from(frame.height.max(1));
        let scale =
            (f64::from(target_width) / frame_width).min(f64::from(target_height) / frame_height);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "pixel sizes fit an f32 comfortably"
        )]
        let (width, height) = ((frame_width * scale) as f32, (frame_height * scale) as f32);
        Self {
            x: ((target_width - width) / 2.0).floor(),
            y: ((target_height - height) / 2.0).floor(),
            width: width.round(),
            height: height.round(),
        }
    }

    /// Returns where `(x, y)` lies in the viewport, as fractions from `0.0` to `1.0` per
    /// axis, or `None` when it lies outside or the viewport is empty.
    #[must_use]
    pub fn fraction_at(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        if self.width <= 0.0 || self.height <= 0.0 {
            return None;
        }
        let fraction_x = (x - f64::from(self.x)) / f64::from(self.width);
        let fraction_y = (y - f64::from(self.y)) / f64::from(self.height);
        let inside = (0.0..=1.0).contains(&fraction_x) && (0.0..=1.0).contains(&fraction_y);
        inside.then_some((fraction_x, fraction_y))
    }
}

/// Draws decoded frames.
pub struct VideoRenderer {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    conversion: wgpu::Buffer,
    color_space: ColorSpace,
    /// The textures drawn, once a picture was uploaded.
    planes: Option<Planes>,
    /// Copies pictures from the decoder's GPU memory, made for the first such picture.
    copier: Option<platform::GpuCopier>,
}

/// The textures of the picture drawn, with the bind group that samples them.
struct Planes {
    size: FrameSize,
    source: Source,
    textures: PlaneTextures,
    bind_group: wgpu::BindGroup,
}

/// Where a picture's textures get their pixels from, which decides how they were made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// Uploaded from host memory.
    Host,
    /// Copied on the GPU by the platform's copier, into textures it readied for its copies.
    Gpu,
}

impl Planes {
    /// Whether the textures take a picture of `size` from `source`.
    fn fits(&self, size: FrameSize, source: Source) -> bool {
        self.size == size && self.source == source
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Conversion {
    red: [f32; 4],
    green: [f32; 4],
    blue: [f32; 4],
}

impl VideoRenderer {
    /// Creates the pipeline for a render target of `target_format`.
    ///
    /// The target should not be an sRGB format: decoded video is already gamma-encoded.
    #[must_use]
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("video.wgsl"));
        let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video"),
            entries: &[
                texture_entry(0),
                texture_entry(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("video"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("video"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vertex_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fragment_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(target_format.into())],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("video"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        let initial_color_space = ColorSpace {
            matrix: ColorMatrix::Bt709,
            full_range: false,
        };
        let conversion = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("video conversion"),
            contents: bytemuck::bytes_of(&conversion_for(initial_color_space)),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        Self {
            pipeline,
            layout,
            sampler,
            conversion,
            color_space: initial_color_space,
            planes: None,
            copier: None,
        }
    }

    /// Returns the size of the picture drawn, once one has been uploaded.
    #[must_use]
    pub fn frame_size(&self) -> Option<FrameSize> {
        self.planes.as_ref().map(|planes| planes.size)
    }

    /// Prepares `frame` as the picture to draw.
    ///
    /// A picture in host memory is uploaded at once.
    /// A picture in the decoder's GPU memory is copied on the GPU, on the queue the next
    /// draw is submitted to, and stays referenced until that copy has run.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] when the GPU copy cannot be recorded or submitted; the
    /// previous picture stays.
    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: DecodedFrame,
    ) -> Result<(), DecodeError> {
        let size = frame.size();
        let max_dimension = device.limits().max_texture_dimension_2d;
        if size.width == 0
            || size.height == 0
            || size.width > max_dimension
            || size.height > max_dimension
        {
            return Ok(());
        }
        let color_space = frame.color_space();
        let uploaded = match frame.picture {
            Picture::Host(picture) => {
                if !self
                    .planes
                    .as_ref()
                    .is_some_and(|planes| planes.fits(size, Source::Host))
                {
                    let textures = plane_textures(device, size);
                    self.planes = Some(self.planes_for(device, size, Source::Host, textures));
                }
                if let Some(planes) = &self.planes {
                    let Nv12 { luma, chroma } = picture.nv12();
                    write_plane(queue, &planes.textures.luma, &luma, size.width);
                    write_plane(
                        queue,
                        &planes.textures.chroma,
                        &chroma,
                        size.width.div_ceil(2),
                    );
                }
                Ok(())
            }
            Picture::Gpu(picture) => {
                let mut copier = match self.copier.take() {
                    Some(copier) => copier,
                    None => platform::GpuCopier::new(&picture)?,
                };
                let result = self.copy_on_gpu(device, queue, &mut copier, picture, size);
                self.copier = Some(copier);
                result
            }
        };
        if uploaded.is_ok() && color_space != self.color_space {
            let conversion = conversion_for(color_space);
            queue.write_buffer(&self.conversion, 0, bytemuck::bytes_of(&conversion));
            self.color_space = color_space;
        }
        uploaded
    }

    /// Releases the GPU copies that have run, with the decoder's pictures they held; call
    /// it once per frame.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] when the copies' state cannot be read.
    pub fn release_finished_copies(&mut self) -> Result<(), DecodeError> {
        self.copier
            .as_mut()
            .map_or(Ok(()), platform::GpuCopier::retire_finished)
    }

    fn copy_on_gpu(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        copier: &mut platform::GpuCopier,
        picture: platform::GpuPicture,
        size: FrameSize,
    ) -> Result<(), DecodeError> {
        if let Some(planes) = self
            .planes
            .as_ref()
            .filter(|planes| planes.fits(size, Source::Gpu))
        {
            return copier.copy(picture, &planes.textures);
        }
        // New textures replace the drawn ones once the first copy into them is submitted.
        let textures = copy_textures(device, queue, size);
        copier.copy(picture, &textures)?;
        self.planes = Some(self.planes_for(device, size, Source::Gpu, textures));
        Ok(())
    }

    fn planes_for(
        &self,
        device: &wgpu::Device,
        size: FrameSize,
        source: Source,
        textures: PlaneTextures,
    ) -> Planes {
        let bind_group = self.create_bind_group(device, &textures);
        Planes {
            size,
            source,
            textures,
            bind_group,
        }
    }

    /// Draws the current picture into `viewport` of the pass's target; draws nothing before
    /// the first upload.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, viewport: Viewport) {
        let Some(planes) = &self.planes else {
            return;
        };
        if viewport.width < 1.0 || viewport.height < 1.0 {
            return;
        }
        pass.set_viewport(
            viewport.x,
            viewport.y,
            viewport.width,
            viewport.height,
            0.0,
            1.0,
        );
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &planes.bind_group, &[]);
        pass.draw(0..3, 0..1);
    }

    fn create_bind_group(
        &self,
        device: &wgpu::Device,
        textures: &PlaneTextures,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("video"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(
                        &textures
                            .luma
                            .create_view(&wgpu::TextureViewDescriptor::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(
                        &textures
                            .chroma
                            .create_view(&wgpu::TextureViewDescriptor::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: self.conversion.as_entire_binding(),
                },
            ],
        })
    }
}

/// Creates textures that host pictures of `size` are uploaded into.
fn plane_textures(device: &wgpu::Device, size: FrameSize) -> PlaneTextures {
    let texture = |label, width, height, format| {
        device.create_texture(&wgpu::TextureDescriptor {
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
        })
    };
    PlaneTextures {
        luma: texture(
            "luma",
            size.width,
            size.height,
            wgpu::TextureFormat::R8Unorm,
        ),
        chroma: texture(
            "chroma",
            size.width.div_ceil(2),
            size.height.div_ceil(2),
            wgpu::TextureFormat::Rg8Unorm,
        ),
    }
}

/// Creates textures for pictures of `size` that the platform's copier writes on the GPU.
///
/// They are written once, so `wgpu` counts them as initialized rather than clearing them
/// before their first use, after the first copy.
/// They are then moved to the sampled state, whose `SHADER_READ_ONLY_OPTIMAL` layout every
/// copy starts and ends in; copies run after the submission that does both.
fn copy_textures(device: &wgpu::Device, queue: &wgpu::Queue, size: FrameSize) -> PlaneTextures {
    let textures = plane_textures(device, size);
    let planes = [&textures.luma, &textures.chroma];
    for texture in planes {
        let extent = texture.size();
        let bytes_per_row = extent.width * texture.format().block_copy_size(None).unwrap_or(1);
        queue.write_texture(
            texture.as_image_copy(),
            &vec![0; bytes_per_row as usize * extent.height as usize],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: None,
            },
            extent,
        );
    }
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("video planes"),
    });
    encoder.transition_resources(
        std::iter::empty(),
        planes.into_iter().map(|texture| wgpu::TextureTransition {
            texture,
            selector: None,
            state: wgpu::TextureUses::RESOURCE,
        }),
    );
    queue.submit([encoder.finish()]);
    textures
}

fn write_plane(queue: &wgpu::Queue, texture: &wgpu::Texture, plane: &Plane<'_>, width: u32) {
    queue.write_texture(
        texture.as_image_copy(),
        plane.bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(plane.bytes_per_row),
            rows_per_image: Some(plane.rows),
        },
        wgpu::Extent3d {
            width,
            height: plane.rows,
            depth_or_array_layers: 1,
        },
    );
}

/// The chroma weights of a YUV to RGB matrix; luma weighs 1 in every channel.
struct Coefficients {
    red_from_cr: f32,
    green_from_cb: f32,
    green_from_cr: f32,
    blue_from_cb: f32,
}

/// Returns the matrix taking normalized `(y, cb, cr, 1)` samples to RGB.
fn conversion_for(color_space: ColorSpace) -> Conversion {
    // Luma and chroma scale and offset: limited range spans 16..=235 and 16..=240.
    let (luma_scale, luma_offset, chroma_scale, chroma_offset) = if color_space.full_range {
        (1.0, 0.0, 1.0, -128.0 / 255.0)
    } else {
        (255.0 / 219.0, -16.0 / 219.0, 255.0 / 224.0, -128.0 / 224.0)
    };
    let Coefficients {
        red_from_cr,
        green_from_cb,
        green_from_cr,
        blue_from_cb,
    } = match color_space.matrix {
        ColorMatrix::Bt709 => Coefficients {
            red_from_cr: 1.5748,
            green_from_cb: -0.1873,
            green_from_cr: -0.4681,
            blue_from_cb: 1.8556,
        },
        ColorMatrix::Bt601 => Coefficients {
            red_from_cr: 1.402,
            green_from_cb: -0.344_136,
            green_from_cr: -0.714_136,
            blue_from_cb: 1.772,
        },
    };
    Conversion {
        red: [
            luma_scale,
            0.0,
            red_from_cr * chroma_scale,
            luma_offset + red_from_cr * chroma_offset,
        ],
        green: [
            luma_scale,
            green_from_cb * chroma_scale,
            green_from_cr * chroma_scale,
            luma_offset + (green_from_cb + green_from_cr) * chroma_offset,
        ],
        blue: [
            luma_scale,
            blue_from_cb * chroma_scale,
            0.0,
            luma_offset + blue_from_cb * chroma_offset,
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    fn apply(conversion: &Conversion, sample: [f32; 3]) -> [f32; 3] {
        let [luma, blue, red] = sample;
        let row = |weights: [f32; 4]| -> f32 {
            weights
                .iter()
                .zip([luma, blue, red, 1.0])
                .map(|(weight, value)| weight * value)
                .sum()
        };
        [
            row(conversion.red),
            row(conversion.green),
            row(conversion.blue),
        ]
    }

    /// Limited-range black and white map to RGB black and white, and neutral chroma stays grey.
    #[test]
    fn limited_range_bt709_maps_reference_levels() {
        let conversion = conversion_for(ColorSpace {
            matrix: ColorMatrix::Bt709,
            full_range: false,
        });
        let neutral = 128.0 / 255.0;
        for (level, expected) in [(16.0 / 255.0, 0.0), (235.0 / 255.0, 1.0)] {
            for channel in apply(&conversion, [level, neutral, neutral]) {
                assert_that!(channel, near(expected, 1e-5));
            }
        }
    }

    /// A 16:9 picture in a wider target gets bars left and right, and positions map back.
    #[test]
    fn fit_letterboxes_and_maps_positions() {
        let frame = FrameSize {
            width: 3840,
            height: 2160,
        };
        let viewport = Viewport::fit(frame, 2000.0, 900.0);
        assert_that!(viewport.height, eq(900.0));
        assert_that!(viewport.width, eq(1600.0));
        assert_that!(viewport.x, eq(200.0));

        // The bars are outside the picture; its centre is in the middle.
        assert_that!(viewport.fraction_at(100.0, 450.0), none());
        assert_that!(viewport.fraction_at(1000.0, 450.0), some(eq((0.5, 0.5))));

        // A collapsed viewport returns None rather than NaN or infinity.
        let empty = Viewport {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 100.0,
        };
        assert_that!(empty.fraction_at(0.0, 50.0), none());
    }
}
