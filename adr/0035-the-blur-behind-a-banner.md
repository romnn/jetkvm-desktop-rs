# 35. The blur behind a banner comes from a small copy of the picture

**Status:** proposed · **Date:** 2026-12-27

## Context

While the viewer says something over the picture ([ADR 21](0021-a-viewer-and-a-side-window.md)), the
whole picture behind it is blurred, about as a Gaussian of 4 pixels blurs a picture 1920 wide.
The blur comes and goes with the words.
In one pass and without a texture in between, as
[ADR 12](0012-scaling-in-the-one-video-pass.md) draws the picture, it would take hundreds of samples for
each pixel of a 4K window.

The latency of the picture comes first ([ADR 9](0009-latency-first-reliable-on-every-machine.md)), and the
viewer also runs where the CPU draws.

## Decision

- **While a banner shows, the picture is drawn through a copy 640 texels wide,** or as wide as the picture
  is drawn where that is less, so that the last draw, with its one sample, never shrinks the copy.
  This changes ADR 12 for that time: there are passes before the one that draws, and textures in between.
  The scaling algorithm `area` shrinks the picture to the copy, from each plane and in every layout, two
  passes blur the copy, across and down, with four samples each, and the last draw takes one sample for
  each pixel of the window.
- **`area` weighs every texel of the picture alike.**
  A few evenly spaced samples are cheaper on a CPU, but gave one of three texels less weight than the
  others, so that fine patterns pulsed while they scrolled.
- **The blur begins at the sharp picture.**
  Shrinking and enlarging alone blur a little.
  Below that strength, the two passes are left out, the sharp picture is drawn as always, and the copy over
  it with a share that grows from nothing.
- **The words and the blur share one value,** which the time of the draw gives.
  A stream's pictures bring the fade along; on a still picture, the window asks for a draw at each refresh
  of the display.
- **One path for every adapter.**
  Without a banner, the picture is drawn as ADR 12 has it, with no pass and no texture more.
- **What is made once stays:** the three pipelines, which are built with the renderer's, and after the first
  banner the two textures, 1.8 MB for a picture of 16:9, as making them for each banner would cost more
  than it frees.

### Not done

- **A crate for it:** `egui` has none, those for `wgpu` bring a renderer or a user interface of their own,
  and none reads the planes of a picture.
- **A wider copy for a weak blur:** 960 texels come closer to a Gaussian at half of the blur, but have more
  than twice the pixels to blur on a CPU, for a tenth of a second.

## Measurements

GPU time per draw in ms, median / p99, from the `scaling` example.
"None" is the picture without a blur, scaled with `bilinear`.
At a tenth of the blur, the sharp picture shows too.

On an NVIDIA GeForce RTX 3090 through Vulkan, a 4K picture, over 300 draws:

| Window | Layout | none | a tenth | half | all |
|---|---|---|---|---|---|
| 1920x1080 | planar | 0.031 / 0.032 | 0.085 / 0.092 | 0.061 / 0.065 | 0.059 / 0.062 |
| 2560x1440 | planar | 0.052 / 0.052 | 0.110 / 0.123 | 0.071 / 0.072 | 0.067 / 0.069 |
| 3840x2160 | planar | 0.105 / 0.111 | 0.190 / 0.193 | 0.093 / 0.099 | 0.093 / 0.095 |
| 1920x1080 | NV12 | 0.029 / 0.030 | 0.075 / 0.076 | 0.055 / 0.057 | 0.053 / 0.055 |
| 2560x1440 | NV12 | 0.044 / 0.045 | 0.098 / 0.105 | 0.065 / 0.069 | 0.063 / 0.068 |
| 3840x2160 | NV12 | 0.093 / 0.095 | 0.169 / 0.171 | 0.088 / 0.091 | 0.087 / 0.090 |

On lavapipe on an Intel Core i7-7820X, on four of its 16 threads, which other work left 83 % idle, in a
window of 1920x1080, over 40 draws, the first of which compiles the shaders of "none":

| Picture | Layout | none | a tenth | half | all |
|---|---|---|---|---|---|
| 1920x1080 | planar | 14.4 / 53.9 | 27.7 / 32.2 | 18.9 / 22.8 | 18.3 / 30.9 |
| 1920x1080 | NV12 | 11.0 / 39.3 | 24.1 / 32.2 | 18.1 / 25.0 | 17.3 / 22.0 |
| 3840x2160 | planar | 15.4 / 34.0 | 35.1 / 42.5 | 29.2 / 39.7 | 26.1 / 32.0 |

With the evenly spaced samples in place of `area`, the full blur took 12.1, 14.5 and 19.3 ms there.

The first blur on lavapipe also compiles its shaders, which took 80 ms the first time and 4 ms from then
on, from the driver's cache.
On the RTX 3090, they are compiled with the pipelines.

In the app on the same RTX 3090, with a device that sends 60 pictures a second, for 29 s without a banner
and 30 s with one every 5 s, in a window as large as the picture on a display with 60 refreshes a second.
Other work on the computer left 40 to 70 % of its CPU, and the longest times come with and without banners:

| Picture | Banner | Presented per second | Time between two, median / p99 / longest | Frame age, median / p99 | CPU per draw, median / p99 |
|---|---|---|---|---|---|
| 1920x1080, decoded in software | no | 60.02 | 16.7 / 24.7 / 36.8 ms | 6.3 / 15.7 ms | 1.40 / 3.14 ms |
| 1920x1080, decoded in software | yes | 59.94 | 16.6 / 23.0 / 57.1 ms | 4.5 / 13.1 ms | 1.65 / 2.78 ms |
| 3840x2160, decoded with Vulkan | no | 59.92 | 16.7 / 20.7 / 68.3 ms | 10.7 / 14.9 ms | 1.96 / 3.59 ms |
| 3840x2160, decoded with Vulkan | yes | 59.94 | 16.8 / 19.7 / 59.5 ms | 10.8 / 14.8 ms | 2.10 / 3.64 ms |

On a still picture, a fade is drawn every 16.7 ms, and nothing is drawn after it.

## Consequences

- On the RTX 3090, the full blur costs the GPU less than the sharp picture in a 4K window, as only one
  sample goes to each pixel of it, and at the start of a fade, where the sharp picture shows too, almost
  twice as much.
  A draw with a banner takes the CPU 0.1 to 0.3 ms longer, for the words and the passes.
- On lavapipe on those four threads, the full blur takes 18 ms where the sharp picture takes 14, so there is
  no time to draw every picture of 60 a second while a banner shows.
  For the tenth of a second in which the sharp picture shows through as well, it takes about twice as long
  as the sharp picture alone.
- A stream of fewer than 30 pictures a second can have a picture wait for a draw of the fade.
- The weaker the blur, the further it is from a Gaussian.
  Screenshots of the app with a page of small text, at 1280x720 and 2560x1440, were compared with a Gaussian
  of its sharp screenshot, computed on the CPU.
  Of 255 levels, no pixel is off by more than 11 at the full blur, 30 at half and 65 at a quarter, where
  99 of 100 pixels are within 28.
  The browser that the design was approved in is further off at a quarter in the smaller window, by up to
  162, as it leaves the text nearly sharp there.

## References

- `crates/jetkvm-desktop-video/src/blur.rs`, `crates/jetkvm-desktop-video/src/blur.wgsl`
- `crates/jetkvm-desktop/src/notices.rs`
- `crates/jetkvm-desktop-video/examples/scaling.rs`
