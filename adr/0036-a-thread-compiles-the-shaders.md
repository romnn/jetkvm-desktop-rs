# 36. A thread compiles the shaders while the app connects

**Status:** proposed · **Date:** 2026-12-28

## Context

The renderer has seven pipelines ([ADR 12](0012-scaling-algorithms-chosen-by-the-user.md)): for each of the two
layouts of a picture one for `bilinear`, one for `area` and one for the first pass of `bicubic` and `lanczos`,
and one for the second pass.
Most graphics drivers compile the shaders of a pipeline as the app creates it, on the CPU, and a session begins
with one or two of them.
To create them all takes 0.2 seconds the first time, and more where the processor is slow or busy, as in a
virtual machine that also decodes the video.

Creating each only when something first draws with it would move the wait into the session: the blur behind
a banner shrinks the picture with `area` ([ADR 35](0035-the-blur-behind-a-banner.md)), which takes the longest
to compile.

## Decision

- **The app starts to connect as soon as it has the graphics device,** which the decoder may share, and before
  it creates what draws.
- **A thread creates the pipelines,** first those for the algorithm in the settings, then those for
  `area`, then the others.
  The viewer starts it once its window can draw; the tests and examples create what they need as they draw.
- **Each pipeline has a cell that is filled once.**
  A draw that finds it empty creates the pipeline itself, or waits for the thread if that is at it.
- **The first picture waits for `area` in its layout,** as the banner that says how the app is connected
  often fades in right after it.
- **The window that asks for the machine goes before the viewer opens.**
  With OpenGL, both draw through one context, which `wgpu` locks for each of them apart, and it panics when
  the one goes while the thread compiles for the other.

### Not done

- **The newer DirectX compiler,** as it is a library of its own that the release would have to bring.
- **Shaders without `wgpu`'s checks,** such as those that end an endless loop: they compile faster, but the
  function that leaves them out is unsafe.

## Measurements

Time to create each pipeline, in ms, for planar pictures.
The RTX 3090 draws through Vulkan under Linux and starts with an empty shader cache, the median of three starts.
The Windows computer is one of GitHub's, with DirectX 12 and without a graphics card, in one start:

| Pipeline | RTX 3090 | Windows |
|---|---|---|
| `bilinear` | 9 | 6 |
| `area` | 52 | 89 |
| `bicubic` and `lanczos`, first pass | 16 | 14 |
| the same, second pass | 15 | 11 |

Those for NV12 take the RTX 3090 about as long.
With a full cache, its driver takes about 1 ms for each.

## Consequences

- Choosing an algorithm before the thread has come to it pauses the picture until its pipelines are there.
- With OpenGL, `wgpu` holds its context while it creates a pipeline, so a draw can also wait for one that it does
  not need: with Mesa on four CPUs, for at most 90 ms.
- Mesa's drivers that draw on the CPU compile at the first draw, so the first blurred frame there still takes
  0.3 to 0.5 seconds, as before.
- The app ends without the exit handlers of the driver, in which NVIDIA's crashed a test that ended while the
  thread compiled.

## References

- `crates/jetkvm-desktop-video/src/render.rs`, `crates/jetkvm-desktop-video/src/video.wgsl`
- `App::open` in `crates/jetkvm-desktop/src/app.rs`, `Stages::go_on` in `crates/jetkvm-desktop/src/stages.rs`
