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
  Only the blur behind a banner has passes and textures of its own
  ([ADR 35](0035-the-blur-behind-a-banner.md)).
- **A pipeline per layout and algorithm.**
  `video.wgsl` takes the algorithm as the override constant `SCALING`, so each pipeline holds only
  its own code.
  A thread builds all eight when the window opens, and nothing waits for one that it does not need
  ([ADR 36](0036-a-thread-compiles-the-shaders.md)).
- **The footprint comes from the draw itself:** the shader derives how many texels a window pixel
  covers from the screen-space derivatives of its texture coordinate, so it always matches the
  viewport being drawn, with no parameters to keep in step.
- **Shrinking widens the kernel** by the footprint.
  Each two neighbouring texels whose weights share a sign get one bilinear sample, at the point
  that weighs them exactly as the kernel does; two of opposite signs, beside a zero crossing of
  the kernel, get a sample each on their centres, since no point between them weighs them so.
  Enlarging keeps the kernel's own support and gives the two middle texels, whose weights are
  positive, one sample: 1 sample per plane for area, 9 for bicubic, 25 for Lanczos.
  The weights are normalized, so a flat field keeps its level at every phase and border.
- **Area spans the whole footprint, within a budget of 64 taps per axis.**
  Up to about 128 texels per pixel, 30x17 pixels for a 4K picture, it weighs each texel exactly by how
  much of it the pixel covers.
  Beyond, below about 30x17 for a 4K picture, it spreads its 64 taps evenly over the footprint,
  each a bilinear sample at the middle of an equal share, and texels between the taps do not
  count.
  There the budget bounds the cost and no longer averages exactly: evenly spaced taps can alias a
  periodic pattern, so one white column in five, drawn from 3840 to 24 pixels wide, can average 0
  instead of 51 of 255.
  This is an accepted limit, as nobody reads a picture at that size.
  Its total samples are about the picture's size however small the target, but a smaller target
  runs them in fewer pixels in parallel: without the budget, a 1x1 target took 331 ms per draw on
  the GPU measured below, and with it 2.3 ms.
- **Bicubic and Lanczos stop widening at 16 texels either side,** as their samples per pixel grow
  with the square of the reduction and their sign changes add more.
  Bicubic covers the footprint down to an eighth of the picture's size, 480x270 for 4K, and
  Lanczos down to three sixteenths, 720x405; in a smaller window each pixel weighs the middle
  32x32 texels of its footprint, and detail finer than that can alias, which `area` avoids.
- **At one texel per pixel** every algorithm takes one sample of the luma; the chroma, at half the
  resolution, is still filtered.
- **Chroma siting:** the chroma position follows from the luma position and the siting the decoder
  reports, on the first, midway between or on the second of each two luma samples along each axis.
  A stream that reports none, or reports it unknown, gets H.264's and H.265's left siting
  (horizontally with the first of each two luma samples, vertically between them); centred chroma
  used to be assumed, half a luma pixel off.

### Not done

A separable two-pass filter through an intermediate texture would cut the samples of Lanczos at
large reductions, but it adds a texture sized by the window, which every resize would recreate,
and a second pass.
One pass costs at most 2.3 ms at window sizes on the GPU measured, so it is not done.
Neither is a prefilter such as a mip chain for area at deep reductions, which its tap budget
makes unnecessary.

## Measurements

GPU time of the video pass alone, per draw, from timestamp queries, with
`cargo run --release -p jetkvm-desktop-video --example scaling -- [--nv12] <file.h265> [dir]`,
drawing a 4K picture of a desktop; median / p99 in ms over 100 draws.
With `--nv12` the example draws a hardware decoder's picture read back to host memory: it shares
no Vulkan device with a decoder, so it never draws the Vulkan decoder's pictures kept on the GPU,
which the app samples where they are.
These are the times of the one machine measured, not of GPUs in general.

On an NVIDIA GeForce RTX 5060 Ti through Vulkan, the planar picture from the software decoder and
the NV12 picture NVDEC reads back:

| Target | Layout | bilinear | area | bicubic | lanczos |
|---|---|---|---|---|---|
| 1x1 | planar | 0.001 / 0.002 | 2.279 / 4.634 | 0.124 / 0.125 | 0.173 / 0.183 |
| 4x2 | planar | 0.001 / 0.002 | 2.325 / 4.683 | 0.131 / 0.154 | 0.181 / 0.203 |
| 16x9 | planar | 0.002 / 0.002 | 2.057 / 2.351 | 0.193 / 0.211 | 0.238 / 0.256 |
| 30x17 | planar | 0.003 / 0.003 | 1.462 / 1.771 | 0.255 / 0.340 | 0.282 / 0.365 |
| 80x45 | planar | 0.003 / 0.003 | 0.225 / 0.236 | 0.232 / 0.244 | 0.286 / 0.288 |
| 384x216 | planar | 0.006 / 0.006 | 0.099 / 0.102 | 0.887 / 0.914 | 1.240 / 1.276 |
| 800x450 | planar | 0.009 / 0.010 | 0.054 / 0.058 | 0.576 / 0.593 | 1.523 / 1.543 |
| 1920x1080 | planar | 0.038 / 0.039 | 0.160 / 0.167 | 0.911 / 0.921 | 2.286 / 2.298 |
| 2560x1440 | planar | 0.067 / 0.068 | 0.162 / 0.171 | 0.695 / 0.721 | 1.878 / 1.917 |
| 3840x2160 | planar | 0.169 / 0.212 | 0.181 / 0.213 | 0.491 / 0.512 | 1.439 / 1.461 |
| 5120x2880 | planar | 0.333 / 0.355 | 0.382 / 0.403 | 1.198 / 1.228 | 3.750 / 3.787 |
| 1x1 | NV12 | 0.001 / 0.002 | 1.501 / 3.089 | 0.081 / 0.091 | 0.115 / 0.125 |
| 4x2 | NV12 | 0.001 / 0.001 | 1.544 / 3.210 | 0.084 / 0.092 | 0.119 / 0.133 |
| 16x9 | NV12 | 0.002 / 0.002 | 1.484 / 1.779 | 0.137 / 0.154 | 0.167 / 0.181 |
| 30x17 | NV12 | 0.002 / 0.002 | 1.198 / 1.500 | 0.167 / 0.231 | 0.172 / 0.226 |
| 80x45 | NV12 | 0.003 / 0.003 | 0.194 / 0.202 | 0.162 / 0.176 | 0.197 / 0.207 |
| 384x216 | NV12 | 0.006 / 0.006 | 0.096 / 0.100 | 0.853 / 0.871 | 1.046 / 1.081 |
| 800x450 | NV12 | 0.009 / 0.010 | 0.041 / 0.043 | 0.459 / 0.475 | 1.207 / 1.223 |
| 1920x1080 | NV12 | 0.033 / 0.034 | 0.123 / 0.128 | 0.719 / 0.729 | 1.798 / 1.807 |
| 2560x1440 | NV12 | 0.058 / 0.059 | 0.144 / 0.154 | 0.642 / 0.662 | 1.547 / 1.591 |
| 3840x2160 | NV12 | 0.149 / 0.181 | 0.153 / 0.192 | 0.303 / 0.327 | 0.752 / 0.776 |
| 5120x2880 | NV12 | 0.305 / 0.325 | 0.333 / 0.357 | 0.850 / 0.878 | 2.534 / 2.566 |

Bicubic and Lanczos cost about half as much again as when they folded texel pairs of opposite
signs into one sample, which put the sample outside the pair and changed the kernel at edges.

On lavapipe, Mesa's Vulkan driver on the CPU, which `WGPU_ADAPTER_NAME=llvmpipe` picks, on a
24-core AMD Ryzen Threadripper 9960X, planar, over 20 draws; the first draw at 1x1 compiles the
shaders, which the p99 there shows:

| Target | bilinear | area | bicubic | lanczos |
|---|---|---|---|---|
| 1x1 | 0.183 / 49.6 | 0.625 / 133 | 0.181 / 144 | 0.237 / 353 |
| 4x2 | 0.157 / 0.180 | 1.61 / 1.78 | 0.262 / 0.326 | 0.368 / 0.422 |
| 16x9 | 0.162 / 0.207 | 13.6 / 14.1 | 1.25 / 1.33 | 2.24 / 2.40 |
| 30x17 | 0.186 / 0.235 | 24.0 / 25.7 | 4.23 / 4.48 | 6.53 / 6.76 |
| 80x45 | 0.192 / 0.332 | 17.8 / 18.5 | 17.7 / 18.1 | 30.4 / 31.7 |
| 384x216 | 0.264 / 0.377 | 1.97 / 2.05 | 19.3 / 20.7 | 45.6 / 48.1 |
| 800x450 | 0.450 / 2.48 | 2.41 / 3.42 | 25.4 / 26.6 | 68.2 / 69.8 |
| 1920x1080 | 1.61 / 1.93 | 4.90 / 5.09 | 25.7 / 26.3 | 79.7 / 81.2 |
| 2560x1440 | 2.91 / 5.64 | 6.16 / 6.50 | 30.0 / 31.2 | 75.8 / 77.0 |
| 3840x2160 | 5.67 / 24.5 | 6.96 / 7.19 | 21.2 / 23.5 | 58.2 / 60.0 |
| 5120x2880 | 10.2 / 94.8 | 13.9 / 32.8 | 49.8 / 69.1 | 142 / 165 |

The app runs on a CPU adapter only where one exists and can present to the window's surface.

In the app, passively for 15 s per algorithm on the same RTX 5060 Ti through Vulkan, at the default
window size, with the device streaming a 4K desktop at up to 60 frames per second and a 60 Hz
display: frame age runs from the first packet of a picture to the submit of the frame that shows
it, and replaced frames are pictures a newer one replaced before the renderer took them.
In some runs of every algorithm, `bilinear` included, the window stopped presenting for seconds
while the stream went on, for causes these runs do not show; the table shows, for each algorithm,
a run that presented throughout, after its first second, and leaves those stalls out.

| Algorithm | Presented | Replaced, whole run | Frame age, median / p99 |
|---|---|---|---|
| bilinear | 771 in 12.9 s | 20 | 19.7 / 22.2 ms |
| area | 632 in 13.0 s | 122 | 15.8 / 48.5 ms |
| bicubic | 709 in 13.0 s | 77 | 18.7 / 29.8 ms |
| lanczos | 661 in 12.4 s | 100 | 12.9 / 24.3 ms |

In the `area` run, some pictures were handed out up to 290 ms after their first packet.

Building the eight pipelines took 418 ms the first time this driver compiled them and 4.6 ms with
its shader cache, and 127 to 142 ms on lavapipe.
A first version that kept each axis's taps in arrays was 20 to 30 times slower, from the arrays
spilling out of registers.

## Consequences

- `area` removes the aliasing for little more than `bilinear` costs, and leaves no halo.
- `bicubic` and `lanczos` are sharper, and leave a faint, in-range halo along hard edges such as
  light text on a dark background, which no clamp removes; `lanczos` the stronger.
- Where a draw takes longer than a refresh leaves beside the rest of the frame, the picture shows
  a refresh later: on the CPU adapter measured, `bicubic` and `lanczos` do at window sizes,
  while `bilinear` and `area` stay within a 60 Hz refresh but for area at the deepest
  reductions, 24 ms at 30x17.

## References

- `crates/jetkvm-desktop-video/src/video.wgsl`, `crates/jetkvm-desktop-video/src/render.rs`
- `crates/jetkvm-desktop-video/examples/scaling.rs`
- Chroma siting: FFmpeg's `AVChromaLocation`, Vulkan's `VkChromaLocation`
