//! The wgpu pass that draws a decoded frame.
//!
//! The renderer knows nothing about windows: the app creates the device and the surface,
//! hands it each new frame, and records the draw into its own render pass.

use wgpu::util::DeviceExt as _;

use crate::decode::{DecodeError, platform};
use crate::frame::{
    ColorMatrix, ColorSpace, DecodedFrame, FrameSize, Layout, Picture, Plane, PlaneTextures,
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
    nv12: Pipeline,
    planar: Pipeline,
    sampler: wgpu::Sampler,
    conversion: wgpu::Buffer,
    color_space: ColorSpace,
    /// The planes drawn, once a picture arrived.
    planes: Option<Planes>,
}

/// The pipeline that draws pictures of one [`Layout`], and the layout of its bind group.
struct Pipeline {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
}

/// The texture of one plane of a [`Layout`], and where the shader reads it.
struct PlaneTexture {
    format: wgpu::TextureFormat,
    /// Whether the plane holds chroma, at half the picture's width and height.
    chroma: bool,
    binding: u32,
}

/// The planes of the picture drawn, with the bind group that samples them.
struct Planes {
    size: FrameSize,
    layout: Layout,
    bind_group: wgpu::BindGroup,
    source: Source,
}

/// Where the drawn planes are.
enum Source {
    /// In textures, one per plane of the layout, that host pictures of the same size and
    /// layout are written into.
    Host(Vec<wgpu::Texture>),
    /// In the images the decoder copied the picture into, held while they are drawn.
    Gpu(
        #[allow(
            dead_code,
            reason = "held, never read: it keeps the images from going back to the decoder; \
                      platforms without GPU pictures never even build it"
        )]
        platform::GpuPicture,
    ),
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Conversion {
    red: [f32; 4],
    green: [f32; 4],
    blue: [f32; 4],
}

/// The binding of the sampler, shared by every layout.
const SAMPLER_BINDING: u32 = 2;

/// The binding of the colour conversion, shared by every layout.
const CONVERSION_BINDING: u32 = 3;

impl Layout {
    /// Returns the textures of the layout's planes, in the order of its planes; the
    /// bindings match those in `video.wgsl`.
    fn textures(self) -> &'static [PlaneTexture] {
        match self {
            Self::Nv12 => &[
                PlaneTexture {
                    format: wgpu::TextureFormat::R8Unorm,
                    chroma: false,
                    binding: 0,
                },
                PlaneTexture {
                    format: wgpu::TextureFormat::Rg8Unorm,
                    chroma: true,
                    binding: 1,
                },
            ],
            Self::Planar => &[
                PlaneTexture {
                    format: wgpu::TextureFormat::R8Unorm,
                    chroma: false,
                    binding: 0,
                },
                PlaneTexture {
                    format: wgpu::TextureFormat::R8Unorm,
                    chroma: true,
                    binding: 4,
                },
                PlaneTexture {
                    format: wgpu::TextureFormat::R8Unorm,
                    chroma: true,
                    binding: 5,
                },
            ],
        }
    }

    /// The fragment entry point in `video.wgsl` that reads the layout's planes.
    fn fragment_entry_point(self) -> &'static str {
        match self {
            Self::Nv12 => "fragment_nv12",
            Self::Planar => "fragment_planar",
        }
    }
}

impl VideoRenderer {
    /// Creates the pipelines for a render target of `target_format`.
    ///
    /// The target should not be an sRGB format: decoded video is already gamma-encoded.
    #[must_use]
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("video.wgsl"));
        let pipeline = |layout| Pipeline::new(device, &shader, target_format, layout);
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
            nv12: pipeline(Layout::Nv12),
            planar: pipeline(Layout::Planar),
            sampler,
            conversion,
            color_space: initial_color_space,
            planes: None,
        }
    }

    /// Returns the size of the picture drawn, once one has arrived.
    #[must_use]
    pub fn frame_size(&self) -> Option<FrameSize> {
        self.planes.as_ref().map(|planes| planes.size)
    }

    /// Whether the picture drawn is in images the decoder copied it into, which go back to
    /// the decoder when the picture is replaced.
    ///
    /// Such a picture may be replaced only once the GPU has finished every draw submitted
    /// so far, as the decoder writes the images again.
    #[must_use]
    pub fn draws_decoder_images(&self) -> bool {
        matches!(
            self.planes,
            Some(Planes {
                source: Source::Gpu(_),
                ..
            })
        )
    }

    /// Makes `frame` the picture to draw, replacing the one drawn, and returns whether it
    /// did.
    ///
    /// A picture in host memory is uploaded at once, from the decoder's planes as they are;
    /// a picture on the GPU is sampled where it is.
    /// A picture without pixels, or larger than `device` takes textures, is dropped and the
    /// previous picture stays.
    /// When [`Self::draws_decoder_images`], the GPU must have finished every draw submitted
    /// so far.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] when a picture on the GPU cannot be sampled on `device`; the
    /// previous picture stays.
    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: DecodedFrame,
    ) -> Result<bool, DecodeError> {
        let size = frame.size();
        let max_dimension = device.limits().max_texture_dimension_2d;
        if size.width == 0
            || size.height == 0
            || size.width > max_dimension
            || size.height > max_dimension
        {
            return Ok(false);
        }
        let color_space = frame.color_space();
        match frame.picture {
            Picture::Host(picture) => {
                let planes = picture.planes();
                let layout = planes.layout();
                // Textures are made again only when the size or the layout changes.
                let fits = matches!(
                    &self.planes,
                    Some(Planes { size: drawn, layout: drawn_layout, source: Source::Host(_), .. })
                        if *drawn == size && *drawn_layout == layout
                );
                if !fits {
                    let textures = plane_textures(device, size, layout);
                    let bind_group = self.create_bind_group(device, layout, &textures);
                    self.planes = Some(Planes {
                        size,
                        layout,
                        bind_group,
                        source: Source::Host(textures),
                    });
                }
                if let Some(Planes {
                    source: Source::Host(textures),
                    ..
                }) = &self.planes
                {
                    for ((plane, texture), format) in
                        planes.planes().iter().zip(textures).zip(layout.textures())
                    {
                        let width = if format.chroma {
                            size.chroma().width
                        } else {
                            size.width
                        };
                        write_plane(queue, texture, plane, width);
                    }
                }
            }
            Picture::Gpu(mut picture) => {
                let bind_group = picture.bind_group(device, |PlaneTextures { luma, chroma }| {
                    self.create_bind_group(device, Layout::Nv12, &[luma.clone(), chroma.clone()])
                })?;
                self.planes = Some(Planes {
                    size,
                    layout: Layout::Nv12,
                    bind_group,
                    source: Source::Gpu(picture),
                });
            }
        }
        if color_space != self.color_space {
            let conversion = conversion_for(color_space);
            queue.write_buffer(&self.conversion, 0, bytemuck::bytes_of(&conversion));
            self.color_space = color_space;
        }
        Ok(true)
    }

    /// Draws the current picture into `viewport` of the pass's target; draws nothing before
    /// the first picture.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, viewport: Viewport) {
        let Some(planes) = &self.planes else {
            return;
        };
        if viewport.width < 1.0 || viewport.height < 1.0 {
            return;
        }
        let pipeline = self.pipeline(planes.layout);
        pass.set_viewport(
            viewport.x,
            viewport.y,
            viewport.width,
            viewport.height,
            0.0,
            1.0,
        );
        pass.set_pipeline(&pipeline.pipeline);
        pass.set_bind_group(0, &planes.bind_group, &[]);
        pass.draw(0..3, 0..1);
    }

    /// Returns the pipeline that draws pictures of `layout`.
    fn pipeline(&self, layout: Layout) -> &Pipeline {
        match layout {
            Layout::Nv12 => &self.nv12,
            Layout::Planar => &self.planar,
        }
    }

    /// Binds `textures`, one per plane of `layout`, with the sampler and the conversion.
    fn create_bind_group(
        &self,
        device: &wgpu::Device,
        layout: Layout,
        textures: &[wgpu::Texture],
    ) -> wgpu::BindGroup {
        let views: Vec<_> = textures
            .iter()
            .map(|texture| texture.create_view(&wgpu::TextureViewDescriptor::default()))
            .collect();
        let mut entries: Vec<_> = views
            .iter()
            .zip(layout.textures())
            .map(|(view, plane)| wgpu::BindGroupEntry {
                binding: plane.binding,
                resource: wgpu::BindingResource::TextureView(view),
            })
            .collect();
        entries.push(wgpu::BindGroupEntry {
            binding: SAMPLER_BINDING,
            resource: wgpu::BindingResource::Sampler(&self.sampler),
        });
        entries.push(wgpu::BindGroupEntry {
            binding: CONVERSION_BINDING,
            resource: self.conversion.as_entire_binding(),
        });
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("video"),
            layout: &self.pipeline(layout).bind_group_layout,
            entries: &entries,
        })
    }
}

impl Pipeline {
    /// Creates the pipeline that draws pictures of `layout` with `shader`.
    fn new(
        device: &wgpu::Device,
        shader: &wgpu::ShaderModule,
        target_format: wgpu::TextureFormat,
        layout: Layout,
    ) -> Self {
        let textures = layout
            .textures()
            .iter()
            .map(|plane| wgpu::BindGroupLayoutEntry {
                binding: plane.binding,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            });
        let shared = [
            wgpu::BindGroupLayoutEntry {
                binding: SAMPLER_BINDING,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: CONVERSION_BINDING,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ];
        let entries: Vec<_> = textures.chain(shared).collect();
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video"),
            entries: &entries,
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("video"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("video"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vertex_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some(layout.fragment_entry_point()),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(target_format.into())],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        Self {
            pipeline,
            bind_group_layout,
        }
    }
}

/// Creates one texture per plane of `layout` for host pictures of `size`.
fn plane_textures(device: &wgpu::Device, size: FrameSize, layout: Layout) -> Vec<wgpu::Texture> {
    layout
        .textures()
        .iter()
        .map(|plane| {
            let FrameSize { width, height } = if plane.chroma { size.chroma() } else { size };
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some("video plane"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: plane.format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        })
        .collect()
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
