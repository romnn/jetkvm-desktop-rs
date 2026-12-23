# 22. On the shared Vulkan device, `wgpu` waits for its own queue alone

**Status:** proposed · **Date:** 2026-12-23

Supersedes the part of [ADR 8](0008-vulkan-video-on-linux.md) in which the render thread holds the
decoder's queues while it configures or drops a surface.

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

Holding the lock for less was not enough: replacing the surface, so that only dropping the old one
holds the lock, still stopped the decoder for up to 73 ms on a busy display server.
Configuring only once the size has settled would stop the picture during every resize, also on an
idle machine, where it now keeps its 60 frames per second.

## Consequences

- The decoder no longer waits while the render thread talks to the display server: in the same resize
  no access unit was lost, no keyframe was requested, and pictures were shown at most 86 ms late.
- The render thread still waits for the display server at each step, so on a busy one a resize shows
  few pictures, each the newest.
- A decoder whose submission never returns no longer blocks the window.
  A driver that stalls `wgpu`'s queue behind the hung one still does.
- An update of `wgpu` has to be checked for other uses of `vkDeviceWaitIdle`, which would wait for
  its own queue only.
- The wait belongs in `wgpu`'s release of a swapchain, where the queue is known.
  Once a release of `wgpu` waits there for its queue alone, the replaced function goes away, and
  `open_with_callback` can open the device again.

## References

- `crates/jetkvm-desktop-video/src/decode/ffmpeg/linux/vulkan/own_queue.rs`, `device.rs`.
- `vkDeviceWaitIdle` and `vkQueueWaitIdle` in the Vulkan specification: the first is the second for
  every queue of the device.
