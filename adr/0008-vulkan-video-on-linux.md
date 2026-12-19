# 8. Linux decode backends, led by Vulkan video on `wgpu`'s device

**Status:** proposed · **Date:** 2026-12-18

## Context

[ADR 3](0003-hardware-decoding-per-platform.md) left Linux decoding on a host-readback path
(`av_hwframe_transfer_data` from CUDA or VAAPI into host NV12, then `wgpu::Queue::write_texture`
back to the GPU) and said a faster Linux path would get its own ADR.

At 3840x2160 and 60 fps each NV12 picture is 12.4 MB; copying it from VRAM to host memory and back
moves 1.49 GB/s over PCIe and takes most of the decode-to-draw time: 5.16 ms per frame on an RTX 5060
Ti in an offline 4K H.265 benchmark, 1.11 ms of it on the render thread for `write_texture`.

FFmpeg's Vulkan video decoder can run on the `VkDevice` `wgpu` renders with.
Its pictures cannot be sampled where they are: FFmpeg keeps decoding into and referencing its DPB
images (on NVIDIA every output image is a DPB slot), moving them between layouts `wgpu` does not
track.

## Decision

### Backends are features, tried in order

`jetkvm-video` has one Cargo feature per Linux backend, all on by default:

1. `vulkan`: Vulkan video on `wgpu`'s device, each picture copied on the GPU into the textures the
   renderer samples.
2. `nvdec`: NVDEC through CUDA, each picture read back to host memory.
   It serves NVIDIA drivers without Vulkan video.
3. `vaapi`: VAAPI, each picture read back to host memory.

Each lives in its own module under `decode/linux/`; the packet, codec and recovery loop is shared and
has no feature gates.
A Linux build without any backend fails to compile.

A backend stays once it is built, as its own feature, whatever it measures today, because drivers
change which one is fastest; measurements set only the default order.
The first backend in that order is the one measured and kept at its best; the others must keep
compiling in the cargo-fc feature matrix and are fixed when a problem is reported.

The decoder binds a backend to the stream configuration, the codec and its sequence parameter set.
A backend counts as accepted once FFmpeg has described hardware frames for that configuration and
they hold NV12, the only layout the renderer draws, which the decoder checks in `get_format`.
When FFmpeg refuses (it then offers `get_format` no hardware format) or the frames hold anything
else, the next backend takes over until the sequence changes, and a stream no backend takes is
reported as unsupported.

### One owner per queue of the shared device

The `vulkan` backend opens `wgpu`'s device itself, with the Vulkan video extensions and features, and
one queue plan feeds both the `VkDeviceQueueCreateInfo`s and FFmpeg's queue family table:

- `wgpu` renders and presents on queue 0 of family 0, and nothing else submits there but the render
  thread's own picture copies.
- FFmpeg decodes, and prepares new frames with compute and transfer work, on one queue of each other
  family it needs.
  Each family is listed with its real capabilities, in FFmpeg's documented order of preference, the
  graphics family last with no queue for FFmpeg; it is listed so FFmpeg's frames can be read on it.
  A GPU whose only compute or transfer family is family 0 gets no Vulkan video.
- FFmpeg submits under `AVVulkanDeviceContext.lock_queue`, which the render thread also takes around
  work that waits for the whole device: configuring or dropping a surface, where `wgpu` calls
  `vkDeviceWaitIdle`.

### The render thread copies each picture

After acquiring the surface, the render thread takes the newest picture, which still holds its
`AVVkFrame` in FFmpeg's pool, and under FFmpeg's frame lock records the two plane copies on `wgpu`'s
queue, waiting on the GPU for the frame's timeline semaphore at its current value and signalling the
next, then publishes the new layout and value, as FFmpeg's `AVVkFrame` contract asks.
The copy, its barriers and the render pass that samples the result are ordered on one queue, so the
copy needs no CPU wait and no second queue.
(`wgpu-hal` 30's Vulkan queue does take extra wait and signal semaphores, `add_wait_semaphore`, but
a copy on `wgpu`'s own queue has no use for them.)

The renderer creates the destination textures through `wgpu`, writes them once so `wgpu` counts
them as initialized, and moves them to the sampled state with `transition_resources`, so the state
`wgpu` tracks is true; every copy reaches the images through `as_hal`, starts from that state's
`SHADER_READ_ONLY_OPTIMAL` layout and ends in it.
When the picture's size changes, the new textures and their bind group replace the drawn ones only
once the first copy into them is submitted.
Each copy submission owns its picture and its textures until its fence signals, which the render
thread checks without blocking every frame.

The backend initializes FFmpeg's frames context itself, inside `get_format`, with only the uses
this crate makes of the frames: decoding, referencing, and being copied from.
It refuses frames that keep their two planes in separate images, which the copy cannot read.

## Consequences

- No host readback and no `write_texture` on the render thread; on the RTX 5060 Ti the offline 4K
  H.265 benchmark of the GPU copy went from 5.16 ms to 1.83 ms per frame from decode to draw.
- GPUs without Vulkan video, or without queues for FFmpeg beside `wgpu`'s, decode with NVDEC or
  VAAPI.
- Releases carry the `vulkan` backend too: their static FFmpeg is built with Vulkan video
  ([ADR 6](0006-releases-link-everything-they-can-statically.md)).
- The backend builds against FFmpeg 7.1 to 9.1.
  It leaves the per-purpose queue fields that FFmpeg 9 removed at zero, which FFmpeg 7 and 8 read
  as naming no queue, and FFmpeg 9 deprecates `lock_queue` for
  `VK_KHR_internally_synchronized_queues`, which the backend must adopt before FFmpeg drops it.
- `ash` and `parking_lot` are dependencies of the `vulkan` feature only.
- All `unsafe` Vulkan and FFmpeg code stays in `crates/jetkvm-video/src/decode/linux/`.

## References

- [ADR 3](0003-hardware-decoding-per-platform.md), which this record extends for Linux.
- `crates/jetkvm-video/src/decode/linux/`, `crates/jetkvm-video/src/render.rs`.
- FFmpeg's `AVVkFrame` and `AVVulkanDeviceContext`: `libavutil/hwcontext_vulkan.h`.
