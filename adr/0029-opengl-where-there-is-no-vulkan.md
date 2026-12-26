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

- Everything of one instance shares one OpenGL context and its lock, which is held while a window's
  buffers are swapped.
- It presents with `Fifo` only, so a swap waits until the display has shown the last frame.
  Under Wayland, a covered window is not shown, so its swap does not return.
- It panics when it waits for the lock for six seconds.

With one instance and nothing else changed, covering the side window crashed the app, and a side
window whose swaps took a second left the viewer one or two pictures a second, each a second late.
Covering the viewer hung the app.

## Decision

- **Linux draws with OpenGL only where Vulkan offers no adapter at all.**
  The app asks once as it starts, and only then opens OpenGL on the display.
  Left to choose, `wgpu` would take OpenGL over some Vulkan adapters, such as a virtual GPU's.
- **With OpenGL, the side window has an instance of its own**, and with it a context and a lock.
  All other windows are drawn on one thread and share one instance, and with Vulkan all of them do.
- **With OpenGL, each window presents only once its display has shown the last frame.**
  On Wayland, winit withholds the redraw until then, and the side window's thread waits for that
  redraw, which closing the window ends.
  So under Wayland no thread waits in the driver for a covered window, which would never end.

## Consequences

- Where Vulkan works, the app takes 6 to 8 ms longer to start, with three adapters to ask about, and
  nothing else changes.
- With OpenGL, a picture that arrives right after another waits for the display, for up to one
  refresh.
- A video decoder that keeps its pictures on the GPU needs Vulkan, so with OpenGL they pass through
  main memory, from NVDEC, VAAPI or the CPU.
- On a computer whose only Vulkan driver runs on the CPU, the windows are still drawn by the CPU,
  even if OpenGL could use the GPU.
- Once `wgpu` can present with OpenGL without waiting for the display, the waiting for redraws can
  go.

## References

- `crates/jetkvm-desktop/src/graphics.rs`, `crates/jetkvm-desktop/src/side/worker.rs`
