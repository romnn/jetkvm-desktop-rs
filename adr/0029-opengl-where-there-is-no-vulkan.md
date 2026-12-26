# 29. OpenGL where there is no Vulkan

**Status:** proposed · **Date:** 2026-12-26

Supersedes, for Linux without Vulkan, that the side window takes its device from the viewer's adapter
and presents with `Mailbox` ([ADR 21](0021-a-viewer-and-a-side-window.md)), and that all windows
share one instance of the graphics driver ([ADR 28](0028-machines-are-found-by-asking.md)).

## Context

On a Linux computer without a Vulkan driver, such as an old or a virtual one, the app ended with an
error, although `wgpu` draws with OpenGL too.
`wgpu`'s OpenGL presents to a window only if its instance was created with the handle of the window's
display, which the app did not pass.

OpenGL in `wgpu` 30 differs from Vulkan in three ways that matter to two windows on two threads:

- Devices opened on one OpenGL adapter share a lock, which is held during buffer swaps.
- It presents with `Fifo` only.
  Under Wayland, Mesa's swap then waits for the last frame's callback, with which the compositor asks
  for another frame, and a covered window gets none.
- It panics when it waits for the lock for six seconds.

With one instance and nothing else changed, covering the side window crashed the app, and a side
window whose swaps took a second left the viewer one or two pictures a second, each a second late.
Covering the viewer hung the app.

## Decision

- **Linux draws with OpenGL only where Vulkan offers no adapter at all.**
  The app lists Vulkan's adapters as it starts, one probe more than before, and opens OpenGL only if
  there are none.
  Left to choose, `wgpu` would take OpenGL over some Vulkan adapters, such as a virtual GPU's.
- **With OpenGL, the side window has an instance of its own**, which gives it its own EGL context and
  lock.
  The picker and the viewer share a thread and an instance, and with Vulkan the side window shares
  their instance too.
- **With OpenGL under Wayland, a window presents only what the compositor asked for.**
  Each window registers a frame callback before it presents, and winit withholds its redraws until
  that arrives.
  A redraw that winit chose before then can still reach the side window, whose own thread presents, so
  the first one after a frame only makes the event loop ask for another, and that one permits the
  next frame.
  The thread waits for it before it reads the window's size, and closing the window ends the wait.
- **On X11 nothing withholds a frame**, as winit has no frame callbacks there.
  The side window's thread paces itself, and a swap waits as long as the driver and the X server want,
  which for a hidden window can be long.
  With a context of its own, it holds up only itself.
  The viewer does not draw while the X server says that it is fully covered.
- **A surface is as large as the window or the device allows**, from the first frame on: OpenGL on an
  old GPU may allow less than a screen's width.

## Consequences

- Where Vulkan works, the app opens it alone, without OpenGL beside it.
  With the listing of its three adapters, that took about 110 ms instead of 150 ms on the one machine
  it was measured on.
- With OpenGL, a picture may wait for the compositor or the driver before it shows.
- Under Wayland, the compositor paces what the app submits, and a driver can still block in a swap.
- `wgpu` asks EGL for a single buffer on Wayland, which NVIDIA's `egl-wayland` refuses, so a computer
  with NVIDIA's EGL but no Vulkan driver still cannot open a window there until `wgpu` changes that.
- A video decoder that keeps its pictures on the GPU needs Vulkan, so with OpenGL they pass through
  main memory, from NVDEC, VAAPI or the CPU.
- On a computer whose only Vulkan driver runs on the CPU, the windows are still drawn by the CPU,
  even if OpenGL could use the GPU.
- Once `wgpu` can present with OpenGL without waiting, the permission for each frame can go.

## References

- `crates/jetkvm-desktop/src/graphics.rs`, `crates/jetkvm-desktop/src/side/worker.rs`
