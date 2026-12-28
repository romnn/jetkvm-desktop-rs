# 36. A thread compiles the shaders while the app connects

**Status:** proposed · **Date:** 2026-12-28

## Context

The renderer has a pipeline for each of the four scaling algorithms and each of the two layouts of a
picture ([ADR 12](0012-scaling-in-the-one-video-pass.md)).
Most graphics drivers compile the shaders of a pipeline as the app creates it, on the CPU.
The app created all eight before it connected, although a session begins with one of them.
In a virtual machine with Windows and no graphics card, 6 to 7 seconds passed before the first picture, or up
to 16 when its host had other work, and at the first start on a computer with a fast graphics card, 1.3.

Creating each only when something first draws with it would move the wait into the session: the blur behind
a banner shrinks the picture with `area` ([ADR 35](0035-the-blur-behind-a-banner.md)), which
alone takes 0.2 to 0.4 seconds in that virtual machine.

## Decision

- **The app starts to connect as soon as it has the graphics device,** which the decoder may share, and before
  it creates what draws.
- **A thread creates the eight pipelines,** first those for the algorithm in the settings, then those for
  `area`, then the others.
  The viewer starts it once its window can draw; the tests and examples create what they need as they draw.
- **Each pipeline has a cell that is filled once.**
  A draw that finds it empty creates the pipeline itself, or waits for the thread if that is at it.
- **The first picture waits for `area` in its layout,** as the banner that says how the app is connected
  often fades in right after it.
- **The window that asks for the machine goes before the viewer opens.**
  With OpenGL, both draw through one context, which `wgpu` locks for each of them apart, and it panics when
  the one goes while the thread compiles for the other.
- **`area` compiles without the code for negative weights,** as its own never are: a constant rules it out.
  DirectX's compiler puts a copy of a function in place of each call and works on code that never runs too.
  Without that code it takes 0.21 instead of 0.35 seconds for `area` with NV12, and 0.30 instead of 0.70 with
  planar pictures, and the RTX 3090 draws a 4K picture with `area` at 1920x1080 and 2560x1440 in a fifth less
  time.

### Not done

- **The same for `bicubic` and `lanczos`,** by calling the function that sums a row from one place instead of
  two: they compiled in two thirds of the time, but took 6 to 11 % longer to draw a 4K picture at 1920x1080
  and 2560x1440 on the RTX 3090.
- **The newer DirectX compiler,** as it is a library of its own that the release would have to bring.
- **Shaders without `wgpu`'s checks,** such as those that end an endless loop: they compile faster, but the
  function that leaves them out is unsafe.

## Measurements

Time to create each pipeline in the app, in ms, the median of three starts or more.
The virtual machine has Windows Server 2025, DirectX 12 without a graphics card, and four CPUs of an Intel Core
i7-7820X, which decode the video meanwhile.
The RTX 3090 draws through Vulkan under Linux and starts with an empty shader cache:

| Pipeline | Windows, virtual machine | RTX 3090 |
|---|---|---|
| bilinear, NV12 | 19 | 98 |
| bilinear, planar | 11 | 43 |
| area, NV12 | 232 | 55 |
| area, planar | 352 | 75 |
| bicubic, NV12 | 892 | 113 |
| bicubic, planar | 1669 | 162 |
| Lanczos, NV12 | 1134 | 121 |
| Lanczos, planar | 2118 | 204 |

With a full cache, the RTX 3090's driver takes 90 ms for the first and 1 to 3 ms for each other.

From the start of the program to the first picture, in seconds, both versions in turn:

| Computer | Before | After |
|---|---|---|
| Windows, virtual machine | 6.36, 6.69, 6.03 | 0.89, 0.78, 0.76 |
| RTX 3090, empty cache | 1.31, 1.32, 1.30 | 0.59, 0.59, 0.54 |
| RTX 3090, full cache | 0.59, 0.60 | 0.41, 0.40, 0.38 |
| lavapipe, four CPUs | 0.65, 0.70, 0.63 | 0.35, 0.39, 0.35 |
| OpenGL with Mesa, four CPUs | 0.91, 0.82, 0.77 | 0.73, 0.72, 0.62 |

On Windows, about a third of a second of that is the wait for `area`.
Without it, a banner that came with the first picture stopped the video there for 0.35 to 0.49 seconds.
With it, no two pictures of the first two seconds are more than 0.08 apart.

The thread takes 6 seconds on Windows, and in that time the app presents all of the 30 pictures a second, at
1920x1080 and decoded in software, with a median frame age of 3 to 4 ms.

## Consequences

- Choosing an algorithm before the thread has come to it pauses the picture until its pipeline is there, in that
  virtual machine for about two seconds with Lanczos.
  Someone who has Lanczos in the settings sees the first picture there after 3 seconds.
- With OpenGL, `wgpu` holds its context while it creates a pipeline, so a draw can also wait for one that it does
  not need: with Mesa on four CPUs, for at most 90 ms.
- Mesa's drivers that draw on the CPU compile at the first draw, so the first blurred frame there still takes
  0.3 to 0.5 seconds, as before.
- The app ends without the exit handlers of the driver, in which NVIDIA's crashed a test that ended while the
  thread compiled.

## References

- `crates/jetkvm-desktop-video/src/render.rs`, `crates/jetkvm-desktop-video/src/video.wgsl`
- `App::open` in `crates/jetkvm-desktop/src/app.rs`, `Stages::go_on` in `crates/jetkvm-desktop/src/stages.rs`
