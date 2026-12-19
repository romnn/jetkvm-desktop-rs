// Draws one 4:2:0 picture over the whole viewport, converting YUV to RGB.
//
// Each layout of planes has its own fragment entry point and bind group layout; the
// bindings match the `*_BINDING` constants in render.rs.

struct Conversion {
    // Rows of the 3x4 matrix taking (y, cb, cr, 1) to (r, g, b).
    red: vec4<f32>,
    green: vec4<f32>,
    blue: vec4<f32>,
}

@group(0) @binding(0) var luma: texture_2d<f32>;
// NV12: blue and red chroma interleaved in one plane.
@group(0) @binding(1) var chroma: texture_2d<f32>;
@group(0) @binding(2) var picture_sampler: sampler;
@group(0) @binding(3) var<uniform> conversion: Conversion;
// Planar: blue and red chroma in planes of their own.
@group(0) @binding(4) var blue_chroma: texture_2d<f32>;
@group(0) @binding(5) var red_chroma: texture_2d<f32>;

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

@fragment
fn fragment_nv12(input: VertexOutput) -> @location(0) vec4<f32> {
    let y = textureSample(luma, picture_sampler, input.uv).r;
    let cbcr = textureSample(chroma, picture_sampler, input.uv).rg;
    return to_rgb(y, cbcr);
}

@fragment
fn fragment_planar(input: VertexOutput) -> @location(0) vec4<f32> {
    let y = textureSample(luma, picture_sampler, input.uv).r;
    let cb = textureSample(blue_chroma, picture_sampler, input.uv).r;
    let cr = textureSample(red_chroma, picture_sampler, input.uv).r;
    return to_rgb(y, vec2<f32>(cb, cr));
}
