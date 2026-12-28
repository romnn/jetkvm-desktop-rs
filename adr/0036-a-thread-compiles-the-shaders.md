# 36. A thread compiles the shaders, and nothing waits for one it does not need

**Status:** proposed · **Date:** 2026-12-28

## Context

The renderer has a pipeline for each of the four scaling algorithms and each of the two layouts of a
picture ([ADR 12](0012-scaling-in-the-one-video-pass.md)).
A graphics driver compiles a pipeline's shaders when that is created, on the CPU.
All eight were created before the app connected, although a session begins with one of them.
In a virtual machine with Windows and no graphics card, 7 seconds passed before the first picture, or up to 16
when its host had other work, and at the first start on a computer with a fast graphics card, one and a half.

Creating each only when something first draws with it would move the wait into the session: the blur behind
a banner shrinks the picture with `area` ([ADR 35](0035-the-blur-behind-a-banner.md)), which
alone takes 0.3 to 0.4 seconds in that virtual machine.

## Decision

- **The connection starts as soon as the graphics device is there,** which the decoder may share, and before
  anything that draws is created.
- **One thread creates the eight pipelines,** first those for the algorithm in the settings, then those for
  `area`, then the others.
- **A draw takes its pipeline from a cell that is filled once.**
  If the thread has not come to it yet, the draw creates it itself, and if the thread is at it, the draw
  waits for that one.
- **The app says how long each took,** in its debug log, as that depends on the driver.
- **`area` has no code for negative weights,** which it never has: a constant rules it out.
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

Time to create each pipeline in the app, in ms, the median of three starts.
The virtual machine has Windows Server 2025, DirectX 12 without a graphics card, and four CPUs of an Intel Core
i7-7820X, which decode the video meanwhile.
The RTX 3090 draws through Vulkan under Linux and starts with an empty shader cache:

| Pipeline | Windows, virtual machine | RTX 3090 |
|---|---|---|
| bilinear, NV12 | 16 | 35 |
| bilinear, planar | 12 | 41 |
| area, NV12 | 301 | 143 |
| area, planar | 436 | 90 |
| bicubic, NV12 | 857 | 119 |
| bicubic, planar | 1650 | 163 |
| Lanczos, NV12 | 1235 | 133 |
| Lanczos, planar | 2572 | 216 |

With a full cache, the RTX 3090's driver takes 1 to 2 ms for each.

From the start of the program to the first picture, in seconds, both versions in turn:

| Computer | Before | After |
|---|---|---|
| Windows, virtual machine | 6.96, 6.76, 6.86 | 1.36, 0.44, 0.49 |
| RTX 3090, empty cache | 1.48, 1.59, 1.31 | 0.54, 0.55, 0.56 |
| RTX 3090, full cache | 0.60, 0.42 | 0.40, 0.42, 0.39 |
| lavapipe, four CPUs | 0.81, 0.76, 0.69 | 0.37, 0.36, 0.36 |
| OpenGL with Mesa, four CPUs | 0.80, 0.75, 0.68 | 0.61, 0.69, 0.60 |

The 1.36 is the first start of a new file, of which 1.19 passed before the app had a graphics device.

The thread took 7 seconds on Windows, and in that time the app presented all of the 30 pictures a second, at
1920x1080 and decoded in software, with a median frame age of 3 to 4 ms, as after it.

## Consequences

- Choosing another algorithm pauses nothing once its pipeline is there.
  Before that, its first draw waits for it, for up to 2.6 seconds in that virtual machine.
- Someone who has Lanczos in the settings waits for it with the first picture, while the app connects: 2 seconds
  in that virtual machine instead of 7.
- A banner that comes with the first picture can wait for `area`, which is there 0.3 seconds after the graphics
  device on the RTX 3090 with an empty cache, and 0.8 in that virtual machine.
- With OpenGL, `wgpu` holds its context for as long as it creates a pipeline, so a draw waits until the thread
  is between two of them.
  With Mesa on four CPUs, each takes at most 80 ms, and the first picture comes about a quarter of a second
  later than it would without the thread.
- The thread can be in the driver when the app ends, which is one more reason to end without the driver's exit
  handlers, as the app does.
  NVIDIA's crashed a test that ended while the thread compiled, so the tests create all of the pipelines first.

## References

- `crates/jetkvm-desktop-video/src/render.rs`, `crates/jetkvm-desktop-video/src/video.wgsl`
- `App::open` in `crates/jetkvm-desktop/src/app.rs`
