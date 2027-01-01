// Draws one 4:2:0 picture over the whole viewport, scaling each plane at its own
// resolution and converting YUV to RGB.
//
// Bilinear and area take one pass, `fragment_*`.
// Bicubic and Lanczos take two, `across_*` into a texture between them and then `down`, with the
// weights that filter.rs computes.
//
// Each layout of planes has its own entry points and bind group layout; the bindings match
// the `*_BINDING` constants in render.rs and filter.rs.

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
// What `across_*` made of the picture: two rows of luma and the row of chroma that they share.
@group(0) @binding(6) var packed: texture_2d<i32>;

// The taps of each window pixel along one axis, one below the other.
@group(1) @binding(0) var weights: texture_2d<f32>;

// Whether the pass scales with area instead of bilinear.
override AREA: bool = false;

// The most bilinear taps area takes along an axis: each weighs two texels exactly, so area is
// exact up to 128 texels per output pixel; beyond, the taps spread evenly over the footprint,
// so a pixel's cost stays bounded however small the target.
const AREA_TAPS: u32 = 64u;

// What one stands for in `packed`: a level of the picture is 64 steps, and the least and the most
// that a kernel makes of it, about -0.3 and 1.3, fit into 16 bits.
const ONE: f32 = 16320.0;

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

// The texels that an output pixel covers along one axis, and how area taps them.
struct Covered {
    // Where the pixel begins, in texels.
    low: f32,
    // How many texels it covers.
    footprint: f32,
    // How many pairs of texels, or spread taps, it takes.
    taps: u32,
    // Whether the taps spread over a footprint wider than the budget.
    spread: bool,
}

// One bilinear tap: where it samples, in texels, and how many texels it stands for.
struct Tap {
    position: f32,
    weight: f32,
}

fn covered(centre: f32, footprint: f32) -> Covered {
    let low = centre - 0.5 * footprint;
    let pairs = u32(ceil((ceil(low + footprint) - floor(low)) * 0.5));
    return Covered(low, footprint, min(pairs, AREA_TAPS), pairs > AREA_TAPS);
}

// Returns the tap at `index`: two texels, sampled nearer the one that the pixel covers more of,
// which weighs both exactly, or an equal share of the footprint, sampled in its middle.
fn area_tap(axis: Covered, index: u32) -> Tap {
    if axis.spread {
        let share = axis.footprint / f32(AREA_TAPS);
        return Tap(axis.low + (f32(index) + 0.5) * share, share);
    }
    let high = axis.low + axis.footprint;
    let texel = floor(axis.low) + 2.0 * f32(index);
    let first = max(0.0, min(texel + 1.0, high) - max(texel, axis.low));
    let second = max(0.0, min(texel + 2.0, high) - max(texel + 1.0, axis.low));
    let weight = first + second;
    return Tap(texel + 0.5 + second / max(weight, 1e-6), weight);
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
    if !AREA {
        return textureSampleLevel(plane, picture_sampler, mapped.centre / mapped.size, 0.0);
    }
    let horizontal = covered(mapped.centre.x, mapped.footprint.x);
    let vertical = covered(mapped.centre.y, mapped.footprint.y);
    // Most pixels, unless the picture shrinks much: a tap that is alone needs no weight.
    if horizontal.taps == 1u && vertical.taps == 1u {
        let position = vec2<f32>(area_tap(horizontal, 0u).position, area_tap(vertical, 0u).position);
        return textureSampleLevel(plane, picture_sampler, position / mapped.size, 0.0);
    }
    var sum = vec4<f32>(0.0);
    var total = 0.0;
    for (var row = 0u; row < vertical.taps; row++) {
        let y = area_tap(vertical, row);
        for (var column = 0u; column < horizontal.taps; column++) {
            let x = area_tap(horizontal, column);
            let position = vec2<f32>(x.position, y.position) / mapped.size;
            let weight = x.weight * y.weight;
            sum += textureSampleLevel(plane, picture_sampler, position, 0.0) * weight;
            total += weight;
        }
    }
    return sum / total;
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

// Returns the luma of `column` in the two rows that `row` of `packed` holds.
// Below the last row of a picture of an odd height, it is that row again, which `down` never weighs.
fn two_rows(column: i32, row: i32) -> vec2<f32> {
    let last = i32(textureDimensions(luma).y) - 1;
    return vec2<f32>(
        textureLoad(luma, vec2<i32>(column, 2 * row), 0).r,
        textureLoad(luma, vec2<i32>(column, min(2 * row + 1, last)), 0).r,
    );
}

// A tap of `weights` has the column of the luma, its weight, and the same of the chroma.
@fragment
fn across_nv12(input: VertexOutput) -> @location(0) vec4<i32> {
    let pixel = vec2<i32>(input.position.xy);
    var sum = vec4<f32>(0.0);
    for (var index = 0; index < i32(textureDimensions(weights).y); index++) {
        let tap = textureLoad(weights, vec2<i32>(pixel.x, index), 0);
        let cbcr = textureLoad(chroma, vec2<i32>(i32(tap.z), pixel.y), 0).rg;
        sum += vec4<f32>(two_rows(i32(tap.x), pixel.y), cbcr) * tap.yyww;
    }
    return vec4<i32>(round(sum * ONE));
}

@fragment
fn across_planar(input: VertexOutput) -> @location(0) vec4<i32> {
    let pixel = vec2<i32>(input.position.xy);
    var sum = vec4<f32>(0.0);
    for (var index = 0; index < i32(textureDimensions(weights).y); index++) {
        let tap = textureLoad(weights, vec2<i32>(pixel.x, index), 0);
        let cb = textureLoad(blue_chroma, vec2<i32>(i32(tap.z), pixel.y), 0).r;
        let cr = textureLoad(red_chroma, vec2<i32>(i32(tap.z), pixel.y), 0).r;
        sum += vec4<f32>(two_rows(i32(tap.x), pixel.y), cb, cr) * tap.yyww;
    }
    return vec4<i32>(round(sum * ONE));
}

// A tap of `weights` has the row of `packed`, and the weights of its first and second row of luma
// and of its chroma.
@fragment
fn down(input: VertexOutput) -> @location(0) vec4<f32> {
    // Counted from the corner of the viewport, which `position` is not.
    let size = vec2<u32>(textureDimensions(packed).x, textureDimensions(weights).x);
    let pixel = vec2<i32>(input.uv * vec2<f32>(size));
    var sum = vec4<f32>(0.0);
    for (var index = 0; index < i32(textureDimensions(weights).y); index++) {
        let tap = textureLoad(weights, vec2<i32>(pixel.y, index), 0);
        sum += vec4<f32>(textureLoad(packed, vec2<i32>(pixel.x, i32(tap.x)), 0)) * tap.yzww;
    }
    return to_rgb((sum.x + sum.y) / ONE, sum.zw / ONE);
}
