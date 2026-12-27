# 22. On the shared Vulkan device, `wgpu` waits for its own queue alone

**Status:** proposed · **Date:** 2026-12-23

Supersedes the parts of [ADR 8](0008-vulkan-video-on-linux.md) in which the render thread holds the
decoder's queues while it configures or drops a surface, and in which it gives the images of a
picture back to the decoder.

## Context

Before `wgpu` releases a swapchain it calls `vkDeviceWaitIdle`, so that the GPU has finished all work
submitted on it.
Vulkan allows that call only while no other thread submits to any queue of the device, so the render
thread took the decoder's queue lock around configuring and dropping a surface.

`wgpu` waits and works on the swapchain in one call, and the work is the slow part.
With an NVIDIA driver on X11, creating a swapchain makes about 35 round trips to the display server,
and destroying one in use makes some too.
On an idle machine that takes 3 to 6 ms, and on a busy one it took 200 ms and more, for each step of
a resize.
The decoder stood still for all of it: in a resize at 310 ms a step, 128 of 205 access units were
lost, the decoder asked for four keyframes, and pictures were shown up to 1.3 s late.

A decoder that hangs in the driver keeps the lock forever, and the window hung with it at its next
resize or when it closed.
The two threads shared a second lock, around the list of image sets that no one used.
The render thread put the set of each picture it was done with into the list, and the decoder
destroyed the sets of an old size while it held the lock.
A driver that hung there blocked the window as well.

## Decision

On the device it shares with the decoder, `wgpu` waits for its own queue where it would wait for the
whole device.

- `wgpu` submits and presents on one queue, so that queue being idle tells it as much about its
  swapchain as the whole device being idle does.
  Releasing a swapchain is the only place where `wgpu` 30 calls `vkDeviceWaitIdle`.
- The video crate creates the `VkDevice` itself and hands it to `wgpu` with that one function
  replaced by `vkQueueWaitIdle` for `wgpu`'s queue.
- The render thread no longer takes the decoder's queue lock, and the app configures and drops its
  surface like any other.
  The lock stays around the decoder's own submissions, as every decoder of a `VideoContext` uses the
  same queues.

The decoder thread alone has the list of the image sets.

- A picture only refers to its set, and so do the `wgpu` textures it is drawn through, for as long as
  `wgpu` uses them.
  The render thread lets go of a picture by dropping that reference, which takes no lock.
- The decoder copies into a set that nothing but its list refers to, and destroys such sets of another
  size.
- The decoder thread makes the textures anew for each picture, and the renderer its bind group, as on
  macOS, which together takes 0.08 ms with an RTX 3090.
  What fails before that counts against the backend
  ([ADR 11](0011-software-decoding-is-the-last-backend.md)): creating the images, copying into them, or
  finding the Vulkan device behind `wgpu`'s.
  An error of `wgpu` as it takes the images over does not: it goes to the device's error handler, which
  panics, and that ends the session.
  The textures are also made for pictures that the window never takes, as while it is minimized.
  Then a 4K picture leaves the decoder after 2.7 ms in the median, as it did without them.
  A bind group kept with the set would go with it on the decoder thread, where `wgpu` holds a lock
  across a driver call that the render thread needs for its own bind groups.
  Reliability is not traded for latency ([ADR 9](0009-latency-first-reliable-on-every-machine.md)).

Holding the queue lock for less was not enough: replacing the surface, so that only dropping the old one
holds the lock, still stopped the decoder for up to 73 ms on a busy display server.
Configuring only once the size has settled would stop the picture during every resize, also on an
idle machine, where it now keeps its 60 frames per second.

## Consequences

- The decoder no longer waits while the render thread talks to the display server: in the same resize
  no access unit was lost, no keyframe was requested, and pictures were shown at most 86 ms late.
- The render thread still waits for the display server at each step, so on a busy one a resize shows
  few pictures, each the newest.
- A decoder that hangs in the driver no longer blocks the window, which keeps the last picture,
  resizes, takes input and closes.
  With a Vulkan layer that never returned from destroying one of the decoder's images, it closed in
  0.4 s, where before it never did.
- A driver that stalls `wgpu`'s queue behind the hung one still blocks it, as the next section says.
- An update of `wgpu` has to be checked for other uses of `vkDeviceWaitIdle`, which would wait for
  its own queue only.
- The wait belongs in `wgpu`'s release of a swapchain, where the queue is known.
  Once a release of `wgpu` waits there for its queue alone, the replaced function goes away, and
  `open_with_callback` can open the device again.

## When the driver stalls `wgpu`'s queue too

Then the render thread waits inside a call of its own to the driver, and nothing of ours is left in
between.
Vulkan does not say how one queue fares while another hangs, so it depends on the driver:

- NVIDIA's keeps them apart.
  With the decoder's queue stuck on the GPU for good, the window resized, drew and closed.
- Mesa's for Intel holds one lock of the device around each submission, so one that never returned
  would stop the window's too.
  With a layer that holds such a lock, the window stopped at its next submission and did not close.

Nothing short of a second device changes that.
The queues are already of different families, and priorities only order their work.
Drawing on a thread of its own would keep nothing alive but a window without a picture, which then
closes without the desktop's help, and cost handing input, egui and the surface from thread to thread.

A device of its own for the decoder would avoid the lock of a device, but no lock of the driver or the
kernel, and no GPU that hangs as a whole.
Every picture would pay for it:

- **Read back to the host,** as NVDEC does it, a 4K picture takes 5.16 ms rather than 1.83 ms from
  decode to draw (ADR 8).
  On an RTX 3090 it takes 4.5 ms rather than 2.5 ms to leave the decoder, before its upload.
- **In memory the two devices share,** it costs no copy, but an extension of its own on Linux and on
  Windows, which a driver need not offer for these images, and unsafe code for both.

No one has reported such a hang.
Where the GPU itself hangs, Linux and Windows reset it, on Linux with AMD's driver after two seconds.
The device is then lost, and the app ends with an error in its log.
A driver that waits for itself forever is not reset.
So the window may block there.

The window also destroys images itself in one case: the last picture of a session outlives its
decoder, and goes when the next picture replaces it or the window closes.
A driver that never returns from that blocks the window.

## References

- `crates/jetkvm-desktop-video/src/decode/ffmpeg/vulkan/`: `own_queue.rs`, `device.rs`, `planes.rs`.
- `vkDeviceWaitIdle` and `vkQueueWaitIdle` in the Vulkan specification: the first is the second for
  every queue of the device.
- Mesa 26.3.2, `src/intel/vulkan/anv_batch_chain.c`: `anv_queue_submit` holds the device's lock.
- `lockup_timeout` in the [parameters of `amdgpu`][amdgpu].

[amdgpu]: https://docs.kernel.org/gpu/amdgpu/module-parameters.html
