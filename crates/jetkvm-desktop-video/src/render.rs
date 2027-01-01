//! The wgpu passes that draw a decoded frame.
//!
//! The renderer knows nothing about windows: the app creates the device and the surface,
//! hands it each new frame, and records the draw into its own render pass.

use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::Instant;

use strum::VariantArray as _;
use wgpu::util::DeviceExt as _;

use crate::blur::{Blur, Blurred};
use crate::decode::platform;
use crate::filter::{Filter, Kernel, PACKED_FORMAT, Plan, Scaled};
use crate::frame::{
    ChromaSiting, ColorMatrix, ColorSpace, DecodedFrame, FrameSize, HostPlanes, Layout, Picture,
    Plane, PlaneTextures, Planes,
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

    /// Whether there is a pixel to draw.
    fn has_pixels(&self) -> bool {
        self.width >= 1.0 && self.height >= 1.0
    }

    /// Returns its width and height.
    fn pixels(&self) -> [u32; 2] {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the size of a window"
        )]
        [self.width, self.height].map(|side| side as u32)
    }

    /// Whether `(x, y)` lies in the viewport.
    #[must_use]
    pub fn contains(&self, x: f64, y: f64) -> bool {
        let along = |at: f64, start: f32, length: f32| {
            (0.0..length.into()).contains(&(at - f64::from(start)))
        };
        along(x, self.x, self.width) && along(y, self.y, self.height)
    }

    /// Returns where the viewport's pixel at `(x, y)` lies in it, as fractions per axis: `0.0` for the
    /// first pixel and before it, `1.0` for the last one and beyond it, and the middle of the others.
    #[must_use]
    pub fn fraction_at(&self, x: f64, y: f64) -> (f64, f64) {
        let along = |at: f64, start: f32, length: f32| {
            let (pixel, length) = ((at - f64::from(start)).floor(), f64::from(length));
            if pixel <= 0.0 {
                0.0
            } else if pixel >= length - 1.0 {
                1.0
            } else {
                (pixel + 0.5) / length
            }
        };
        (along(x, self.x, self.width), along(y, self.y, self.height))
    }
}

/// How the picture is scaled to the size it is drawn at.
///
/// Each algorithm filters every plane at its own resolution, and the smoothing filters widen
/// by the downscale factor, so that they filter the reduced picture instead of aliasing.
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
    serde::Deserialize,
    serde::Serialize,
)]
#[strum(serialize_all = "lowercase")]
#[serde(rename_all = "lowercase")]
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

    /// The kernel of the algorithms that take two passes.
    fn kernel(self) -> Option<Kernel> {
        match self {
            Self::Bilinear | Self::Area => None,
            Self::Bicubic => Some(Kernel::CatmullRom),
            Self::Lanczos => Some(Kernel::Lanczos),
        }
    }
}

/// A picture is larger than the graphics device can draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "the picture has {} × {} pixels, and at most {most} × {most} can be drawn here",
    size.width,
    size.height
)]
pub struct TooLarge {
    /// The picture's size.
    pub size: FrameSize,
    /// The most pixels the device takes along each axis.
    pub most: u32,
}

/// Draws decoded frames.
pub struct VideoRenderer {
    pipelines: Arc<Pipelines>,
    sampler: wgpu::Sampler,
    conversion: wgpu::Buffer,
    color_space: ColorSpace,
    /// The picture drawn, once one arrived.
    drawn: Option<Drawn>,
    filter: Filter,
    blur: Blur,
    /// Where the rows of a host plane that are not back to back are packed for upload,
    /// kept from picture to picture.
    packed: Vec<u8>,
}

/// A draw of the picture, whose passes before the one into the window [`VideoRenderer::prepare`]
/// recorded.
#[must_use = "call draw with the pass into the window"]
pub struct Prepared<'a> {
    renderer: &'a VideoRenderer,
    drawn: &'a Drawn,
    viewport: Viewport,
    scaling: Scaling,
    blurred: Option<Blurred>,
}

impl Prepared<'_> {
    /// Draws the picture.
    pub fn draw(self, pass: &mut wgpu::RenderPass<'_>) {
        let Self {
            renderer:
                VideoRenderer {
                    pipelines,
                    filter,
                    blur,
                    ..
                },
            drawn,
            viewport:
                Viewport {
                    x,
                    y,
                    width,
                    height,
                },
            scaling,
            blurred,
        } = self;
        pass.set_viewport(x, y, width, height, 0.0, 1.0);
        if shows_sharp(blurred.as_ref()) {
            if scaling.kernel().is_none() {
                pass.set_pipeline(pipelines.one_pass(drawn.layout(), scaling));
                pass.set_bind_group(0, &drawn.bind_group, &[]);
                pass.draw(0..3, 0..1);
            } else if let Some(Plan { packed, down, .. }) = filter.plan() {
                pass.set_pipeline(pipelines.down());
                pass.set_bind_group(0, packed, &[]);
                pass.set_bind_group(1, down, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        if let Some(blurred) = blurred {
            blur.draw(pass, &blurred);
        }
    }
}

/// Whether some of the picture shows as it is, with `blurred` over it.
fn shows_sharp(blurred: Option<&Blurred>) -> bool {
    blurred.is_none_or(Blurred::shows_sharp)
}

/// The pipelines that draw pictures, and what they are created from.
///
/// A draw and the thread of [`VideoRenderer::create_ahead`] can both need one that is not there yet:
/// one of them creates it, and the other waits.
struct Pipelines {
    nv12: Readers,
    planar: Readers,
    /// The second pass of the algorithms with a kernel, whatever the layout of the picture was.
    down: OnceLock<wgpu::RenderPipeline>,
    down_layout: wgpu::PipelineLayout,
    target_format: wgpu::TextureFormat,
    shader: wgpu::ShaderModule,
    device: wgpu::Device,
}

/// The pipelines that read the planes of pictures of one [`Layout`].
struct Readers {
    bilinear: OnceLock<wgpu::RenderPipeline>,
    area: OnceLock<wgpu::RenderPipeline>,
    /// The first pass of the algorithms with a kernel.
    across: OnceLock<wgpu::RenderPipeline>,
    bind_group_layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    across_layout: wgpu::PipelineLayout,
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
pub(crate) const CONVERSION_BINDING: u32 = 3;

/// Where `video.wgsl` reads the blue chroma plane of planar pictures.
const BLUE_BINDING: u32 = 4;

/// Where `video.wgsl` reads the red chroma plane of planar pictures.
const RED_BINDING: u32 = 5;

/// How a bind group has the colour conversion.
pub(crate) fn conversion_entry() -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding: CONVERSION_BINDING,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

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

    /// The same for the first of two passes.
    fn across_entry_point(self) -> &'static str {
        match self {
            Self::Nv12 => "across_nv12",
            Self::Planar => "across_planar",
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
    /// Creates the renderer for a render target of `target_format`.
    ///
    /// Each pipeline is created when something first needs it, or before by [`Self::create_ahead`].
    ///
    /// The target should not be an sRGB format: decoded video is already gamma-encoded.
    #[must_use]
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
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
        let filter = Filter::new(device, conversion.clone());
        Self {
            pipelines: Arc::new(Pipelines::new(device, target_format, &filter)),
            filter,
            blur: Blur::new(device, target_format, sampler.clone()),
            sampler,
            conversion,
            color_space: initial_color_space,
            drawn: None,
            packed: Vec::new(),
        }
    }

    /// Lets a thread create every pipeline, as a driver can take seconds to compile them: those for
    /// `first`, then those for area, which the blur needs, then the others.
    ///
    /// Without the renderer, the thread ends once it has created the pipeline that it is at.
    /// A process that returns from `main` meanwhile can crash in the driver's exit handlers.
    #[must_use = "whoever closes the surface has to wait for the thread with OpenGL"]
    pub fn create_ahead(&self, first: Scaling) -> Option<JoinHandle<()>> {
        let pipelines = Arc::downgrade(&self.pipelines);
        let started = std::thread::Builder::new()
            .name("shaders".into())
            .spawn(move || {
                let create_all = || {
                    for &scaling in [first, Scaling::Area].iter().chain(Scaling::all()) {
                        for layout in [Layout::Nv12, Layout::Planar] {
                            if scaling.kernel().is_some() {
                                pipelines.upgrade()?.across(layout);
                                pipelines.upgrade()?.down();
                            } else {
                                pipelines.upgrade()?.one_pass(layout, scaling);
                            }
                        }
                    }
                    Some(())
                };
                create_all();
            });
        started
            .inspect_err(|err| {
                tracing::warn!(%err, "the video pipelines are created only as they are needed");
            })
            .ok()
    }

    /// Returns the size of the picture drawn, once one has arrived.
    #[must_use]
    pub fn frame_size(&self) -> Option<FrameSize> {
        self.drawn.as_ref().map(|drawn| drawn.size)
    }

    /// Whether the picture drawn is in images the decoder reuses when the picture is
    /// replaced, as the Vulkan pool does.
    ///
    /// Such a picture should be replaced only once the GPU has finished every draw submitted
    /// so far, as the decoder has to create other images as long as one still samples these.
    /// Pictures that each have a backing of their own, such as macOS's Metal textures, return
    /// `false`.
    #[must_use]
    pub fn draws_decoder_images(&self) -> bool {
        platform::GpuPicture::REUSES_IMAGES
            && matches!(
                self.drawn,
                Some(Drawn {
                    source: Source::Gpu(_),
                    ..
                })
            )
    }

    /// Makes `frame` the picture to draw, replacing the one drawn.
    ///
    /// A picture in host memory is uploaded at once, from the decoder's planes as they are
    /// when their rows lie back to back, and packed first otherwise; a picture on the GPU
    /// is sampled where it is, so `device` has to be the decoder's.
    /// The first picture of a layout also waits for the pipeline that blurs it, as a banner fades in
    /// right after.
    /// When [`Self::draws_decoder_images`], the GPU should have finished every draw submitted
    /// so far.
    ///
    /// # Errors
    ///
    /// Returns [`TooLarge`] for a picture larger than `device` takes textures; the previous
    /// picture stays.
    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: DecodedFrame,
    ) -> Result<(), TooLarge> {
        let size = frame.size();
        let most = device.limits().max_texture_dimension_2d;
        if size.width > most || size.height > most {
            return Err(TooLarge { size, most });
        }
        let color_space = frame.color_space();
        self.pipelines.one_pass(frame.layout(), Scaling::Area);
        match frame.picture {
            Picture::Host(picture) => self.install_host(device, queue, size, &picture.planes()),
            Picture::Gpu(picture) => {
                let PlaneTextures { luma, chroma } = picture.textures();
                let bind_group = self.create_bind_group(device, Planes::Nv12([luma, chroma]));
                self.drawn = Some(Drawn {
                    size,
                    bind_group,
                    source: Source::Gpu(picture),
                });
            }
        }
        self.set_color_space(queue, color_space);
        Ok(())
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
                write_plane(queue, texture, *plane, &mut self.packed);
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

    /// Prepares to draw the picture into `viewport`, scaled with `scaling` and blurred by a Gaussian of
    /// the standard deviation `blur`, a share of the picture's width of at most 1/480.
    ///
    /// What takes passes of its own goes into `encoder`, so before the one that draws.
    /// Returns `None` where nothing is to be drawn: before the first picture, and without a pixel.
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        viewport: Viewport,
        scaling: Scaling,
        blur: f32,
    ) -> Option<Prepared<'_>> {
        let drawn = self.drawn.as_ref().filter(|_| viewport.has_pixels())?;
        let blurred = if blur > 0.0 {
            {
                let mut pass = self
                    .blur
                    .shrink(device, encoder, drawn.size, viewport.width);
                pass.set_pipeline(self.pipelines.one_pass(drawn.layout(), Scaling::Area));
                pass.set_bind_group(0, &drawn.bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
            self.blur.filter(queue, encoder, blur)
        } else {
            None
        };
        let kernel = scaling.kernel();
        if kernel.is_none() {
            self.filter.clear();
        }
        if let Some(kernel) = kernel.filter(|_| shows_sharp(blurred.as_ref())) {
            let scaled = Scaled {
                kernel,
                picture: drawn.size,
                siting: self.color_space.chroma_siting,
                pixels: viewport.pixels(),
            };
            let Plan {
                across, between, ..
            } = self.filter.prepare(device, queue, scaled);
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("video across"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: between,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..wgpu::RenderPassDescriptor::default()
            });
            pass.set_pipeline(self.pipelines.across(drawn.layout()));
            pass.set_bind_group(0, &drawn.bind_group, &[]);
            pass.set_bind_group(1, across, &[]);
            pass.draw(0..3, 0..1);
        }
        Some(Prepared {
            renderer: self,
            drawn: self.drawn.as_ref()?,
            viewport,
            scaling,
            blurred,
        })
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
                layout: &self.pipelines.readers(layout).bind_group_layout,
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

impl Readers {
    fn new(device: &wgpu::Device, layout: Layout, weights_layout: &wgpu::BindGroupLayout) -> Self {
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
        let sampler = wgpu::BindGroupLayoutEntry {
            binding: SAMPLER_BINDING,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let entries: Vec<_> = textures.chain([sampler, conversion_entry()]).collect();
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video"),
            entries: &entries,
        });
        Self {
            bilinear: OnceLock::new(),
            area: OnceLock::new(),
            across: OnceLock::new(),
            pipeline_layout: pipeline_layout(device, &[Some(&bind_group_layout)]),
            across_layout: pipeline_layout(
                device,
                &[Some(&bind_group_layout), Some(weights_layout)],
            ),
            bind_group_layout,
        }
    }
}

impl Pipelines {
    fn new(
        device: &wgpu::Device,
        target_format: wgpu::TextureFormat,
        Filter {
            weights_layout,
            packed_layout,
            ..
        }: &Filter,
    ) -> Self {
        Self {
            nv12: Readers::new(device, Layout::Nv12, weights_layout),
            planar: Readers::new(device, Layout::Planar, weights_layout),
            down: OnceLock::new(),
            down_layout: pipeline_layout(device, &[Some(packed_layout), Some(weights_layout)]),
            target_format,
            shader: device.create_shader_module(wgpu::include_wgsl!("video.wgsl")),
            device: device.clone(),
        }
    }

    fn readers(&self, layout: Layout) -> &Readers {
        match layout {
            Layout::Nv12 => &self.nv12,
            Layout::Planar => &self.planar,
        }
    }

    /// Returns the pipeline that scales pictures of `layout` in one pass, with area if `scaling` is that
    /// and bilinear otherwise, and creates it if nothing has yet, as the others do.
    fn one_pass(&self, layout: Layout, scaling: Scaling) -> &wgpu::RenderPipeline {
        let readers = self.readers(layout);
        let area = scaling == Scaling::Area;
        let pipeline = if area {
            &readers.area
        } else {
            &readers.bilinear
        };
        pipeline.get_or_init(|| {
            self.create(
                &readers.pipeline_layout,
                layout.fragment_entry_point(),
                &[("AREA", f64::from(area))],
                self.target_format,
            )
        })
    }

    /// Returns the pipeline of the first of two passes for pictures of `layout`.
    fn across(&self, layout: Layout) -> &wgpu::RenderPipeline {
        let readers = self.readers(layout);
        readers.across.get_or_init(|| {
            self.create(
                &readers.across_layout,
                layout.across_entry_point(),
                &[],
                PACKED_FORMAT,
            )
        })
    }

    /// Returns the pipeline of the second of two passes.
    fn down(&self) -> &wgpu::RenderPipeline {
        self.down
            .get_or_init(|| self.create(&self.down_layout, "down", &[], self.target_format))
    }

    fn create(
        &self,
        layout: &wgpu::PipelineLayout,
        entry_point: &str,
        constants: &[(&str, f64)],
        format: wgpu::TextureFormat,
    ) -> wgpu::RenderPipeline {
        let started = Instant::now();
        let pipeline = self
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("video"),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: &self.shader,
                    entry_point: Some("vertex_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &self.shader,
                    entry_point: Some(entry_point),
                    compilation_options: wgpu::PipelineCompilationOptions {
                        constants,
                        ..wgpu::PipelineCompilationOptions::default()
                    },
                    targets: &[Some(format.into())],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            });
        tracing::debug!(
            entry_point,
            ?constants,
            took = ?started.elapsed(),
            "created a video pipeline"
        );
        pipeline
    }
}

fn pipeline_layout(
    device: &wgpu::Device,
    bind_group_layouts: &[Option<&wgpu::BindGroupLayout>],
) -> wgpu::PipelineLayout {
    device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("video"),
        bind_group_layouts,
        immediate_size: 0,
    })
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
///
/// `write_texture` takes one slice, which for rows that are not back to back would span the
/// padding between them, bytes the decoder may never have written.
/// Such rows are packed into `packed` first, which keeps its memory for the next picture.
fn write_plane(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    plane: Plane<'_>,
    packed: &mut Vec<u8>,
) {
    let bytes = if let Some(bytes) = plane.contiguous() {
        bytes
    } else {
        packed.clear();
        for row in plane.rows() {
            packed.extend_from_slice(row);
        }
        packed.as_slice()
    };
    queue.write_texture(
        texture.as_image_copy(),
        bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(plane.row_bytes()),
            rows_per_image: Some(plane.row_count()),
        },
        wgpu::Extent3d {
            width: texture.width(),
            height: plane.row_count(),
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
        chroma_offset: [
            color_space.chroma_siting.horizontal.offset(),
            color_space.chroma_siting.vertical.offset(),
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
    use crate::frame::Siting;
    use googletest::prelude::*;
    use jetkvm_desktop_offscreen::{Gpu, Target};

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

    /// Chroma on the first luma sample moves the chroma position a quarter sample on, chroma
    /// midway none, and chroma on the second a quarter sample back.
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
            offset(Siting::First, Siting::Midway),
            eq([0.25, 0.0, 0.0, 0.0])
        );
        assert_that!(
            offset(Siting::Midway, Siting::First),
            eq([0.0, 0.25, 0.0, 0.0])
        );
        assert_that!(
            offset(Siting::First, Siting::Second),
            eq([0.25, -0.25, 0.0, 0.0])
        );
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
            // Each fixture plane holds its rows back to back, no more.
            let chroma = self.size.chroma();
            let luma = Plane::packed(&self.luma, self.size.width);
            match layout {
                Layout::Nv12 => {
                    Planes::Nv12([luma, Plane::packed(&self.interleaved, chroma.width * 2)])
                }
                Layout::Planar => Planes::Planar([
                    luma,
                    Plane::packed(&self.blue, chroma.width),
                    Plane::packed(&self.red, chroma.width),
                ]),
            }
        }
    }

    /// Shows `picture` as `layout` with `color_space` in `renderer`.
    fn show(
        gpu: &Gpu,
        renderer: &mut VideoRenderer,
        picture: &TestPicture,
        layout: Layout,
        color_space: ColorSpace,
    ) {
        renderer.install_host(
            &gpu.device,
            &gpu.queue,
            picture.size,
            &picture.planes(layout),
        );
        renderer.set_color_space(&gpu.queue, color_space);
    }

    /// Draws the picture `renderer` shows into `viewport` of a target of `width` by
    /// `height` pixels with `scaling`, blurred by `blur`, and returns the target's RGBA pixels in rows.
    fn draw_into(
        gpu: &Gpu,
        renderer: &mut VideoRenderer,
        [width, height]: [u32; 2],
        viewport: Viewport,
        scaling: Scaling,
        blur: f32,
    ) -> Vec<[u8; 4]> {
        let Gpu { device, queue, .. } = gpu;
        let target = Target::new(gpu, width, height, wgpu::TextureFormat::Rgba8Unorm);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let prepared = renderer
            .prepare(device, queue, &mut encoder, viewport, scaling, blur)
            .expect("a picture and a pixel to draw it on");
        prepared.draw(&mut target.pass(&mut encoder, None));
        target.pixels(gpu, encoder).expect("the target reads back")
    }

    /// The levels of the samples are those of the picture.
    const FULL_RANGE: ColorSpace = ColorSpace {
        matrix: ColorMatrix::Bt709,
        full_range: true,
        chroma_siting: ChromaSiting {
            horizontal: Siting::First,
            vertical: Siting::Midway,
        },
    };

    /// Draws the picture `renderer` shows over all of a target of `size`, blurred by `blur`.
    fn draw_blurred(
        gpu: &Gpu,
        renderer: &mut VideoRenderer,
        size: [u32; 2],
        scaling: Scaling,
        blur: f32,
    ) -> Vec<[u8; 4]> {
        draw_into(gpu, renderer, size, all_of(size), scaling, blur)
    }

    /// Returns all of a target of `size`.
    fn all_of(size: [u32; 2]) -> Viewport {
        #[expect(clippy::cast_precision_loss, reason = "test targets")]
        let [width, height] = size.map(|side| side as f32);
        Viewport {
            x: 0.0,
            y: 0.0,
            width,
            height,
        }
    }

    /// Draws the picture `renderer` shows over all of a target of `size` with `scaling`.
    fn draw(
        gpu: &Gpu,
        renderer: &mut VideoRenderer,
        size: [u32; 2],
        scaling: Scaling,
    ) -> Vec<[u8; 4]> {
        draw_into(gpu, renderer, size, all_of(size), scaling, 0.0)
    }

    /// Opens a device on the test adapter.
    fn gpu() -> Gpu {
        Gpu::new(wgpu::Features::empty()).expect("a GPU adapter")
    }

    /// A field of a level a little above black or below white keeps its level through
    /// every algorithm, layout, range and size, at every phase and border, so the weights of
    /// every tap set sum to one and no level clips.
    #[test]
    #[ignore = "draws on a GPU adapter"]
    fn flat_fields_keep_their_level() {
        let gpu = gpu();
        let mut renderer = VideoRenderer::new(&gpu.device, wgpu::TextureFormat::Rgba8Unorm);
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
            // Levels several steps in from black and white, so that taking a picture for the
            // other range moves them, or clips them, by more than a level.
            let levels = if full_range {
                [(8, 8.0), (247, 247.0)]
            } else {
                [(24, 9.3), (226, 244.5)]
            };
            for (level, expected) in levels {
                let picture = TestPicture::new(size, |_, _| level, |_, _| [128, 128]);
                for layout in [Layout::Nv12, Layout::Planar] {
                    show(&gpu, &mut renderer, &picture, layout, color_space);
                    for &scaling in Scaling::all() {
                        for target in [[5, 3], [13, 9], [101, 67]] {
                            for pixel in draw(&gpu, &mut renderer, target, scaling) {
                                for channel in &pixel[..3] {
                                    assert_that!(
                                        f64::from(*channel),
                                        near(expected, 1.0),
                                        "{scaling} {layout:?} full range {full_range} at \
                                         {target:?}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// The weight `scaling` gives a texel `distance` texels from the output pixel's centre,
    /// for a pixel that covers `footprint` texels: the shader's kernel, in double precision.
    fn reference_weight(scaling: Scaling, distance: f64, footprint: f64) -> f64 {
        let sinc = |x: f64| {
            if x == 0.0 {
                1.0
            } else {
                (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
            }
        };
        // Bicubic and Lanczos widen by the footprint when it is more than one texel, until
        // they reach 16 texels either side.
        let widest = if scaling == Scaling::Lanczos {
            16.0 / 3.0
        } else {
            8.0
        };
        let x = (distance / footprint.clamp(1.0, widest)).abs();
        match scaling {
            // One bilinear sample, which never widens.
            Scaling::Bilinear => (1.0 - distance.abs()).max(0.0),
            // Area weighs the overlap of the texel, from `distance - 0.5` to `distance + 0.5`,
            // with the pixel.
            Scaling::Area => ((distance + 0.5).min(0.5 * footprint)
                - (distance - 0.5).max(-0.5 * footprint))
            .max(0.0),
            Scaling::Bicubic if x < 1.0 => (1.5 * x - 2.5) * x * x + 1.0,
            Scaling::Bicubic if x < 2.0 => ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0,
            Scaling::Lanczos if x < 3.0 => sinc(x) * sinc(x / 3.0),
            Scaling::Bicubic | Scaling::Lanczos => 0.0,
        }
    }

    /// Returns `values`, a line of texels, filtered with `scaling` into `pixels` output
    /// pixels, with the line's ends repeated beyond it as the sampler repeats them.
    fn reference_line(values: &[f64], pixels: usize, scaling: Scaling) -> Vec<f64> {
        #[expect(clippy::cast_precision_loss, reason = "short test lines")]
        let footprint = values.len() as f64 / pixels as f64;
        reference_axis(values, footprint, 0.0, pixels, scaling)
    }

    /// The same for pixels that each cover `footprint` texels, the first from `shift` on.
    fn reference_axis(
        values: &[f64],
        footprint: f64,
        shift: f64,
        pixels: usize,
        scaling: Scaling,
    ) -> Vec<f64> {
        let last = values.len() - 1;
        let end = i64::try_from(values.len()).expect("a short line");
        (0..pixels)
            .map(|pixel| {
                #[expect(clippy::cast_precision_loss, reason = "short test lines")]
                let centre = (pixel as f64 + 0.5) * footprint + shift;
                // Every texel the widest kernel reaches, the repeated ones included.
                let (sum, total) = (-17..=end + 17)
                    .map(|texel| {
                        #[expect(clippy::cast_precision_loss, reason = "short test lines")]
                        let distance = texel as f64 + 0.5 - centre;
                        let value = values[usize::try_from(texel).unwrap_or(0).min(last)];
                        (value, reference_weight(scaling, distance, footprint))
                    })
                    .fold((0.0, 0.0), |(sum, total), (value, weight)| {
                        (sum + value * weight, total + weight)
                    });
                sum / total
            })
            .collect()
    }

    /// Noise in every plane, whose kernels overlap in both directions at once, matches a CPU reference
    /// at every pixel up to the corners, for every algorithm, both layouts and every siting, in a
    /// picture of an odd size, one to one, enlarged and shrunk beyond where the kernels stop widening.
    #[test]
    #[ignore = "draws on a GPU adapter"]
    fn noise_matches_the_kernels_in_both_directions() {
        const SIZE: FrameSize = FrameSize {
            width: 37,
            height: 23,
        };
        let gpu = gpu();
        let mut renderer = VideoRenderer::new(&gpu.device, wgpu::TextureFormat::Rgba8Unorm);
        // From 64 to 191, so that little clips.
        let noise = |x: u32, y: u32, plane: u32| {
            let mixed = (x + 64 * y + 4096 * plane + 1).wrapping_mul(2_654_435_761);
            64 + (mixed >> 25) as u8
        };
        let picture = TestPicture::new(
            SIZE,
            |x, y| noise(x, y, 0),
            |x, y| [noise(x, y, 1), noise(x, y, 2)],
        );
        // Filters a plane along its rows, and then what that makes along its columns.
        let plane = |values: &[u8],
                     columns: u32,
                     per_luma: f64,
                     shifts: [f64; 2],
                     target: [u32; 2],
                     scaling| {
            let [width, height] = target;
            let footprints = [
                per_luma * f64::from(SIZE.width) / f64::from(width),
                per_luma * f64::from(SIZE.height) / f64::from(height),
            ];
            let rows: Vec<Vec<f64>> = values
                .chunks(columns as usize)
                .map(|row| {
                    let row: Vec<f64> = row.iter().copied().map(f64::from).collect();
                    reference_axis(&row, footprints[0], shifts[0], width as usize, scaling)
                })
                .collect();
            let columns: Vec<Vec<f64>> = (0..width as usize)
                .map(|x| {
                    let column: Vec<f64> = rows.iter().map(|row| row[x]).collect();
                    reference_axis(&column, footprints[1], shifts[1], height as usize, scaling)
                })
                .collect();
            move |x: usize, y: usize| columns[x][y]
        };
        let sitings = [Siting::First, Siting::Midway, Siting::Second];
        for (horizontal, vertical) in sitings
            .into_iter()
            .flat_map(|one| sitings.map(|two| (one, two)))
        {
            let color_space = ColorSpace {
                chroma_siting: ChromaSiting {
                    horizontal,
                    vertical,
                },
                ..FULL_RANGE
            };
            let shifts = [horizontal, vertical].map(|siting| f64::from(siting.offset()));
            for &scaling in Scaling::all() {
                // A sampler blends two texels in steps of 1/256, in each direction, and some round them
                // down.
                let tolerance = if scaling.kernel().is_some() { 1.0 } else { 3.5 };
                for target in [[37, 23], [33, 20], [19, 46], [101, 67], [5, 3], [1, 1]] {
                    let chroma = SIZE.chroma().width;
                    let luma = plane(&picture.luma, SIZE.width, 1.0, [0.0; 2], target, scaling);
                    let blue = plane(&picture.blue, chroma, 0.5, shifts, target, scaling);
                    let red = plane(&picture.red, chroma, 0.5, shifts, target, scaling);
                    for layout in [Layout::Nv12, Layout::Planar] {
                        show(&gpu, &mut renderer, &picture, layout, color_space);
                        let drawn = draw(&gpu, &mut renderer, target, scaling);
                        for (index, pixel) in drawn.iter().enumerate() {
                            let (x, y) = (index % target[0] as usize, index / target[0] as usize);
                            let (level, cb, cr) =
                                (luma(x, y), blue(x, y) - 128.0, red(x, y) - 128.0);
                            // BT.709
                            let expected = [
                                level + 1.5748 * cr,
                                level - 0.1873 * cb - 0.4681 * cr,
                                level + 1.8556 * cb,
                            ];
                            for (channel, expected) in pixel.iter().zip(expected) {
                                assert_that!(
                                    f64::from(*channel),
                                    near(expected.clamp(0.0, 255.0), tolerance),
                                    "{scaling} {layout:?} {horizontal:?} {vertical:?} at {x}, {y} \
                                     of {target:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// A sharp luma edge, whose filtered values swing negative weights across it, matches a
    /// CPU reference of each algorithm's kernel at every pixel phase, shrunk as 3840 to 2560
    /// pixels do and further, down to one pixel, and enlarged, along each axis.
    #[test]
    #[ignore = "draws on a GPU adapter"]
    fn edges_match_the_kernels() {
        let gpu = gpu();
        let mut renderer = VideoRenderer::new(&gpu.device, wgpu::TextureFormat::Rgba8Unorm);
        let color_space = ColorSpace {
            matrix: ColorMatrix::Bt709,
            full_range: true,
            chroma_siting: ChromaSiting::default(),
        };
        let length = 48;
        let line: Vec<u8> = (0..length)
            .map(|texel| if texel < 20 { 224 } else { 32 })
            .collect();
        let values: Vec<f64> = line.iter().copied().map(f64::from).collect();
        for &scaling in Scaling::all() {
            for pixels in [32, 19, 1, 72] {
                let expected = reference_line(&values, pixels, scaling);
                for across in [true, false] {
                    let (size, target) = if across {
                        (
                            FrameSize {
                                width: 48,
                                height: 4,
                            },
                            [pixels, 4],
                        )
                    } else {
                        (
                            FrameSize {
                                width: 4,
                                height: 48,
                            },
                            [4, pixels],
                        )
                    };
                    let picture = TestPicture::new(
                        size,
                        |x, y| line[if across { x } else { y } as usize],
                        |_, _| [128, 128],
                    );
                    show(&gpu, &mut renderer, &picture, Layout::Planar, color_space);
                    #[expect(clippy::cast_possible_truncation, reason = "short test lines")]
                    let drawn = draw(&gpu, &mut renderer, target.map(|side| side as u32), scaling);
                    for (pixel, expected) in expected.iter().enumerate() {
                        let [red, ..] = if across {
                            drawn[pixel]
                        } else {
                            drawn[pixel * 4]
                        };
                        assert_that!(
                            f64::from(red),
                            near(*expected, 1.5),
                            "{scaling} at {pixels} pixels {}, pixel {pixel}",
                            if across { "across" } else { "down" }
                        );
                    }
                }
            }
        }
    }

    /// Returns `values`, a line of texels, filtered by area into `pixels` output pixels that
    /// each cover more texels than area's taps can weigh exactly: the taps spread evenly over
    /// each pixel's footprint, each a bilinear sample at the middle of its equal share.
    fn reference_spread(values: &[f64], pixels: usize) -> Vec<f64> {
        let last = values.len() - 1;
        let texel = |index: f64| {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "indices within a short test line"
            )]
            let index = index.max(0.0) as usize;
            values[index.min(last)]
        };
        #[expect(clippy::cast_precision_loss, reason = "short test lines")]
        let footprint = values.len() as f64 / pixels as f64;
        let share = footprint / 64.0;
        (0..pixels)
            .map(|pixel| {
                #[expect(clippy::cast_precision_loss, reason = "short test lines")]
                let start = pixel as f64 * footprint;
                let sum: f64 = (0..64)
                    .map(|tap| {
                        let position = start + (f64::from(tap) + 0.5) * share - 0.5;
                        let fraction = position - position.floor();
                        texel(position.floor()) * (1.0 - fraction)
                            + texel(position.floor() + 1.0) * fraction
                    })
                    .sum();
                sum / 64.0
            })
            .collect()
    }

    /// Area keeps its taps within its budget past 128 texels per pixel, and spreads them over
    /// the whole footprint, so an edge anywhere in it still counts as a CPU reference of the
    /// spread taps has it.
    #[test]
    #[ignore = "draws on a GPU adapter"]
    fn area_spreads_its_taps_past_the_budget() {
        let gpu = gpu();
        let mut renderer = VideoRenderer::new(&gpu.device, wgpu::TextureFormat::Rgba8Unorm);
        let color_space = ColorSpace {
            matrix: ColorMatrix::Bt709,
            full_range: true,
            chroma_siting: ChromaSiting::default(),
        };
        let length = 301;
        let line: Vec<u8> = (0..length)
            .map(|texel| if texel < 97 { 224 } else { 32 })
            .collect();
        let values: Vec<f64> = line.iter().copied().map(f64::from).collect();
        let size = FrameSize {
            width: length,
            height: 4,
        };
        let picture = TestPicture::new(size, |x, _| line[x as usize], |_, _| [128, 128]);
        show(&gpu, &mut renderer, &picture, Layout::Planar, color_space);
        for pixels in [1, 2] {
            let expected = reference_spread(&values, pixels);
            #[expect(clippy::cast_possible_truncation, reason = "two pixels")]
            let drawn = draw(&gpu, &mut renderer, [pixels as u32, 4], Scaling::Area);
            for (pixel, expected) in expected.iter().enumerate() {
                let [red, ..] = drawn[pixel];
                assert_that!(
                    f64::from(red),
                    near(*expected, 1.5),
                    "{pixels} pixels, pixel {pixel}"
                );
            }
        }
    }

    /// A chroma edge lands where the chroma siting puts it, for every algorithm, both
    /// layouts and every siting, in a picture of an odd size: drawn one to one, the colours
    /// either side of it mirror each other around the edge's midpoint, which lies on a pixel
    /// when the chroma sits on a luma sample and between two pixels when it sits midway.
    #[test]
    #[ignore = "draws on a GPU adapter"]
    fn chroma_edges_follow_the_siting() {
        let gpu = gpu();
        let mut renderer = VideoRenderer::new(&gpu.device, wgpu::TextureFormat::Rgba8Unorm);
        let size = FrameSize {
            width: 17,
            height: 15,
        };
        let (low, high) = (96, 160);
        let blue = |pixels: &[[u8; 4]], x: usize, y: usize| f64::from(pixels[y * 17 + x][2]);
        // The step between chroma samples 3 and 4 lies at chroma position 4, which luma
        // position 7.5 reaches with chroma on the first luma sample, 8 midway and 8.5 on the
        // second: the pixels whose colours mirror each other at each distance from it.
        let mirrored = |siting, distance: usize| match siting {
            Siting::First => [7 - distance, 7 + distance],
            Siting::Midway => [7 - distance, 8 + distance],
            Siting::Second => [8 - distance, 8 + distance],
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
        for [horizontal, vertical] in [
            [Siting::First, Siting::Midway],
            [Siting::Midway, Siting::First],
            [Siting::First, Siting::Second],
        ] {
            let color_space = ColorSpace {
                matrix: ColorMatrix::Bt709,
                full_range: false,
                chroma_siting: ChromaSiting {
                    horizontal,
                    vertical,
                },
            };
            for layout in [Layout::Nv12, Layout::Planar] {
                for &scaling in Scaling::all() {
                    let mut drawn = |picture| {
                        show(&gpu, &mut renderer, picture, layout, color_space);
                        draw(&gpu, &mut renderer, [17, 15], scaling)
                    };
                    let middle = blue(&drawn(&flat), 8, 8);
                    let across = drawn(&columns);
                    let down = drawn(&rows);
                    let context = format!("{scaling} {layout:?} {horizontal:?} {vertical:?}");
                    for distance in 0..3 {
                        let [left, right] = mirrored(horizontal, distance);
                        assert_that!(
                            blue(&across, left, 7) + blue(&across, right, 7),
                            near(2.0 * middle, 2.0),
                            "{context}: columns {left} and {right}"
                        );
                        let [top, bottom] = mirrored(vertical, distance);
                        assert_that!(
                            blue(&down, 8, top) + blue(&down, 8, bottom),
                            near(2.0 * middle, 2.0),
                            "{context}: rows {top} and {bottom}"
                        );
                    }
                }
            }
        }
    }

    /// Returns `values`, a line of a picture, as a Gaussian of the standard deviation `deviation`
    /// texels leaves it in `pixels` pixels, with the ends repeated beyond it.
    fn reference_gaussian(values: &[f64], pixels: usize, deviation: f64) -> Vec<f64> {
        #[expect(clippy::cast_precision_loss, reason = "a line of a test picture")]
        let (texels, count) = (values.len() as f64, pixels as f64);
        (0..pixels)
            .map(|pixel| {
                #[expect(clippy::cast_precision_loss, reason = "a pixel of a test target")]
                let centre = (pixel as f64 + 0.5) * texels / count - 0.5;
                let (mut sum, mut total) = (0.0, 0.0);
                for step in -20..=20 {
                    #[expect(clippy::cast_possible_truncation, reason = "within a test picture")]
                    let texel = centre.round() as i32 + step;
                    let distance = (f64::from(texel) - centre) / deviation;
                    let weight = (-0.5 * distance * distance).exp();
                    let within = usize::try_from(texel).unwrap_or(0).min(values.len() - 1);
                    sum += weight * values[within];
                    total += weight;
                }
                sum / total
            })
            .collect()
    }

    /// The strongest blur is what a Gaussian makes of the picture, whatever its layout and the size of
    /// the window.
    ///
    /// The picture has an edge, a thin line and stripes about as fine as letters, which a copy that is
    /// too coarse would turn into a pattern of its own.
    #[test]
    #[ignore = "draws on a GPU adapter"]
    fn the_blur_is_a_gaussian() {
        const WIDTH: u16 = 1920;
        let gpu = gpu();
        let mut renderer = VideoRenderer::new(&gpu.device, wgpu::TextureFormat::Rgba8Unorm);
        let level = |x: u32| match x {
            0..200 => 24,
            300 => 226,
            400..1400 if x % 9 < 4 => 226,
            1600.. => 200,
            _ => 60,
        };
        let picture = TestPicture::new(
            FrameSize {
                width: WIDTH.into(),
                height: 1080,
            },
            |x, _| level(x),
            |_, _| [128, 128],
        );
        let line: Vec<f64> = (0..WIDTH).map(|x| f64::from(level(x.into()))).collect();
        for layout in [Layout::Nv12, Layout::Planar] {
            show(&gpu, &mut renderer, &picture, layout, FULL_RANGE);
            for (width, height) in [(960_u16, 540_u16), (1920, 1080), (3840, 2160)] {
                let size = [width.into(), height.into()];
                let pixels = draw_blurred(
                    &gpu,
                    &mut renderer,
                    size,
                    Scaling::Area,
                    4.0 / f32::from(WIDTH),
                );
                let row = &pixels[usize::from(height / 2) * usize::from(width)..];
                let reference = reference_gaussian(&line, width.into(), 4.0);
                for (x, (pixel, expected)) in row.iter().zip(reference).enumerate() {
                    assert_that!(
                        f64::from(pixel[0]),
                        near(expected, 5.0),
                        "{layout:?} at {x} of {width}"
                    );
                }
            }
        }
    }

    /// Fine stripes blur to their mean wherever they lie, so that a page that scrolls does not pulse,
    /// neither in brightness nor in color, also in a narrow window while the blur comes.
    #[test]
    #[ignore = "draws on a GPU adapter"]
    fn moving_stripes_blur_to_one_level() {
        let gpu = gpu();
        let mut renderer = VideoRenderer::new(&gpu.device, wgpu::TextureFormat::Rgba8Unorm);
        for (width, period, [target, height], strength) in [
            (1920, 3_u8, [960, 270], 1.0),
            (3840, 3, [960, 270], 1.0),
            (2560, 5, [256, 54], 0.25),
        ] {
            let size = FrameSize { width, height: 540 };
            let mean = |light: f64, dark: f64| dark + (light - dark) / f64::from(period);
            let (level, blue) = (mean(226.0, 24.0), mean(218.0, 128.0) - 128.0);
            // BT.709
            let expected = [level, level - 0.1873 * blue, level + 1.8556 * blue];
            for layout in [Layout::Nv12, Layout::Planar] {
                for place in 0..period.into() {
                    let stripe = move |x: u32| (x + place).is_multiple_of(period.into());
                    let picture = TestPicture::new(
                        size,
                        |x, _| if stripe(x) { 226 } else { 24 },
                        |x, _| [if stripe(x) { 218 } else { 128 }, 128],
                    );
                    show(&gpu, &mut renderer, &picture, layout, FULL_RANGE);
                    let size = [target, height];
                    let pixels =
                        draw_blurred(&gpu, &mut renderer, size, Scaling::Area, strength / 480.0);
                    // Away from the ends of the line
                    let (target, height) = (target as usize, height as usize);
                    for pixel in &pixels[height / 2 * target + target / 8..][..target * 3 / 4] {
                        for (channel, expected) in pixel.iter().zip(expected) {
                            assert_that!(
                                f64::from(*channel),
                                near(expected, 1.5),
                                "{layout:?} of {width} at {place}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// The blur grows from the sharp picture on without a jump, and a plain draw after it is sharp.
    #[test]
    #[ignore = "draws on a GPU adapter"]
    fn the_blur_begins_at_the_sharp_picture() {
        const STEPS: u8 = 100;
        // Shrunk, as the algorithms all draw the same one to one.
        const TARGET: [u32; 2] = [1500, 47];
        let gpu = gpu();
        let mut renderer = VideoRenderer::new(&gpu.device, wgpu::TextureFormat::Rgba8Unorm);
        let size = FrameSize {
            width: 1920,
            height: 60,
        };
        let stripes = |x: u32, _| if x % 60 < 30 { 24 } else { 226 };
        let picture = TestPicture::new(size, stripes, |_, _| [128, 128]);
        show(&gpu, &mut renderer, &picture, Layout::Nv12, FULL_RANGE);
        for &scaling in Scaling::all() {
            let sharp = draw(&gpu, &mut renderer, TARGET, scaling);
            let mut before = sharp.clone();
            for step in 1..=STEPS {
                let blur = f32::from(step) / f32::from(STEPS) / 480.0;
                let pixels = draw_blurred(&gpu, &mut renderer, TARGET, scaling, blur);
                for (x, (pixel, before)) in pixels.iter().zip(&before).take(1500).enumerate() {
                    let [level, before] = [pixel, before].map(|&[level, ..]| f64::from(level));
                    assert_that!(level, near(before, 6.0), "{scaling} at {x} in step {step}");
                }
                before = pixels;
            }
            let after = draw(&gpu, &mut renderer, TARGET, scaling);
            assert!(
                after == sharp,
                "a plain draw with {scaling} is not the plain picture"
            );
        }
    }

    /// A picture letterboxed one to one into a viewport at an odd origin keeps every pixel,
    /// a checkerboard of near-black and near-white, with every algorithm, and leaves the
    /// bars around it as they were cleared.
    #[test]
    #[ignore = "draws on a GPU adapter"]
    fn letterboxed_pictures_keep_their_pixels() {
        let gpu = gpu();
        let mut renderer = VideoRenderer::new(&gpu.device, wgpu::TextureFormat::Rgba8Unorm);
        let size = FrameSize {
            width: 33,
            height: 19,
        };
        let light = |x: usize, y: usize| (x + y).is_multiple_of(2);
        let picture = TestPicture::new(
            size,
            |x, y| {
                if light(x as usize, y as usize) {
                    226
                } else {
                    24
                }
            },
            |_, _| [128, 128],
        );
        let color_space = ColorSpace {
            matrix: ColorMatrix::Bt709,
            full_range: false,
            chroma_siting: ChromaSiting::default(),
        };
        let viewport = Viewport {
            x: 3.0,
            y: 5.0,
            width: 33.0,
            height: 19.0,
        };
        for layout in [Layout::Nv12, Layout::Planar] {
            show(&gpu, &mut renderer, &picture, layout, color_space);
            for &scaling in Scaling::all() {
                let pixels = draw_into(&gpu, &mut renderer, [40, 30], viewport, scaling, 0.0);
                for (y, row) in pixels.chunks(40).enumerate() {
                    for (x, pixel) in row.iter().enumerate() {
                        let expected = if !(3..36).contains(&x) || !(5..24).contains(&y) {
                            [0.0; 4]
                        } else if light(x - 3, y - 5) {
                            [244.5, 244.5, 244.5, 255.0]
                        } else {
                            [9.3, 9.3, 9.3, 255.0]
                        };
                        for (channel, expected) in pixel.iter().zip(expected) {
                            assert_that!(
                                f64::from(*channel),
                                near(expected, 1.0),
                                "{scaling} {layout:?} at {x}, {y}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// A 16:9 picture in a wider target gets bars left and right, and its first and last pixels are
    /// the ends of the positions in it.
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

        for (x, y, inside) in [
            (199.9, 450.0, false),
            (200.0, 0.0, true),
            (1799.9, 899.9, true),
            (1800.0, 450.0, false),
        ] {
            assert_that!(viewport.contains(x, y), eq(inside), "{x}, {y}");
        }
        assert_that!(viewport.fraction_at(200.9, 0.0), eq((0.0, 0.0)));
        assert_that!(viewport.fraction_at(1799.0, 899.0), eq((1.0, 1.0)));
        assert_that!(
            viewport.fraction_at(999.0, 450.0),
            eq((799.5 / 1600.0, 450.5 / 900.0))
        );

        // A single pixel is the first and the last one.
        let single = Viewport::fit(frame, 2.0, 1.0);
        assert_that!(single.height, eq(1.0));
        assert_that!(single.fraction_at(0.0, -5.0), eq((0.0, 0.0)));
        assert_that!(single.fraction_at(1.0, 5.0), eq((1.0, 1.0)));
    }
}
