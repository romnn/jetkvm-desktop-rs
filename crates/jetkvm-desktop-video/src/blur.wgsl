// Blurs the small copy of the picture along one axis after the other, and draws it enlarged.
//
// The bindings match the `*_BINDING` constants in blur.rs.

// A symmetric kernel over seven texels, as four bilinear taps, each between two of its texels.
struct Kernel {
    // How far the two inner taps lie from the centre, and what each weighs.
    inner: vec2<f32>,
    // The same of the two outer taps.
    outer: vec2<f32>,
}

@group(0) @binding(0) var copied: texture_2d<f32>;
@group(0) @binding(1) var copy_sampler: sampler;
@group(0) @binding(2) var<uniform> kernel: Kernel;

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

fn copied_at(uv: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(copied, copy_sampler, uv, 0.0);
}

// Returns the copy around `uv`, weighed along `texel`, the step from one texel to the next.
fn blurred(uv: vec2<f32>, texel: vec2<f32>) -> vec4<f32> {
    let inner = kernel.inner.x * texel;
    let outer = kernel.outer.x * texel;
    return kernel.inner.y * (copied_at(uv - inner) + copied_at(uv + inner))
        + kernel.outer.y * (copied_at(uv - outer) + copied_at(uv + outer));
}

@fragment
fn fragment_across(input: VertexOutput) -> @location(0) vec4<f32> {
    return blurred(input.uv, vec2<f32>(1.0 / f32(textureDimensions(copied).x), 0.0));
}

@fragment
fn fragment_down(input: VertexOutput) -> @location(0) vec4<f32> {
    return blurred(input.uv, vec2<f32>(0.0, 1.0 / f32(textureDimensions(copied).y)));
}

@fragment
fn fragment_enlarged(input: VertexOutput) -> @location(0) vec4<f32> {
    return copied_at(input.uv);
}
