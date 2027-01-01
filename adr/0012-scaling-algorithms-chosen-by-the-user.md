# 12. Scaling algorithms chosen by the user, in one pass or two

**Status:** proposed · **Date:** 2027-01-01

## Context

One bilinear sample per window pixel, without mipmaps, makes text jagged where the picture shrinks: a 4K
stream in a window 800 pixels wide shrinks by almost 5x, so each window pixel reads 2x2 of the roughly 5x5
texels it covers, and the text shimmers as the picture changes.
Better filters cost GPU time, which a fast machine can spend and a slow one cannot, so the user
chooses.

That time is latency and power for each picture.
A kernel that weighs texels across and down in one pass takes the product of the samples of both, and
computes its weights again for each pixel: Lanczos would take 12 ms for a 4K picture in a window of 3464x1948
on a GTX 1080, most of a refresh at 60 Hz, and keep the card at its power limit.

## Decision

- **Four algorithms,** cheapest first: `bilinear` (the default), `area`, `bicubic` (Catmull-Rom) and
  `lanczos` (three lobes).
  `--scaling` sets the first, and the side window changes it while the window is open; the app
  holds the one value, which the draw and the HUD read.
- **Each plane is scaled at its own resolution, in YUV,** and converted to RGB once, in the pass that draws
  into the window, as [ADR 1](0001-the-app-owns-its-render-loop.md) has it.
- **Bilinear and area take that one pass.**
  They read so few texels that a second one would cost more than it saves.
- **Bicubic and Lanczos take one before it.**
  The first pass scales the picture across, to the width that it is drawn at; the second scales it vertically
  and converts it to RGB.
  Both go into the one submission of the frame, so nothing waits in between.
- **The app computes the weights, once for each size.**
  Each column of the window shares one set of horizontal weights, and each row one set of vertical ones.
  `filter.rs` writes the taps of each into a small texture, which the passes read, and keeps it until the
  picture, the size or the algorithm changes; `bilinear` and `area` free it and the texture below.
  So one pair of passes draws every such kernel, and a new one needs no shader.
- **The texture between the passes is `Rgba16Sint`.**
  Every device that `wgpu` opens can draw into it, unlike into floats of 16 bits with OpenGL ES.
  Each texel holds two rows of luma and the row of blue and red chroma that they share, so one pass and one
  texture do for all planes and both layouts.
  A level of the picture is 64 steps, so the picture one to one comes through exactly, and what a kernel
  makes of it beyond black and white stays until the second pass.
- **The passes read single texels,** without the sampler, whose blend of two has only 1/256 steps.
- **Shrinking widens the kernel** by the texels that a pixel covers, and **enlarging** keeps its own support.
  Beyond the edge, the picture's last row or column repeats.
- **Area reads each two neighbouring texels with one bilinear sample,** at the point that weighs them as the
  pixel covers them, and takes its footprint from the screen-space derivatives of its texture coordinate.
- **Area spans the whole footprint, within a budget of 64 taps per axis.**
  Up to about 128 texels per pixel, 30x17 pixels for a 4K picture, it weighs each texel exactly by how
  much of it the pixel covers.
  Beyond, it spreads its 64 taps evenly over the footprint, each a bilinear sample at the middle of an equal
  share, and texels between the taps do not count.
  There the budget bounds the cost and no longer averages exactly: evenly spaced taps can alias a
  periodic pattern, so one white column in five, drawn from 3840 to 24 pixels wide, can average 0
  instead of 51 of 255.
  This is an accepted limit, as nobody reads a picture at that size.
- **Bicubic and Lanczos stop widening at 16 texels either side.**
  Bicubic covers the footprint down to an eighth of the picture's size, 480x270 for 4K, and
  Lanczos down to three sixteenths, 720x405; in a smaller window each pixel weighs the middle
  32x32 texels of its footprint, and detail finer than that can alias, which `area` avoids.
- **Chroma siting:** the chroma position follows from the luma position and the siting the decoder
  reports, on the first, midway between or on the second of each two luma samples along each axis.
  A stream that reports none, or reports it unknown, gets H.264's and H.265's left siting
  (horizontally with the first of each two luma samples, vertically between them).

### Not done

- **A compute shader that filters tile by tile** could do without the texture in between, but OpenGL ES 3.0 has
  none, so there would be two ways to draw.
- **Floats between the passes** cost the same, and not every device can draw into them.
- **Bilinear samples for pairs of texels in the first pass** took as long on the GTX 1080 and up to half as
  long again on the RTX 3090.
- **Keeping a larger texture while the window is resized:** making both again takes the app 3 to 6 ms for each
  new size, and nothing when the size stays.
- **A prefilter such as a mip chain** for area at deep reductions, which its tap budget makes unnecessary.

## Measurements

GPU time of all passes per draw, from timestamp queries, with
`cargo run --release -p jetkvm-desktop-video --example scaling -- [--nv12] <file.h265> [dir]`,
median in ms over 100 draws.
With `--nv12` the example draws a hardware decoder's picture read back to host memory: it shares
no Vulkan device with a decoder, so it never draws the Vulkan decoder's pictures kept on the GPU,
which the app samples where they are.
These are the times of the machine measured, whose desktop ran beside it, not of GPUs in general.

Through Vulkan, a picture of a desktop:

| Card | Picture | Target | bilinear | area | bicubic | lanczos |
|---|---|---|---|---|---|---|
| GTX 1080 | 4K, planar | 800x450 | 0.07 | 0.13 | 0.56 | 0.77 |
| | | 1920x1080 | 0.13 | 0.27 | 0.75 | 0.97 |
| | | 3464x1948 | 0.35 | 0.86 | 1.35 | 1.74 |
| | | 3840x2160 | 0.43 | 0.62 | 1.66 | 1.84 |
| | | 5120x2880 | 0.72 | 1.13 | 2.23 | 2.90 |
| | 4K, NV12 | 1920x1080 | 0.13 | 0.24 | 0.73 | 0.88 |
| | | 3464x1948 | 0.34 | 0.78 | 1.35 | 1.58 |
| | 1080p, planar | 1920x1080 | 0.11 | 0.15 | 0.35 | 0.45 |
| | | 3464x1948 | 0.32 | 0.50 | 0.93 | 1.17 |
| RTX 3090 | 4K, planar | 1920x1080 | 0.03 | 0.06 | 0.15 | 0.22 |
| | | 3464x1948 | 0.09 | 0.18 | 0.26 | 0.34 |
| | | 5120x2880 | 0.18 | 0.24 | 0.45 | 0.66 |
| | 4K, NV12 | 1920x1080 | 0.03 | 0.06 | 0.13 | 0.19 |
| | | 3464x1948 | 0.08 | 0.17 | 0.24 | 0.30 |

Drawing a 4K picture at 3464x1948 sixty times a second with `lanczos`, beside a desktop that kept the
GTX 1080 at 105 W and 48 %, took 6 W and 10 % more.

On lavapipe, Mesa's Vulkan driver on the CPU, `bicubic` and `lanczos` take 56 and 79 ms at 1920x1080 beside
other work, and `bilinear` 7 ms.

## Consequences

- `area` removes the aliasing for little more than `bilinear` costs, and leaves no halo.
- `bicubic` and `lanczos` are sharper, and leave a faint, in-range halo along hard edges such as
  light text on a dark background, which no clamp removes; `lanczos` the stronger.
- While `bicubic` or `lanczos` is chosen, the texture in between takes 8 bytes for each pixel of the window's
  width and each two rows of the picture: 30 MB for a 4K picture in a window 3464 wide.
- Where the CPU draws, `bicubic` and `lanczos` take longer than a refresh at 60 Hz, so each picture shows late.

## References

- `crates/jetkvm-desktop-video/src/filter.rs`, `crates/jetkvm-desktop-video/src/video.wgsl`,
  `crates/jetkvm-desktop-video/src/render.rs`
- `crates/jetkvm-desktop-video/examples/scaling.rs`
- Chroma siting: FFmpeg's `AVChromaLocation`, Vulkan's `VkChromaLocation`
