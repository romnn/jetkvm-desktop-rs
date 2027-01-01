//! The weights and the texture with which bicubic and Lanczos scale the picture in two passes, first
//! across and then down.
//!
//! Each column of the window shares one set of horizontal weights, and each row one set of vertical
//! ones, so they are computed once, here, and not again for each pixel.
//! See [ADR 12](../../../adr/0012-scaling-algorithms-chosen-by-the-user.md).

use std::ops::Range;

use wgpu::util::DeviceExt as _;

use crate::frame::{ChromaSiting, FrameSize, Siting};
use crate::render::{CONVERSION_BINDING, conversion_entry};

/// Where `video.wgsl` reads the picture that is scaled across.
const PACKED_BINDING: u32 = 6;

/// Where `video.wgsl` reads the weights, in a group of their own.
const WEIGHTS_BINDING: u32 = 0;

/// The format between the passes.
///
/// Every device can draw into it, unlike into floats of 16 bits with OpenGL ES, and it keeps what
/// reaches beyond black and white until the second pass brings it back.
pub const PACKED_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Sint;

/// How much each texel around a pixel counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kernel {
    /// The cubic with B = 0 and C = 0.5.
    CatmullRom,
    /// Lanczos with three lobes.
    Lanczos,
}

impl Kernel {
    /// How far it reaches from its centre.
    fn radius(self) -> f64 {
        match self {
            Self::CatmullRom => 2.0,
            Self::Lanczos => 3.0,
        }
    }

    /// Its height at `x` from its centre.
    fn at(self, x: f64) -> f64 {
        let x = x.abs();
        let sinc = |x: f64| {
            if x == 0.0 {
                return 1.0;
            }
            let angle = std::f64::consts::PI * x;
            angle.sin() / angle
        };
        match self {
            Self::CatmullRom if x < 1.0 => (1.5 * x - 2.5) * x * x + 1.0,
            Self::CatmullRom if x < 2.0 => ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0,
            Self::Lanczos if x < 3.0 => sinc(x) * sinc(x / 3.0),
            Self::CatmullRom | Self::Lanczos => 0.0,
        }
    }
}

/// How many texels either side a kernel reaches at most.
///
/// Where a pixel covers more, it widens no further and aliases a little, as the samples that each
/// pixel takes would grow without an end.
const MOST_REACH: f64 = 16.0;

/// How a plane is scaled along one axis.
struct Axis {
    kernel: Kernel,
    /// How many texels a pixel covers.
    footprint: f64,
    /// How far the samples sit from the place that `footprint` gives them, in texels.
    shift: f64,
    /// How many texels the kernel's unit spans: the footprint, where that is more than one.
    unit: f64,
    /// The last texel, which repeats beyond the edge.
    last: i64,
}

impl Axis {
    /// Scales `texels` of luma to `pixels`.
    fn luma(kernel: Kernel, texels: u32, pixels: u32) -> Self {
        Self::new(kernel, f64::from(texels) / f64::from(pixels), 0.0, texels)
    }

    /// Scales the chroma of `texels` of luma to `pixels`.
    fn chroma(kernel: Kernel, texels: u32, pixels: u32, siting: Siting) -> Self {
        let footprint = 0.5 * f64::from(texels) / f64::from(pixels);
        let shift = f64::from(siting.offset());
        Self::new(kernel, footprint, shift, texels.div_ceil(2))
    }

    fn new(kernel: Kernel, footprint: f64, shift: f64, texels: u32) -> Self {
        Self {
            kernel,
            footprint,
            shift,
            unit: footprint.clamp(1.0, MOST_REACH / kernel.radius()),
            last: i64::from(texels) - 1,
        }
    }

    /// Where the middle of `pixel` lies, in texels.
    fn centre(&self, pixel: u32) -> f64 {
        (f64::from(pixel) + 0.5) * self.footprint + self.shift
    }

    /// The texels whose middle the kernel of `pixel` reaches, also those beyond the edge.
    fn reached(&self, pixel: u32) -> Range<i64> {
        let middle = self.centre(pixel) - 0.5;
        let reach = self.kernel.radius() * self.unit;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a texel of a texture, or a few beyond it"
        )]
        let [before, after] =
            [(middle - reach).floor(), (middle + reach).ceil()].map(|texel| texel as i64);
        before + 1..after
    }

    /// The share of each of `texels` in `pixel`, with the texel that it is or repeats.
    ///
    /// They add up to one, so `texels` has to hold all that the kernel reaches.
    fn shares(&self, pixel: u32, texels: Range<i64>) -> Vec<(i64, f64)> {
        let centre = self.centre(pixel);
        let weights: Vec<_> = texels
            .map(|texel| {
                #[expect(clippy::cast_precision_loss, reason = "a texel of a texture")]
                let middle = texel as f64 + 0.5;
                let weight = self.kernel.at((middle - centre) / self.unit);
                (texel.clamp(0, self.last), weight)
            })
            .collect();
        let total: f64 = weights.iter().map(|(_, weight)| weight).sum();
        weights
            .into_iter()
            .map(|(texel, weight)| (texel, weight / total))
            .collect()
    }
}

/// What the shader reads for one tap, in the order that its entry points say.
type Tap = [f32; 4];

/// Returns the `count` taps that `taps` gives each of `pixels`, as the rows of a texture hold them: the
/// first tap of every pixel, then the second of every pixel, and so on.
fn in_rows<T: Iterator<Item = Tap>>(
    pixels: u32,
    count: usize,
    taps: impl Fn(u32) -> T,
) -> Vec<Tap> {
    let width = pixels as usize;
    let mut texels = vec![Tap::default(); width * count];
    for pixel in 0..pixels {
        let column = texels.iter_mut().skip(pixel as usize).step_by(width);
        for (texel, tap) in column.zip(taps(pixel)) {
            *texel = tap;
        }
    }
    texels
}

/// Returns how many texels the longest of `ranges` has.
fn longest(ranges: impl Iterator<Item = Range<i64>>) -> usize {
    ranges.map(Iterator::count).max().unwrap_or_default()
}

/// Returns `count` texels from the first of `range` on.
fn from_first(range: Range<i64>, count: usize) -> Range<i64> {
    range.start..range.start + i64::try_from(count).unwrap_or_default()
}

/// Returns the taps of each of `pixels` along a row: the column of the luma and its share, and the same
/// of the chroma.
fn taps_across(luma: &Axis, chroma: &Axis, pixels: u32) -> Vec<Tap> {
    let reached = |axis: &Axis| longest((0..pixels).map(|pixel| axis.reached(pixel)));
    let count = reached(luma).max(reached(chroma));
    let shares = |axis: &Axis, pixel| axis.shares(pixel, from_first(axis.reached(pixel), count));
    in_rows(pixels, count, |pixel| {
        shares(luma, pixel)
            .into_iter()
            .zip(shares(chroma, pixel))
            .map(|((column, share), (chroma_column, chroma_share))| {
                tap([index(column), share, index(chroma_column), chroma_share])
            })
    })
}

/// Returns the taps of each of `pixels` along a column: the row of the packed picture, and the shares of
/// the two rows of luma and the one of chroma that it holds.
fn taps_down(luma: &Axis, chroma: &Axis, pixels: u32) -> Vec<Tap> {
    let rows = |pixel| {
        let (luma, chroma) = (luma.reached(pixel), chroma.reached(pixel));
        let first = luma.start.div_euclid(2).min(chroma.start);
        let end = (luma.end + 1).div_euclid(2).max(chroma.end);
        first..end
    };
    let count = longest((0..pixels).map(rows));
    in_rows(pixels, count, |pixel| {
        let rows = from_first(rows(pixel), count);
        let luma = luma.shares(pixel, 2 * rows.start..2 * rows.end);
        let chroma = chroma.shares(pixel, rows);
        let mut luma = luma.into_iter();
        chroma.into_iter().map(move |(row, chroma_share)| {
            // Clamping can put both weights in the same row of luma.
            let (mut even, mut odd) = (0.0, 0.0);
            for (luma_row, share) in luma.by_ref().take(2) {
                *(if luma_row % 2 == 0 {
                    &mut even
                } else {
                    &mut odd
                }) += share;
            }
            tap([index(row), even, odd, chroma_share])
        })
    })
}

#[expect(clippy::cast_precision_loss, reason = "a texel of a texture")]
fn index(texel: i64) -> f64 {
    texel as f64
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "an f32 holds every index of a texture, and shares closely enough"
)]
fn tap(values: [f64; 4]) -> Tap {
    values.map(|value| value as f32)
}

/// What the weights and the texture between the passes are for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scaled {
    pub kernel: Kernel,
    pub picture: FrameSize,
    pub siting: ChromaSiting,
    /// The pixels that the picture is drawn over.
    pub pixels: [u32; 2],
}

/// What the two passes bind and draw into.
pub struct Plan {
    scaled: Scaled,
    /// The weights of the first pass.
    pub across: wgpu::BindGroup,
    /// What the first pass draws into.
    pub between: wgpu::TextureView,
    /// The same for the second pass to read, with the conversion to RGB.
    pub packed: wgpu::BindGroup,
    /// The weights of the second pass.
    pub down: wgpu::BindGroup,
}

/// Makes the [`Plan`] of each draw, and keeps it for as long as nothing changes.
pub struct Filter {
    /// Of the weights, in both passes.
    pub weights_layout: wgpu::BindGroupLayout,
    /// Of [`Plan::packed`].
    pub packed_layout: wgpu::BindGroupLayout,
    conversion: wgpu::Buffer,
    plan: Option<Plan>,
}

impl Filter {
    /// Converts to RGB with `conversion`.
    pub fn new(device: &wgpu::Device, conversion: wgpu::Buffer) -> Self {
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let texture = |sample_type| wgpu::BindingType::Texture {
            sample_type,
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let layout = |label, entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(label),
                entries,
            })
        };
        Self {
            weights_layout: layout(
                "video weights",
                &[entry(
                    WEIGHTS_BINDING,
                    texture(wgpu::TextureSampleType::Float { filterable: false }),
                )],
            ),
            packed_layout: layout(
                "packed video",
                &[
                    entry(PACKED_BINDING, texture(wgpu::TextureSampleType::Sint)),
                    conversion_entry(),
                ],
            ),
            conversion,
            plan: None,
        }
    }

    /// Returns what the two passes need for `scaled`, and makes it if the last draw was of another.
    pub fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, scaled: Scaled) -> &Plan {
        let plan = self
            .plan
            .take()
            .filter(|plan| plan.scaled == scaled)
            .unwrap_or_else(|| self.create(device, queue, scaled));
        self.plan.insert(plan)
    }

    /// Frees what was made, as the picture is drawn without it now.
    pub fn clear(&mut self) {
        self.plan = None;
    }

    /// Returns what the last [`Self::prepare`] did.
    pub fn plan(&self) -> Option<&Plan> {
        self.plan.as_ref()
    }

    fn create(&self, device: &wgpu::Device, queue: &wgpu::Queue, scaled: Scaled) -> Plan {
        let Scaled {
            kernel,
            picture: FrameSize { width, height },
            siting:
                ChromaSiting {
                    horizontal,
                    vertical,
                },
            pixels: [columns, rows],
        } = scaled;
        let across = taps_across(
            &Axis::luma(kernel, width, columns),
            &Axis::chroma(kernel, width, columns, horizontal),
            columns,
        );
        let down = taps_down(
            &Axis::luma(kernel, height, rows),
            &Axis::chroma(kernel, height, rows, vertical),
            rows,
        );
        let between = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("packed video"),
                size: wgpu::Extent3d {
                    width: columns,
                    height: height.div_ceil(2),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: PACKED_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&wgpu::TextureViewDescriptor::default());
        let packed = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("packed video"),
            layout: &self.packed_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: PACKED_BINDING,
                    resource: wgpu::BindingResource::TextureView(&between),
                },
                wgpu::BindGroupEntry {
                    binding: CONVERSION_BINDING,
                    resource: self.conversion.as_entire_binding(),
                },
            ],
        });
        Plan {
            scaled,
            across: self.upload(device, queue, columns, &across),
            between,
            packed,
            down: self.upload(device, queue, rows, &down),
        }
    }

    /// Puts `taps` into a texture of `pixels` columns.
    fn upload(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pixels: u32,
        taps: &[Tap],
    ) -> wgpu::BindGroup {
        #[expect(clippy::cast_possible_truncation, reason = "a few dozen")]
        let count = (taps.len() / pixels as usize) as u32;
        let texture = device.create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: Some("video weights"),
                size: wgpu::Extent3d {
                    width: pixels,
                    height: count,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba32Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::default(),
            bytemuck::cast_slice(taps),
        );
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("video weights"),
            layout: &self.weights_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: WEIGHTS_BINDING,
                resource: wgpu::BindingResource::TextureView(
                    &texture.create_view(&wgpu::TextureViewDescriptor::default()),
                ),
            }],
        })
    }
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;

    use super::*;

    /// One to one, each pixel takes its own texel of the luma and nothing else.
    #[test]
    fn a_texel_for_each_pixel_stays_as_it_is() {
        for kernel in [Kernel::CatmullRom, Kernel::Lanczos] {
            let luma = Axis::luma(kernel, 33, 33);
            for pixel in 0..33 {
                let mut shares = luma.shares(pixel, luma.reached(pixel));
                shares.retain(|(_, share)| share.abs() > 1e-9);
                assert_that!(
                    shares,
                    elements_are![(eq(&i64::from(pixel)), near(1.0, 1e-9))],
                    "{kernel:?}"
                );
            }
        }
    }

    /// Returns the taps of each pixel.
    fn by_pixel(taps: &[Tap], pixels: u32) -> Vec<Vec<Tap>> {
        let width = pixels as usize;
        (0..width)
            .map(|pixel| taps.iter().skip(pixel).step_by(width).copied().collect())
            .collect()
    }

    /// Whatever the sizes, each pixel weighs the luma and the chroma to one in both passes, and the taps
    /// name only rows and columns that there are, in an odd picture, one of a single texel, and one that
    /// shrinks beyond where the kernels stop widening.
    #[test]
    fn taps_weigh_to_one_within_the_picture() {
        let sitings = [Siting::First, Siting::Midway, Siting::Second];
        for kernel in [Kernel::CatmullRom, Kernel::Lanczos] {
            for siting in sitings {
                for (texels, pixels) in [(37_u16, 37), (37, 101), (37, 5), (1, 3), (2160, 7)] {
                    let luma = Axis::luma(kernel, texels.into(), pixels);
                    let chroma = Axis::chroma(kernel, texels.into(), pixels, siting);
                    let context = format!("{kernel:?} {siting:?} {texels} to {pixels}");
                    let (columns, rows) = (f32::from(texels), f32::from(texels.div_ceil(2)));
                    for taps in by_pixel(&taps_across(&luma, &chroma, pixels), pixels) {
                        let (mut sum, mut chroma_sum) = (0.0, 0.0);
                        for [column, share, chroma_column, chroma_share] in taps {
                            assert!((0.0..columns).contains(&column), "{context}");
                            assert!((0.0..rows).contains(&chroma_column), "{context}");
                            sum += share;
                            chroma_sum += chroma_share;
                        }
                        assert_that!([sum, chroma_sum], each(near(1.0, 1e-5)), "{context}");
                    }
                    for taps in by_pixel(&taps_down(&luma, &chroma, pixels), pixels) {
                        let (mut sum, mut chroma_sum) = (0.0, 0.0);
                        for [row, first, second, chroma_share] in taps {
                            assert!((0.0..rows).contains(&row), "{context}");
                            sum += first + second;
                            chroma_sum += chroma_share;
                        }
                        assert_that!([sum, chroma_sum], each(near(1.0, 1e-5)), "{context}");
                    }
                }
            }
        }
    }
}
