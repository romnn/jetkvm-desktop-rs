// Draws one 4:2:0 picture over the whole viewport, scaling each plane at its own
// resolution and converting YUV to RGB.
//
// Each layout of planes has its own fragment entry point and bind group layout; the
// bindings match the `*_BINDING` constants in render.rs.
// Each scaling algorithm has its own pipeline, which sets `SCALING`.

struct Conversion {
    // Rows of the 3x4 matrix taking (y, cb, cr, 1) to (r, g, b).
    red: vec4<f32>,
    green: vec4<f32>,
    blue: vec4<f32>,
    // How far the chroma samples sit from where centred chroma would, in chroma samples,
    // in x and y.
    chroma_offset: vec4<f32>,
}

@group(0) @binding(0) var luma: texture_2d<f32>;
// NV12: blue and red chroma interleaved in one plane.
@group(0) @binding(1) var chroma: texture_2d<f32>;
@group(0) @binding(2) var picture_sampler: sampler;
@group(0) @binding(3) var<uniform> conversion: Conversion;
// Planar: blue and red chroma in planes of their own.
@group(0) @binding(4) var blue_chroma: texture_2d<f32>;
@group(0) @binding(5) var red_chroma: texture_2d<f32>;

// The scaling algorithm, matching `Scaling::constant` in render.rs: 0 bilinear, 1 area,
// 2 bicubic (Catmull-Rom), 3 three-lobed Lanczos.
override SCALING: u32 = 0u;

const LANCZOS_LOBES: f32 = 3.0;

// How far the kernel reaches from its centre, in output pixels when it shrinks the picture
// and in texels when it enlarges it.
override RADIUS: f32 = select(select(LANCZOS_LOBES, 2.0, SCALING == 2u), 0.5, SCALING == 1u);

// The bilinear taps of an enlarging kernel along an axis: one per texel it weighs, but for
// the two middle texels, which share one.
override ENLARGING_TAPS: u32 = select(select(5u, 3u, SCALING == 2u), 1u, SCALING == 1u);

// The widest bicubic and Lanczos get, in texels per output pixel, so their support reaches
// 16 texels either side at most: beyond, they widen no further and alias a little, as the
// samples each pixel takes would grow with the square of the reduction.
// Area always spans the whole footprint, within its budget of taps.
override WIDEST: f32 = select(16.0 / RADIUS, 1e9, SCALING == 1u);

// The most bilinear taps area takes along an axis: each weighs two texels exactly, so area is
// exact up to 128 texels per output pixel; beyond, the taps spread evenly over the footprint,
// so a pixel's cost stays bounded however small the target.
const AREA_TAPS: u32 = 64u;

// Whether two neighbouring texels can need a tap each.
// Area weighs none negatively, so two of its texels always share one.
// DirectX's compiler takes long over code that never runs, unless a constant rules it out.
override HAS_SECOND_TAPS: bool = SCALING != 1u;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

// One triangle that covers the viewport; its corners outside are clipped.
@vertex
fn vertex_main(@builtin(vertex_index) index: u32) -> VertexOutput {
    let uv = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    return VertexOutput(vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0), uv);
}

fn to_rgb(y: f32, cbcr: vec2<f32>) -> vec4<f32> {
    let sample = vec4<f32>(y, cbcr, 1.0);
    let rgb = vec3<f32>(
        dot(conversion.red, sample),
        dot(conversion.green, sample),
        dot(conversion.blue, sample),
    );
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}

fn sinc(x: f32) -> f32 {
    if abs(x) < 1e-4 {
        return 1.0;
    }
    let angle = 3.14159265 * x;
    return sin(angle) / angle;
}

// The kernel at `x` from its centre, in the units of `RADIUS`.
fn kernel(x: f32) -> f32 {
    let distance = abs(x);
    if SCALING == 2u {
        // Catmull-Rom: the cubic with B = 0 and C = 0.5.
        if distance < 1.0 {
            return (1.5 * distance - 2.5) * distance * distance + 1.0;
        }
        if distance < 2.0 {
            return ((-0.5 * distance + 2.5) * distance - 4.0) * distance + 2.0;
        }
        return 0.0;
    }
    if distance < LANCZOS_LOBES {
        return sinc(distance) * sinc(distance / LANCZOS_LOBES);
    }
    return 0.0;
}

// The weight of the texel starting at `texel` for an output pixel centred at `centre`
// that covers `footprint` texels, which the kernel widens to when it is more than one.
fn texel_weight(texel: f32, centre: f32, footprint: f32) -> f32 {
    if SCALING == 1u {
        // Area: how much of the texel the output pixel covers.
        let half = 0.5 * footprint;
        return max(0.0, min(texel + 1.0, centre + half) - max(texel, centre - half));
    }
    return kernel((texel + 0.5 - centre) / max(footprint, 1.0));
}

// One bilinear tap: where it samples, in texels, and its weight.
struct Tap {
    position: f32,
    weight: f32,
}

// The taps that weigh the texel starting at `texel` and the one after it.
struct Pair {
    first: Tap,
    // A tap of its own for the second texel, or one of no weight when `first` weighs both.
    second: Tap,
}

// Returns the taps that weigh the texel starting at `texel` as `first` and the one after
// it as `second`: weights of the same sign share one bilinear tap between the two texels,
// nearer the heavier, which weighs both exactly; weights of opposite signs, next to a zero
// crossing of the kernel, get a tap each on their texel's centre.
fn pair(texel: f32, first: f32, second: f32) -> Pair {
    if !HAS_SECOND_TAPS || first * second >= 0.0 {
        let weight = first + second;
        let toward_second = select(0.5, second / weight, abs(weight) > 1e-6);
        return Pair(Tap(texel + 0.5 + toward_second, weight), Tap(texel + 0.5, 0.0));
    }
    return Pair(Tap(texel + 0.5, first), Tap(texel + 1.5, second));
}

// The taps of an enlarging kernel along one axis, a fixed number of them, so the loops
// over them unroll.
struct EnlargingTaps {
    taps: array<Tap, 5>,
}

// Returns the taps along an axis for an output pixel centred at `centre` texels that
// covers `footprint` texels, at most one: each texel the kernel reaches gets its own tap,
// but for the two middle ones, whose weights are positive, which share one.
fn enlarging_taps(centre: f32, footprint: f32) -> EnlargingTaps {
    // The texel the middle pair starts at, the last whose centre lies before `centre`.
    let middle = floor(centre - 0.5);
    var result: EnlargingTaps;
    if SCALING == 1u {
        result.taps[0] = pair(
            middle,
            texel_weight(middle, centre, footprint),
            texel_weight(middle + 1.0, centre, footprint),
        ).first;
        return result;
    }
    // The texels before and after the middle pair, outward from it.
    let side = (ENLARGING_TAPS - 1u) / 2u;
    for (var index = 0u; index < side; index++) {
        let before = middle - f32(side - index);
        let after = middle + 2.0 + f32(index);
        result.taps[index] = Tap(before + 0.5, texel_weight(before, centre, footprint));
        result.taps[ENLARGING_TAPS - 1u - index] =
            Tap(after + 0.5, texel_weight(after, centre, footprint));
    }
    result.taps[side] = pair(
        middle,
        texel_weight(middle, centre, footprint),
        texel_weight(middle + 1.0, centre, footprint),
    ).first;
    return result;
}

// Returns `plane` of `size` texels filtered around `centre`, for an output pixel that
// covers at most one texel along each axis.
fn enlarge(plane: texture_2d<f32>, size: vec2<f32>, centre: vec2<f32>, footprint: vec2<f32>) -> vec4<f32> {
    let horizontal = enlarging_taps(centre.x, footprint.x);
    let vertical = enlarging_taps(centre.y, footprint.y);
    var sum = vec4<f32>(0.0);
    var total = 0.0;
    for (var row = 0u; row < ENLARGING_TAPS; row++) {
        let y = vertical.taps[row];
        for (var column = 0u; column < ENLARGING_TAPS; column++) {
            let x = horizontal.taps[column];
            let weight = x.weight * y.weight;
            let position = vec2<f32>(x.position, y.position) / size;
            sum += textureSampleLevel(plane, picture_sampler, position, 0.0) * weight;
            total += weight;
        }
    }
    return sum / total;
}

// A weighted sum of samples, and the sum of their weights.
struct Weighed {
    sum: vec4<f32>,
    total: f32,
}

// How a shrinking kernel takes its taps along one axis.
struct Axis {
    // The texel the first pair of texels starts at.
    first: f32,
    // The output pixel's centre, in texels.
    centre: f32,
    // How many texels the kernel widens to.
    scale: f32,
    // How many pairs of texels, or spread taps, it takes.
    taps: u32,
    // Whether area spreads its taps over a footprint wider than its budget.
    spread: bool,
}

// Returns how a shrinking kernel takes its taps along an axis for an output pixel centred
// at `centre` texels that covers `footprint` texels.
fn shrinking_axis(centre: f32, footprint: f32) -> Axis {
    let scale = min(footprint, WIDEST);
    let reach = select(RADIUS * max(scale, 1.0), 0.5 * scale, SCALING == 1u);
    let first = floor(centre - reach);
    let pairs = u32(ceil((ceil(centre + reach) - first) * 0.5));
    let spread = SCALING == 1u && pairs > AREA_TAPS;
    return Axis(first, centre, scale, select(pairs, AREA_TAPS, spread), spread);
}

// Returns the taps of `axis` at `index`: a pair of texels, or a spread tap, which stands for
// an equal share of the footprint and samples its middle.
fn shrinking_pair(axis: Axis, index: u32) -> Pair {
    if axis.spread {
        let share = axis.scale / f32(AREA_TAPS);
        let position = axis.centre - 0.5 * axis.scale + (f32(index) + 0.5) * share;
        return Pair(Tap(position, share), Tap(position, 0.0));
    }
    let texel = axis.first + 2.0 * f32(index);
    return pair(
        texel,
        texel_weight(texel, axis.centre, axis.scale),
        texel_weight(texel + 1.0, axis.centre, axis.scale),
    );
}

// Returns the samples of `plane` of `size` texels along the row at `y` texels, weighed
// along `axis`.
fn shrink_line(plane: texture_2d<f32>, size: vec2<f32>, y: f32, axis: Axis) -> Weighed {
    var line = Weighed(vec4<f32>(0.0), 0.0);
    for (var column = 0u; column < axis.taps; column++) {
        let x = shrinking_pair(axis, column);
        line.sum += textureSampleLevel(plane, picture_sampler, vec2<f32>(x.first.position, y) / size, 0.0)
            * x.first.weight;
        line.total += x.first.weight;
        if HAS_SECOND_TAPS && x.second.weight != 0.0 {
            line.sum += textureSampleLevel(plane, picture_sampler, vec2<f32>(x.second.position, y) / size, 0.0)
                * x.second.weight;
            line.total += x.second.weight;
        }
    }
    return line;
}

// Returns `plane` of `size` texels filtered around `centre`, for an output pixel that
// covers more than one texel along an axis: the kernel widens by the footprint, and each
// two neighbouring texels whose weights share a sign share a bilinear tap.
fn shrink(plane: texture_2d<f32>, size: vec2<f32>, centre: vec2<f32>, footprint: vec2<f32>) -> vec4<f32> {
    let horizontal = shrinking_axis(centre.x, footprint.x);
    let vertical = shrinking_axis(centre.y, footprint.y);
    var sum = vec4<f32>(0.0);
    var total = 0.0;
    for (var row = 0u; row < vertical.taps; row++) {
        let y = shrinking_pair(vertical, row);
        let line = shrink_line(plane, size, y.first.position, horizontal);
        sum += line.sum * y.first.weight;
        total += line.total * y.first.weight;
        if HAS_SECOND_TAPS && y.second.weight != 0.0 {
            let second = shrink_line(plane, size, y.second.position, horizontal);
            sum += second.sum * y.second.weight;
            total += second.total * y.second.weight;
        }
    }
    return sum / total;
}

// Where an output pixel lies on a plane, and how much of it the pixel covers.
struct Mapping {
    // The plane's size in texels.
    size: vec2<f32>,
    // The texel position of the output pixel's centre.
    centre: vec2<f32>,
    // How many texels one output pixel covers along each axis.
    footprint: vec2<f32>,
}

// Returns the plane sampled for the output pixel `mapped` describes.
fn scaled(plane: texture_2d<f32>, mapped: Mapping) -> vec4<f32> {
    // Bilinear takes one sample, and so does every algorithm where texels and output
    // pixels match one to one.
    let one_to_one = all(abs(mapped.footprint - 1.0) < vec2<f32>(1e-3))
        && all(abs(fract(mapped.centre) - 0.5) < vec2<f32>(1e-3));
    if SCALING == 0u || one_to_one {
        return textureSampleLevel(plane, picture_sampler, mapped.centre / mapped.size, 0.0);
    }
    if all(mapped.footprint <= vec2<f32>(1.0)) {
        return enlarge(plane, mapped.size, mapped.centre, mapped.footprint);
    }
    return shrink(plane, mapped.size, mapped.centre, mapped.footprint);
}

// Returns where the output pixel at `uv` lies on the luma plane, from how far `uv` moves
// from one output pixel to the next, so the footprint is that of the draw itself.
fn luma_mapping(uv: vec2<f32>) -> Mapping {
    let size = vec2<f32>(textureDimensions(luma));
    let step = vec2<f32>(abs(dpdx(uv.x)), abs(dpdy(uv.y)));
    return Mapping(size, uv * size, step * size);
}

// Returns where the output pixel `luma_mapped` maps to on a chroma plane of `size` texels:
// half the luma position, moved by the chroma siting, whatever the plane's rounded size.
fn chroma_mapping(luma_mapped: Mapping, size: vec2<u32>) -> Mapping {
    return Mapping(
        vec2<f32>(size),
        0.5 * luma_mapped.centre + conversion.chroma_offset.xy,
        0.5 * luma_mapped.footprint,
    );
}

@fragment
fn fragment_nv12(input: VertexOutput) -> @location(0) vec4<f32> {
    let mapped = luma_mapping(input.uv);
    let y = scaled(luma, mapped).r;
    let cbcr = scaled(chroma, chroma_mapping(mapped, textureDimensions(chroma))).rg;
    return to_rgb(y, cbcr);
}

@fragment
fn fragment_planar(input: VertexOutput) -> @location(0) vec4<f32> {
    let mapped = luma_mapping(input.uv);
    let y = scaled(luma, mapped).r;
    let chroma_mapped = chroma_mapping(mapped, textureDimensions(blue_chroma));
    let cb = scaled(blue_chroma, chroma_mapped).r;
    let cr = scaled(red_chroma, chroma_mapped).r;
    return to_rgb(y, vec2<f32>(cb, cr));
}
