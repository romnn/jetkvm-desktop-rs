# 12. Scaling algorithms in the one video pass, chosen by the user

**Status:** proposed · **Date:** 2026-12-19

## Context

The renderer drew the picture with one bilinear sample per window pixel and no mipmaps.
A 4K stream in a window 800 pixels wide shrinks by almost 5x, so each window pixel read 2x2 of
the roughly 5x5 texels it covers: text came out jagged and shimmered as the picture changed.
Better filters cost GPU time, which a fast machine can spend and a slow one cannot, so the user
chooses.

## Decision

- **Four algorithms,** cheapest first: `bilinear` (the default, as before), `area`, `bicubic`
  (Catmull-Rom) and `lanczos` (three lobes).
  `--scaling` sets the first, and the status panel changes it while the window is open; the app
  holds the one value, which the draw and the HUD read.
- **One pass, as [ADR 1](0001-the-app-owns-its-render-loop.md) has it.**
  Every algorithm runs in the video fragment shader, on each plane at its own resolution, in YUV,
  and converts to RGB once.
  Nothing is drawn to an intermediate texture, so a change of algorithm or of window size creates
  no textures and no bind groups.
- **A pipeline per layout and algorithm, built with the renderer.**
  `video.wgsl` takes the algorithm as the override constant `SCALING`, so each pipeline holds only
  its own code; all eight are built when the window opens, and switching only picks another.
- **The footprint comes from the draw itself:** the shader derives how many texels a window pixel
  covers from the screen-space derivatives of its texture coordinate, so it always matches the
  viewport being drawn, with no parameters to keep in step.
- **Shrinking widens the kernel** by the footprint, up to 16 texels of support either side, and
  folds each two neighbouring texels into one bilinear sample at the point that weighs them as the
  kernel does; area weighs each texel by how much of it the pixel covers.
  Enlarging keeps the kernel's own support and gives the two middle texels, whose weights are
  positive, one sample: 1 sample per plane for area, 9 for bicubic, 25 for Lanczos.
  The weights are normalized, so a flat field keeps its level at every phase and border.
- **At one texel per pixel** every algorithm takes one sample of the luma; the chroma, at half the
  resolution, is still filtered.
- **Chroma siting:** the chroma position follows from the luma position and the siting the decoder
  reports, by default H.264's and H.265's left siting (horizontally with the first of each two luma
  samples, vertically between them); centred chroma used to be assumed, half a luma pixel off.

### Not done

A separable two-pass filter through an intermediate texture would halve the samples of Lanczos at
large reductions, but it adds a texture sized by the window, which every resize would recreate,
and a second pass.
One pass costs at most 1.5 ms at window sizes on the GPU measured, so it is not done.

## Measurements

GPU time of the video pass alone, per draw, from timestamp queries, with
`cargo run --release -p jetkvm-video --example scaling -- <file.h265> [dir]`, on an NVIDIA GeForce
RTX 5060 Ti; median / p99 in ms, drawing a 4K picture of a desktop:

| Target | Layout | bilinear | area | bicubic | lanczos |
|---|---|---|---|---|---|
| 384x216 | planar | 0.006 / 0.007 | 0.090 / 0.092 | 0.787 / 0.818 | 0.981 / 1.011 |
| 800x450 | planar | 0.010 / 0.010 | 0.038 / 0.041 | 0.390 / 0.446 | 1.027 / 1.045 |
| 1920x1080 | planar | 0.038 / 0.039 | 0.122 / 0.129 | 0.608 / 0.643 | 1.502 / 1.525 |
| 2560x1440 | planar | 0.067 / 0.069 | 0.130 / 0.140 | 0.522 / 0.543 | 1.383 / 1.435 |
| 3840x2160 | planar | 0.171 / 0.217 | 0.173 / 0.271 | 0.484 / 0.506 | 1.336 / 1.382 |
| 5120x2880 | planar | 0.343 / 0.362 | 0.366 / 0.389 | 1.157 / 1.215 | 3.537 / 3.625 |
| 384x216 | NV12 | 0.006 / 0.006 | 0.094 / 0.098 | 0.792 / 0.827 | 0.930 / 0.975 |
| 800x450 | NV12 | 0.009 / 0.010 | 0.029 / 0.032 | 0.310 / 0.327 | 0.842 / 0.861 |
| 1920x1080 | NV12 | 0.033 / 0.059 | 0.093 / 0.098 | 0.466 / 0.476 | 1.152 / 1.183 |
| 2560x1440 | NV12 | 0.058 / 0.099 | 0.112 / 0.122 | 0.462 / 0.481 | 1.118 / 1.168 |
| 3840x2160 | NV12 | 0.147 / 0.187 | 0.148 / 0.199 | 0.300 / 0.327 | 0.718 / 0.792 |
| 5120x2880 | NV12 | 0.303 / 0.324 | 0.317 / 0.342 | 0.827 / 0.910 | 2.407 / 2.479 |

Building the eight pipelines took 323 ms the first time this driver compiled them and 4.6 ms with
its shader cache.
A first version that kept each axis's taps in arrays was 20 to 30 times slower, from the arrays
spilling out of registers.

## Consequences

- `area` removes the aliasing for little more than `bilinear` costs, and leaves no halo.
- `bicubic` and `lanczos` are sharper, and leave a faint, in-range halo along hard edges such as
  light text on a dark background, which no clamp removes; `lanczos` the stronger.
- On a GPU ten times slower than the one measured, `lanczos` takes 10 to 15 ms at window sizes:
  more than a 60 Hz refresh leaves beside the panels, so it can miss a refresh and show the picture
  a frame later. `bicubic` is the safe choice there, `area` the cheap one.
- With no GPU adapter, wgpu's software rasterizer runs the same shader on the CPU, where only
  `bilinear` and `area` stay usable.

## References

- `crates/jetkvm-video/src/video.wgsl`, `crates/jetkvm-video/src/render.rs`
- `crates/jetkvm-video/examples/scaling.rs`
- Chroma siting: FFmpeg's `AVChromaLocation`, Vulkan's `VkChromaLocation`
