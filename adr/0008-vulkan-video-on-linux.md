# 8. Linux decode backends, led by Vulkan video on `wgpu`'s device

**Status:** proposed, partly superseded by [ADR 19](0019-every-linux-build-links-one-static-ffmpeg.md) and [ADR 22](0022-wgpu-waits-for-its-own-queue-alone.md), extended to Windows by [ADR 30](0030-vulkan-video-on-windows.md) · **Date:** 2026-12-18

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

`jetkvm-desktop-video` has one Cargo feature per Linux backend, all on by default:

1. `vulkan`: Vulkan video on `wgpu`'s device, each picture copied on the GPU into images the renderer
   samples.
2. `nvdec`: NVDEC through CUDA, each picture read back to host memory.
   It serves NVIDIA drivers without Vulkan video.
3. `vaapi`: VAAPI, each picture read back to host memory.

Each lives in its own module under `decode/ffmpeg/linux/`; the packet, codec and recovery loop is
shared and has no feature gates.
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

- `wgpu` renders and presents on queue 0 of family 0, and nothing else submits there.
- The decoder thread gets one queue of each other family it needs: FFmpeg decodes and prepares new
  frames on them, and the thread copies pictures out on the compute one.
  Each family is listed in FFmpeg's table with its real capabilities, in FFmpeg's documented order of
  preference; `wgpu`'s family is not listed, as nothing on it touches FFmpeg's frames.
  A GPU whose only compute or transfer family is family 0 gets no Vulkan video, and a codec that no
  family decodes goes to the next backend before FFmpeg opens a decoder.
- The decoder thread submits under `AVVulkanDeviceContext.lock_queue`'s lock, which the render thread
  also takes around work that waits for the whole device: configuring or dropping a surface, where
  `wgpu` calls `vkDeviceWaitIdle`.

### The decoder thread copies each picture

A first version copied each picture on the render thread, on `wgpu`'s queue, when it drew.
FFmpeg waits for that copy, on the GPU through the frame's semaphore and on the host when it reuses an
execution slot or frees a frame, so decoding waited for presentation, which the compositor paces, and
the render thread held the decoder's queues across `vkDeviceWaitIdle` on every surface configure.
Ownership of the copy now travels with the picture instead:

- Once per batch, right after FFmpeg submitted the newest picture's decode, the decoder thread records
  the copy of its two planes on its compute queue, under the queue lock.
  It follows FFmpeg's `AVVkFrame` contract: under the frame lock it waits on the GPU for the frame's
  timeline semaphore at its value, signals the next value, and publishes the new layout and value.
  Every image FFmpeg decodes into is decoded, copied and decoded into again in that order, by one
  thread.
- The thread then waits on the host, outside both locks, until the GPU has run the copy, for at most a
  second, and only then hands the picture out.
  FFmpeg's frame goes back to its pool at once, so the pool needs no extra frames.
- The copy writes a set of two images, luma and chroma, of the picture's size, shared concurrently
  between the compute family and `wgpu`'s.
  Every copy discards their contents and leaves them in `SHADER_READ_ONLY_OPTIMAL`.
  A set has one holder at a time, the decoder while it copies, the frame slot, or the renderer while
  it draws the set, and goes back to the decoder's pool when dropped, so a picture size never needs
  more than three sets; sets of an old size live until their last holder drops them.
- The renderer wraps a set as `wgpu` textures in the sampled state the first time it meets the set,
  after its first copy, and keeps one bind group per set.
  `wgpu` only ever samples the images, so the state it tracks stays true while the decoder writes
  them.
  The images are destroyed once neither a set nor a `wgpu` texture holds them, the textures holding
  them through their drop callbacks.
- The renderer lets go of a set only once the GPU has finished every draw submitted so far, as the
  decoder writes it again: while a newer picture waits and the last draw still runs, the render
  thread leaves the slot alone, submits nothing, and looks again a millisecond later.
- A copy that misses its deadline keeps its frame, its set and the command buffer until the GPU has
  run it; nothing is torn down, reused or signalled in its place.
  The decoder reports the failure, resumes at the next keyframe, and starts no copy before that one
  has finished.

The render thread configures the surface only when the window's size changes, when the swapchain is
outdated, or, after creating the surface again, when it is lost; a suboptimal swapchain keeps
presenting.
It configures only once the GPU has finished every draw, the same way, so the device-wide wait under
the decoder's queue lock waits for decoding work alone.

The backend initializes FFmpeg's frames context itself, inside `get_format`, with only the uses
this crate makes of the frames: decoding, referencing, and being copied from.
It refuses frames that keep their two planes in separate images, which the copy cannot read.

## Consequences

- No host readback and no `write_texture` on the render thread; on the RTX 5060 Ti the offline 4K
  H.265 benchmark of the GPU copy went from 5.16 ms to 1.83 ms per frame from decode to draw.
- Decoding never waits for the render thread or for presentation, so a hidden or stalled window
  does not hold it up.
- The decoder thread waits for every copy it hands out, so a batch waits for the GPU to finish its
  decode and copy before the next batch starts.
- FFmpeg and `wgpu` wait without a deadline in places no locking in this process can bound: FFmpeg
  for an execution slot before reusing it and for a frame's semaphore before freeing it, `wgpu` for
  its queue when configuring a surface and for the whole device when replacing or dropping a
  swapchain.
  A GPU that stops making progress hangs those calls; only a decoder in a process of its own could
  bound them.
- GPUs without Vulkan video, or without queues for FFmpeg beside `wgpu`'s, decode with NVDEC or
  VAAPI.
- Releases carry the `vulkan` backend too: their static FFmpeg is built with Vulkan video
  ([ADR 6](0006-releases-link-everything-they-can-statically.md)).
- The backend builds against FFmpeg 7.1 to 9.1.
  It leaves the per-purpose queue fields that FFmpeg 9 removed at zero, which FFmpeg 7 and 8 read
  as naming no queue, and FFmpeg 9 deprecates `lock_queue` for
  `VK_KHR_internally_synchronized_queues`, which the backend must adopt before FFmpeg drops it.
- `ash` and `parking_lot` are dependencies of the `vulkan` feature only.
- All `unsafe` Vulkan and FFmpeg code stays in `crates/jetkvm-desktop-video/src/decode/ffmpeg/`.

## References

- [ADR 3](0003-hardware-decoding-per-platform.md), which this record extends for Linux.
- `crates/jetkvm-desktop-video/src/decode/ffmpeg/`, `crates/jetkvm-desktop-video/src/render.rs`.
- FFmpeg's `AVVkFrame` and `AVVulkanDeviceContext`: `libavutil/hwcontext_vulkan.h`.
