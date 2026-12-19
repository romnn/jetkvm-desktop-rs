//! The wgpu pass that draws a decoded frame.
//!
//! The renderer knows nothing about windows: the app creates the device and the surface,
//! hands it each new frame, and records the draw into its own render pass.

use strum::VariantArray as _;
use wgpu::util::DeviceExt as _;

use crate::decode::{DecodeError, platform};
use crate::frame::{
    ChromaSiting, ColorMatrix, ColorSpace, DecodedFrame, FrameSize, HostPlanes, Layout, Picture,
    Plane, PlaneTextures, Planes, Siting,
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

/// How the picture is scaled to the size it is drawn at.
///
/// Each algorithm filters every plane at its own resolution, in the one draw, and the
/// smoothing filters widen by the downscale factor, so that they filter the reduced
/// picture instead of aliasing.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    strum::Display,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
)]
#[strum(serialize_all = "lowercase")]
pub enum Scaling {
    /// One bilinear sample per pixel: the cheapest, which aliases when it shrinks the
    /// picture much.
    #[default]
    Bilinear,
    /// The average of the area each pixel covers: sharp and without aliasing when it
    /// shrinks, and blocky when it enlarges.
    Area,
    /// Catmull-Rom bicubic: sharper than bilinear, with a faint halo along hard edges.
    Bicubic,
    /// Three-lobed Lanczos: the sharpest, with the strongest halo, and the most expensive.
    Lanczos,
}

impl Scaling {
    /// Every algorithm, from the cheapest to the most expensive.
    #[must_use]
    pub fn all() -> &'static [Self] {
        Self::VARIANTS
    }

    /// The algorithm's name, which [`str::parse`] takes.
    #[must_use]
    pub fn name(self) -> &'static str {
        self.into()
    }

    /// The value of `video.wgsl`'s `SCALING` constant that selects the algorithm.
    fn constant(self) -> f64 {
        match self {
            Self::Bilinear => 0.0,
            Self::Area => 1.0,
            Self::Bicubic => 2.0,
            Self::Lanczos => 3.0,
        }
    }
}

/// Draws decoded frames.
pub struct VideoRenderer {
    nv12: Pipelines,
    planar: Pipelines,
    sampler: wgpu::Sampler,
    conversion: wgpu::Buffer,
    color_space: ColorSpace,
    /// The picture drawn, once one arrived.
    drawn: Option<Drawn>,
}

/// The pipelines that draw pictures of one [`Layout`], one per [`Scaling`], and the layout
/// of the bind group they share.
struct Pipelines {
    bilinear: wgpu::RenderPipeline,
    area: wgpu::RenderPipeline,
    bicubic: wgpu::RenderPipeline,
    lanczos: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
}

/// The picture drawn, with the bind group that samples its planes.
struct Drawn {
    size: FrameSize,
    bind_group: wgpu::BindGroup,
    source: Source,
}

/// Where the drawn planes are.
enum Source {
    /// In textures that host pictures of the same size and layout are written into, boxed
    /// as three of them outweigh the other variant.
    Host(Box<Planes<wgpu::Texture>>),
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

/// The conversion `video.wgsl` reads: a matrix from YUV to RGB, and where the chroma sits.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Conversion {
    red: [f32; 4],
    green: [f32; 4],
    blue: [f32; 4],
    /// How far the chroma samples sit from where centred chroma would, in chroma samples
    /// along each axis, then padding.
    chroma_offset: [f32; 4],
}

/// Where `video.wgsl` reads the luma plane, in every layout.
const LUMA_BINDING: u32 = 0;

/// Where `video.wgsl` reads the interleaved chroma plane of NV12.
const CHROMA_BINDING: u32 = 1;

/// Where `video.wgsl` reads the sampler, in every layout.
const SAMPLER_BINDING: u32 = 2;

/// Where `video.wgsl` reads the colour conversion, in every layout.
const CONVERSION_BINDING: u32 = 3;

/// Where `video.wgsl` reads the blue chroma plane of planar pictures.
const BLUE_BINDING: u32 = 4;

/// Where `video.wgsl` reads the red chroma plane of planar pictures.
const RED_BINDING: u32 = 5;

impl Layout {
    /// The bindings of the layout's planes in `video.wgsl`, in the order of its planes.
    fn bindings(self) -> &'static [u32] {
        match self {
            Self::Nv12 => &[LUMA_BINDING, CHROMA_BINDING],
            Self::Planar => &[LUMA_BINDING, BLUE_BINDING, RED_BINDING],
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

impl Drawn {
    fn layout(&self) -> Layout {
        match &self.source {
            Source::Host(textures) => textures.layout(),
            Source::Gpu(_) => Layout::Nv12,
        }
    }
}

impl VideoRenderer {
    /// Creates the pipelines for a render target of `target_format`, for every layout and
    /// every [`Scaling`], so that switching costs nothing.
    ///
    /// The target should not be an sRGB format: decoded video is already gamma-encoded.
    #[must_use]
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("video.wgsl"));
        let pipeline = |layout| Pipelines::new(device, &shader, target_format, layout);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("video"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        let initial_color_space = ColorSpace {
            matrix: ColorMatrix::Bt709,
            full_range: false,
            chroma_siting: ChromaSiting::default(),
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
            drawn: None,
        }
    }

    /// Returns the size of the picture drawn, once one has arrived.
    #[must_use]
    pub fn frame_size(&self) -> Option<FrameSize> {
        self.drawn.as_ref().map(|drawn| drawn.size)
    }

    /// Whether the picture drawn is in images the decoder copied it into, which go back to
    /// the decoder when the picture is replaced.
    ///
    /// Such a picture may be replaced only once the GPU has finished every draw submitted
    /// so far, as the decoder writes the images again.
    #[must_use]
    pub fn draws_decoder_images(&self) -> bool {
        matches!(
            self.drawn,
            Some(Drawn {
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
            Picture::Host(picture) => self.install_host(device, queue, size, &picture.planes()),
            Picture::Gpu(mut picture) => {
                let bind_group = picture.bind_group(device, |PlaneTextures { luma, chroma }| {
                    self.create_bind_group(device, Planes::Nv12([luma, chroma]))
                })?;
                self.drawn = Some(Drawn {
                    size,
                    bind_group,
                    source: Source::Gpu(picture),
                });
            }
        }
        self.set_color_space(queue, color_space);
        Ok(true)
    }

    /// Writes the host planes of a picture of `size` into textures, made again only when
    /// the size or the layout changes, and draws them from now on.
    fn install_host(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        size: FrameSize,
        planes: &HostPlanes<'_>,
    ) {
        let drawn = match self.drawn.take() {
            Some(Drawn {
                size: drawn_size,
                bind_group,
                source: Source::Host(textures),
            }) if drawn_size == size && textures.layout() == planes.layout() => Drawn {
                size,
                bind_group,
                source: Source::Host(textures),
            },
            _ => {
                let textures = plane_textures(device, size, planes.layout());
                Drawn {
                    size,
                    bind_group: self.create_bind_group(device, textures.as_ref()),
                    source: Source::Host(Box::new(textures)),
                }
            }
        };
        if let Source::Host(textures) = &drawn.source {
            for (plane, texture) in planes.as_slice().iter().zip(textures.as_slice()) {
                write_plane(queue, texture, plane);
            }
        }
        self.drawn = Some(drawn);
    }

    /// Converts with `color_space` from now on.
    fn set_color_space(&mut self, queue: &wgpu::Queue, color_space: ColorSpace) {
        if color_space != self.color_space {
            let conversion = conversion_for(color_space);
            queue.write_buffer(&self.conversion, 0, bytemuck::bytes_of(&conversion));
            self.color_space = color_space;
        }
    }

    /// Draws the current picture into `viewport` of the pass's target, scaled with
    /// `scaling`; draws nothing before the first picture.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, viewport: Viewport, scaling: Scaling) {
        let Some(drawn) = &self.drawn else {
            return;
        };
        if viewport.width < 1.0 || viewport.height < 1.0 {
            return;
        }
        let pipeline = self.pipelines(drawn.layout()).scaled(scaling);
        pass.set_viewport(
            viewport.x,
            viewport.y,
            viewport.width,
            viewport.height,
            0.0,
            1.0,
        );
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &drawn.bind_group, &[]);
        pass.draw(0..3, 0..1);
    }

    /// Returns the pipelines that draw pictures of `layout`.
    fn pipelines(&self, layout: Layout) -> &Pipelines {
        match layout {
            Layout::Nv12 => &self.nv12,
            Layout::Planar => &self.planar,
        }
    }

    /// Binds `textures`, the planes of a picture, with the sampler and the conversion.
    fn create_bind_group(
        &self,
        device: &wgpu::Device,
        textures: Planes<&wgpu::Texture>,
    ) -> wgpu::BindGroup {
        let layout = textures.layout();
        let views =
            textures.map(|texture| texture.create_view(&wgpu::TextureViewDescriptor::default()));
        let plane = |binding, view| wgpu::BindGroupEntry {
            binding,
            resource: wgpu::BindingResource::TextureView(view),
        };
        let sampler = wgpu::BindGroupEntry {
            binding: SAMPLER_BINDING,
            resource: wgpu::BindingResource::Sampler(&self.sampler),
        };
        let conversion = wgpu::BindGroupEntry {
            binding: CONVERSION_BINDING,
            resource: self.conversion.as_entire_binding(),
        };
        let bind = |entries: &[wgpu::BindGroupEntry<'_>]| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("video"),
                layout: &self.pipelines(layout).bind_group_layout,
                entries,
            })
        };
        match &views {
            Planes::Nv12([luma, chroma]) => bind(&[
                plane(LUMA_BINDING, luma),
                plane(CHROMA_BINDING, chroma),
                sampler,
                conversion,
            ]),
            Planes::Planar([luma, blue, red]) => bind(&[
                plane(LUMA_BINDING, luma),
                plane(BLUE_BINDING, blue),
                plane(RED_BINDING, red),
                sampler,
                conversion,
            ]),
        }
    }
}

impl Pipelines {
    /// Creates the pipelines that draw pictures of `layout` with `shader`.
    fn new(
        device: &wgpu::Device,
        shader: &wgpu::ShaderModule,
        target_format: wgpu::TextureFormat,
        layout: Layout,
    ) -> Self {
        let textures = layout
            .bindings()
            .iter()
            .map(|&binding| wgpu::BindGroupLayoutEntry {
                binding,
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
        let pipeline = |scaling: Scaling| {
            let constants = [("SCALING", scaling.constant())];
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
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
                    compilation_options: wgpu::PipelineCompilationOptions {
                        constants: &constants,
                        ..wgpu::PipelineCompilationOptions::default()
                    },
                    targets: &[Some(target_format.into())],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        Self {
            bilinear: pipeline(Scaling::Bilinear),
            area: pipeline(Scaling::Area),
            bicubic: pipeline(Scaling::Bicubic),
            lanczos: pipeline(Scaling::Lanczos),
            bind_group_layout,
        }
    }

    /// Returns the pipeline that scales with `scaling`.
    fn scaled(&self, scaling: Scaling) -> &wgpu::RenderPipeline {
        match scaling {
            Scaling::Bilinear => &self.bilinear,
            Scaling::Area => &self.area,
            Scaling::Bicubic => &self.bicubic,
            Scaling::Lanczos => &self.lanczos,
        }
    }
}

/// Creates one texture per plane of `layout` for host pictures of `size`.
fn plane_textures(device: &wgpu::Device, size: FrameSize, layout: Layout) -> Planes<wgpu::Texture> {
    let texture = |format, FrameSize { width, height }| {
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
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    };
    let luma = texture(wgpu::TextureFormat::R8Unorm, size);
    match layout {
        Layout::Nv12 => Planes::Nv12([luma, texture(wgpu::TextureFormat::Rg8Unorm, size.chroma())]),
        Layout::Planar => Planes::Planar([
            luma,
            texture(wgpu::TextureFormat::R8Unorm, size.chroma()),
            texture(wgpu::TextureFormat::R8Unorm, size.chroma()),
        ]),
    }
}

/// Writes the rows of `plane` into `texture`, whose width is the plane's in samples.
fn write_plane(queue: &wgpu::Queue, texture: &wgpu::Texture, plane: &Plane<'_>) {
    queue.write_texture(
        texture.as_image_copy(),
        plane.bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(plane.bytes_per_row),
            rows_per_image: Some(plane.rows),
        },
        wgpu::Extent3d {
            width: texture.width(),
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
    // Cosited chroma sits half a luma sample, a quarter of a chroma sample, before centred
    // chroma, which in chroma coordinates moves every luma position a quarter sample on.
    let offset = |siting| match siting {
        Siting::Cosited => 0.25,
        Siting::Centered => 0.0,
    };
    Conversion {
        chroma_offset: [
            offset(color_space.chroma_siting.horizontal),
            offset(color_space.chroma_siting.vertical),
            0.0,
            0.0,
        ],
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
            chroma_siting: ChromaSiting::default(),
        });
        let neutral = 128.0 / 255.0;
        for (level, expected) in [(16.0 / 255.0, 0.0), (235.0 / 255.0, 1.0)] {
            for channel in apply(&conversion, [level, neutral, neutral]) {
                assert_that!(channel, near(expected, 1e-5));
            }
        }
    }

    /// Every algorithm parses from its name and shows as it.
    #[test]
    fn scaling_names_round_trip() -> googletest::Result<()> {
        for &scaling in Scaling::all() {
            assert_that!(scaling.name().parse::<Scaling>()?, eq(scaling));
            assert_that!(scaling.to_string(), eq(scaling.name()));
        }
        assert_that!("nearest".parse::<Scaling>(), err(anything()));
        Ok(())
    }

    /// Cosited chroma moves the chroma position a quarter sample on, centred chroma none.
    #[test]
    fn chroma_siting_sets_the_offset() {
        let offset = |horizontal, vertical| {
            conversion_for(ColorSpace {
                matrix: ColorMatrix::Bt709,
                full_range: false,
                chroma_siting: ChromaSiting {
                    horizontal,
                    vertical,
                },
            })
            .chroma_offset
        };
        assert_that!(
            offset(Siting::Cosited, Siting::Centered),
            eq([0.25, 0.0, 0.0, 0.0])
        );
        assert_that!(
            offset(Siting::Centered, Siting::Cosited),
            eq([0.0, 0.25, 0.0, 0.0])
        );
    }

    /// A GPU device to draw on, or `None` where no adapter is.
    fn gpu() -> Option<(wgpu::Device, wgpu::Queue)> {
        let runtime = tokio::runtime::Builder::new_current_thread().build().ok()?;
        let instance = wgpu::Instance::default();
        let adapter = runtime
            .block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .ok()?;
        runtime
            .block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
            .ok()
    }

    /// A picture of `size` built from its luma and chroma samples, one byte each, in rows,
    /// and laid out as `layout`.
    struct TestPicture {
        size: FrameSize,
        luma: Vec<u8>,
        blue: Vec<u8>,
        red: Vec<u8>,
        interleaved: Vec<u8>,
    }

    impl TestPicture {
        /// Builds the picture from the sample at each luma and each chroma position.
        fn new(
            size: FrameSize,
            luma: impl Fn(u32, u32) -> u8,
            chroma: impl Fn(u32, u32) -> [u8; 2],
        ) -> Self {
            let chroma_size = size.chroma();
            let luma = (0..size.height)
                .flat_map(|y| (0..size.width).map(move |x| (x, y)))
                .map(|(x, y)| luma(x, y))
                .collect();
            let samples: Vec<[u8; 2]> = (0..chroma_size.height)
                .flat_map(|y| (0..chroma_size.width).map(move |x| (x, y)))
                .map(|(x, y)| chroma(x, y))
                .collect();
            Self {
                size,
                luma,
                blue: samples.iter().map(|&[blue, _]| blue).collect(),
                red: samples.iter().map(|&[_, red]| red).collect(),
                interleaved: samples.concat(),
            }
        }

        fn planes(&self, layout: Layout) -> HostPlanes<'_> {
            let chroma = self.size.chroma();
            let plane = |bytes, bytes_per_row, rows| Plane {
                bytes,
                bytes_per_row,
                rows,
            };
            let luma = plane(&self.luma[..], self.size.width, self.size.height);
            match layout {
                Layout::Nv12 => Planes::Nv12([
                    luma,
                    plane(&self.interleaved[..], chroma.width * 2, chroma.height),
                ]),
                Layout::Planar => Planes::Planar([
                    luma,
                    plane(&self.blue[..], chroma.width, chroma.height),
                    plane(&self.red[..], chroma.width, chroma.height),
                ]),
            }
        }
    }

    /// Draws `picture` as `layout` with `color_space` into a target of `width` by `height`
    /// pixels with `scaling`, and returns the target's RGBA pixels in rows.
    #[expect(
        clippy::too_many_arguments,
        reason = "a test helper that names every input"
    )]
    fn draw(
        gpu: &(wgpu::Device, wgpu::Queue),
        picture: &TestPicture,
        layout: Layout,
        color_space: ColorSpace,
        width: u32,
        height: u32,
        scaling: Scaling,
        renderer: &mut VideoRenderer,
    ) -> Vec<[u8; 4]> {
        let (device, queue) = gpu;
        renderer.install_host(device, queue, picture.size, &picture.planes(layout));
        renderer.set_color_space(queue, color_space);
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let padded = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(padded * height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let view = target.create_view(&wgpu::TextureViewDescriptor::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations::default(),
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            #[expect(clippy::cast_precision_loss, reason = "small test targets")]
            let viewport = Viewport {
                x: 0.0,
                y: 0.0,
                width: width as f32,
                height: height as f32,
            };
            renderer.draw(&mut pass, viewport, scaling);
        }
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(height),
                },
            },
            target.size(),
        );
        queue.submit([encoder.finish()]);
        readback.map_async(wgpu::MapMode::Read, .., |_| {});
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("the GPU finishes");
        let bytes = readback
            .get_mapped_range(..)
            .expect("the readback maps")
            .to_vec();
        bytes
            .chunks(padded as usize)
            .flat_map(|row| row.as_chunks::<4>().0.iter().take(width as usize).copied())
            .collect()
    }

    /// A flat field keeps its level through every algorithm, layout, range and size, at
    /// every phase and border, so the weights of every tap set sum to one.
    #[test]
    #[ignore = "draws on a GPU adapter"]
    fn flat_fields_keep_their_level() {
        let gpu = gpu().expect("a GPU adapter");
        let mut renderer = VideoRenderer::new(&gpu.0, wgpu::TextureFormat::Rgba8Unorm);
        // An odd size, whose chroma planes round up.
        let size = FrameSize {
            width: 37,
            height: 23,
        };
        for full_range in [false, true] {
            let color_space = ColorSpace {
                matrix: ColorMatrix::Bt709,
                full_range,
                chroma_siting: ChromaSiting::default(),
            };
            let (black, white) = if full_range { (0, 255) } else { (16, 235) };
            for (level, expected) in [(black, 0), (white, 255)] {
                let picture = TestPicture::new(size, |_, _| level, |_, _| [128, 128]);
                for layout in [Layout::Nv12, Layout::Planar] {
                    for &scaling in Scaling::all() {
                        for (width, height) in [(5, 3), (13, 9), (37, 23), (101, 67)] {
                            let pixels = draw(
                                &gpu,
                                &picture,
                                layout,
                                color_space,
                                width,
                                height,
                                scaling,
                                &mut renderer,
                            );
                            for pixel in pixels {
                                for channel in &pixel[..3] {
                                    assert_that!(
                                        f64::from(*channel),
                                        near(f64::from(expected), 1.0),
                                        "{scaling} {layout:?} full range {full_range} at \
                                         {width}x{height}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// A chroma edge lands where the chroma siting puts it, for every algorithm and both
    /// layouts: drawn one to one, the colours either side of it mirror each other around
    /// the edge's midpoint, which with left siting lies on a pixel horizontally and between
    /// two rows vertically.
    #[test]
    #[ignore = "draws on a GPU adapter"]
    fn chroma_edges_follow_the_siting() {
        let gpu = gpu().expect("a GPU adapter");
        let mut renderer = VideoRenderer::new(&gpu.0, wgpu::TextureFormat::Rgba8Unorm);
        let size = FrameSize {
            width: 16,
            height: 16,
        };
        let (low, high) = (96, 160);
        let blue = |pixels: &[[u8; 4]], x: usize, y: usize| f64::from(pixels[y * 16 + x][2]);
        for (horizontal, sited) in [(Siting::Cosited, true), (Siting::Centered, false)] {
            let color_space = ColorSpace {
                matrix: ColorMatrix::Bt709,
                full_range: false,
                chroma_siting: ChromaSiting {
                    horizontal,
                    vertical: Siting::Centered,
                },
            };
            let columns = TestPicture::new(
                size,
                |_, _| 128,
                |x, _| [if x < 4 { low } else { high }, 128],
            );
            let rows = TestPicture::new(
                size,
                |_, _| 128,
                |_, y| [if y < 4 { low } else { high }, 128],
            );
            let flat = TestPicture::new(size, |_, _| 128, |_, _| [128, 128]);
            for layout in [Layout::Nv12, Layout::Planar] {
                for &scaling in Scaling::all() {
                    let mut drawn = |picture| {
                        draw(
                            &gpu,
                            picture,
                            layout,
                            color_space,
                            16,
                            16,
                            scaling,
                            &mut renderer,
                        )
                    };
                    let middle = blue(&drawn(&flat), 8, 8);
                    let across = drawn(&columns);
                    let down = drawn(&rows);
                    let context = format!("{scaling} {layout:?} {horizontal:?}");
                    // Left siting puts the midpoint between chroma columns 3 and 4 on luma
                    // column 7; centred siting between luma columns 7 and 8.
                    for distance in 0..3 {
                        let (left, right) = if sited {
                            (7 - distance, 7 + distance)
                        } else {
                            (7 - distance, 8 + distance)
                        };
                        assert_that!(
                            blue(&across, left, 8) + blue(&across, right, 8),
                            near(2.0 * middle, 2.0),
                            "{context}: columns {left} and {right}"
                        );
                        assert_that!(
                            blue(&down, 8, 7 - distance) + blue(&down, 8, 8 + distance),
                            near(2.0 * middle, 2.0),
                            "{context}: rows {} and {}",
                            7 - distance,
                            8 + distance
                        );
                    }
                }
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
