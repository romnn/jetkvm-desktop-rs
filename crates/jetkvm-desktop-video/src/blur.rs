//! The blur of the whole picture, for as long as something is shown in front of it.
//!
//! The picture is shrunk to a small copy, which is blurred along one axis after the other and
//! enlarged to the window again.
//! So the cost hardly depends on the sizes of the picture and the window: only the last of these
//! draws has as many pixels as the window, and it takes one sample for each.
//! See [ADR 35](../../../adr/0035-the-blur-behind-a-banner.md).

use crate::frame::FrameSize;

/// The width of the copy, in texels, unless the picture is drawn narrower than that.
///
/// A texel is then three quarters of the strongest blur, 1/480 of the picture's width, which is as
/// coarse as it can be before letters turn into a pattern of the copy's own.
const COPY_WIDTH: f32 = 640.0;

/// The most texels the copy has from top to bottom, which every device can draw into.
///
/// Only pictures more than three times as high as they are wide would have more, and get a stronger
/// blur in that direction.
const MOST_HEIGHT: f32 = 2048.0;

/// The variance that shrinking the picture and enlarging the copy count for, in texels squared.
///
/// Together they have twice that, but leave edges sharper than a Gaussian of the same variance, and
/// with this much a picture of text comes closest to what the Gaussian makes of it.
const LEAST_VARIANCE: f32 = 0.125;

/// Where `blur.wgsl` reads the copy, the sampler and the kernel.
const COPY_BINDING: u32 = 0;
const SAMPLER_BINDING: u32 = 1;
const KERNEL_BINDING: u32 = 2;

/// Blurs a small copy of the picture and draws it.
pub struct Blur {
    across: wgpu::RenderPipeline,
    down: wgpu::RenderPipeline,
    enlarge: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    kernel: wgpu::Buffer,
    /// The variance of the kernel in the buffer, once there is one.
    variance: Option<f32>,
    format: wgpu::TextureFormat,
    /// Kept from one blur to the next.
    copies: Option<Copies>,
}

/// The picture blurred, for the one draw that it was made for.
#[must_use = "the passes that blur the picture are only worth it if it is drawn"]
pub struct Blurred {
    /// How much of the sharp picture the copy hides, from 0 to 1.
    share: f32,
}

impl Blurred {
    /// Whether some of the sharp picture shows below the copy.
    #[must_use]
    pub fn shows_sharp(&self) -> bool {
        self.share < 1.0
    }
}

/// The copy that is drawn, and one that it is blurred into along the first axis.
struct Copies {
    size: [u32; 2],
    drawn: Image,
    across: Image,
}

struct Image {
    view: wgpu::TextureView,
    bind_group: wgpu::BindGroup,
}

/// `blur.wgsl`'s kernel: how far its two inner taps lie from the centre in texels, what each weighs,
/// and the same of the two outer ones.
type Kernel = [f32; 4];

/// Returns the kernel over seven texels that has the shape of a Gaussian and `variance`, in texels
/// squared.
fn kernel(variance: f32) -> Kernel {
    let weights = |spread: f32| {
        let [centre, first, second, third] =
            [0.0_f32, 1.0, 2.0, 3.0].map(|texel| (-0.5 * texel * texel / spread).exp());
        let total = centre + 2.0 * (first + second + third);
        [centre, first, second, third].map(|weight| weight / total)
    };
    // Leaving out what lies beyond three texels takes some of a Gaussian's variance away, so look for
    // the wider one whose seven weights have the variance that is asked for.
    let (mut narrow, mut wide) = (0.01, 10.0);
    for _ in 0..20 {
        let middle = f32::midpoint(narrow, wide);
        let [_, first, second, third] = weights(middle);
        if 2.0 * (first + 4.0 * second + 9.0 * third) < variance {
            narrow = middle;
        } else {
            wide = middle;
        }
    }
    let [centre, first, second, third] = weights(narrow);
    // Each inner tap takes half of the texel in the centre.
    let (inner, outer) = (0.5 * centre + first, second + third);
    [
        first / inner,
        inner,
        2.0 + third / outer.max(f32::MIN_POSITIVE),
        outer,
    ]
}

impl Blur {
    /// Creates the pipelines for a render target of `format`, which read the copy with `sampler`, a
    /// linear one.
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, sampler: wgpu::Sampler) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("blur.wgsl"));
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("blur"),
            entries: &[
                entry(
                    COPY_BINDING,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(
                    SAMPLER_BINDING,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
                entry(
                    KERNEL_BINDING,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("blur"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let pipeline = |entry_point, blend| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("blur"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vertex_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry_point),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let mix = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Constant,
            dst_factor: wgpu::BlendFactor::OneMinusConstant,
            operation: wgpu::BlendOperation::Add,
        };
        Self {
            across: pipeline("fragment_across", None),
            down: pipeline("fragment_down", None),
            enlarge: pipeline(
                "fragment_enlarged",
                Some(wgpu::BlendState {
                    color: mix,
                    alpha: mix,
                }),
            ),
            sampler,
            kernel: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("blur"),
                size: size_of::<Kernel>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            variance: None,
            bind_group_layout,
            format,
            copies: None,
        }
    }

    /// Begins the pass that shrinks a picture of the size `picture`, drawn over all of it, to the copy.
    ///
    /// The copy is at most as wide as the picture will be drawn, `most_width`: the last draw has one
    /// sample for each pixel, so it can enlarge the copy but not shrink it evenly.
    pub fn shrink<'encoder>(
        &mut self,
        device: &wgpu::Device,
        encoder: &'encoder mut wgpu::CommandEncoder,
        picture: FrameSize,
        most_width: f32,
    ) -> wgpu::RenderPass<'encoder> {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "picture sizes fit an f32, and the copy has fewer pixels"
        )]
        let size = {
            let width = COPY_WIDTH.min(most_width).max(1.0);
            let height = width * picture.height as f32 / picture.width as f32;
            [width, height.clamp(1.0, MOST_HEIGHT)].map(|side| side.round() as u32)
        };
        let copies = self
            .copies
            .take()
            .filter(|copies| copies.size == size)
            .unwrap_or_else(|| self.create_copies(device, size));
        let copies = self.copies.insert(copies);
        pass_into(encoder, &copies.drawn)
    }

    /// Blurs the copy that [`Self::shrink`] was for, by a Gaussian of the standard deviation `blur`, a
    /// share of the picture's width.
    pub fn filter(
        &mut self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        blur: f32,
    ) -> Option<Blurred> {
        let copies = self.copies.as_ref()?;
        let [width, _] = copies.size;
        #[expect(clippy::cast_precision_loss, reason = "it is at most COPY_WIDTH")]
        let variance = (blur * width as f32).powi(2) - LEAST_VARIANCE;
        if variance > 0.0 {
            if self.variance.replace(variance) != Some(variance) {
                queue.write_buffer(&self.kernel, 0, bytemuck::bytes_of(&kernel(variance)));
            }
            for (pipeline, from, into) in [
                (&self.across, &copies.drawn, &copies.across),
                (&self.down, &copies.across, &copies.drawn),
            ] {
                let mut pass = pass_into(encoder, into);
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &from.bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        Some(Blurred {
            // Less than the copy's own blur is a mix of it with the sharp picture, whose variance
            // grows with the copy's share.
            share: (1.0 + variance / LEAST_VARIANCE).min(1.0),
        })
    }

    /// Draws the copy over the viewport of `pass`, as much of it as `blurred` says.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, blurred: &Blurred) {
        let Some(copies) = &self.copies else {
            return;
        };
        let share = f64::from(blurred.share);
        pass.set_blend_constant(wgpu::Color {
            r: share,
            g: share,
            b: share,
            a: share,
        });
        pass.set_pipeline(&self.enlarge);
        pass.set_bind_group(0, &copies.drawn.bind_group, &[]);
        pass.draw(0..3, 0..1);
    }

    fn create_copies(&self, device: &wgpu::Device, size: [u32; 2]) -> Copies {
        let [width, height] = size;
        let image = || {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("blur"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("blur"),
                layout: &self.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: COPY_BINDING,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: SAMPLER_BINDING,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: KERNEL_BINDING,
                        resource: self.kernel.as_entire_binding(),
                    },
                ],
            });
            Image { view, bind_group }
        };
        Copies {
            size,
            drawn: image(),
            across: image(),
        }
    }
}

/// Begins a pass that draws over all of `image`.
fn pass_into<'encoder>(
    encoder: &'encoder mut wgpu::CommandEncoder,
    image: &Image,
) -> wgpu::RenderPass<'encoder> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("blur"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &image.view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..wgpu::RenderPassDescriptor::default()
    })
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;

    use super::kernel;

    /// The kernel keeps the level of a flat picture and has the variance it is asked for, from hardly
    /// any to that of the strongest blur.
    #[gtest]
    fn the_kernel_has_the_variance() {
        for variance in [0.001_f32, 0.05, 0.5, 1.0, 1.53] {
            let [inner_at, inner, outer_at, outer] = kernel(variance);
            expect_that!(2.0 * (inner + outer), near(1.0, 1e-3), "{variance}");
            // A tap between two texels gives each its share of the weight.
            let [first, third] = [inner * inner_at, outer * (outer_at - 2.0)];
            let second = outer - third;
            let found = 2.0 * (first + 4.0 * second + 9.0 * third);
            expect_that!(found, near(variance, 1e-2), "{variance}");
        }
    }
}
