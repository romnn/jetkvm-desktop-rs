# 29. OpenGL where Vulkan cannot draw with the graphics card

**Status:** proposed · **Date:** 2026-12-26

Supersedes, for Linux with OpenGL, that the side window takes its device from the viewer's adapter
and presents with `Mailbox` ([ADR 21](0021-a-viewer-and-a-side-window.md)), and that all windows
share one instance of the graphics driver ([ADR 28](0028-machines-are-found-by-asking.md)).

## Context

On a Linux computer without a Vulkan driver, such as an old or a virtual one, the app ended with an
error, although `wgpu` draws with OpenGL too.
`wgpu`'s OpenGL presents to a window only if its instance was created with the handle of the window's
display, which the app did not pass.

A Vulkan driver is no promise either.
Its device may not present to the window, as with older drivers of NVIDIA under Wayland, on laptops with two
cards and in virtual machines, or it may run on the processor beside a graphics card that only has OpenGL.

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

- **On Linux, the first window chooses between Vulkan and OpenGL,** and only devices that can draw into it
  count.
  A graphics card comes before the processor, whichever of the two it has, and Vulkan comes before OpenGL.
  The app opens OpenGL only if no graphics card draws into the window with Vulkan.
  The first window keeps the driver, device and surface that accepted its actual configuration.
  A driver can refuse the window at that last step, in which case the app tries the next one.
  Left to choose, `wgpu` would take OpenGL over some Vulkan adapters, such as a virtual GPU's.
- **Every later window draws with the same driver**, as NVIDIA's crashes under Wayland when one instance goes
  while another begins.
- **If neither can draw into the window, the app ends and says what it takes.**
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

- Where Vulkan works on the graphics card, the app opens it alone, without OpenGL beside it.
  With the listing of its three adapters, that took about 110 ms instead of 150 ms on the one machine
  it was measured on.
- With OpenGL, a picture may wait for the compositor or the driver before it shows.
- Under Wayland, the compositor paces what the app submits, and a driver can still block in a swap.
- The app does not draw with NVIDIA's OpenGL: `wgpu` wants an EGL configuration that is natively renderable,
  and that driver has none, and on Wayland `wgpu` also asks for a single buffer, which NVIDIA's `egl-wayland`
  refuses.
  The viewer can still draw with Vulkan on the processor if available.
- A video decoder that keeps its pictures on the GPU needs Vulkan, so with OpenGL they pass through
  main memory, from NVDEC, VAAPI or the CPU.
- A graphics card with OpenGL alone draws the windows also where Vulkan runs on the CPU, with the waiting
  that OpenGL brings.
- Once `wgpu` can present with OpenGL without waiting, the permission for each frame can go.

## References

- `crates/jetkvm-desktop/src/graphics.rs`, `crates/jetkvm-desktop/src/side/worker.rs`
