# 8. Zero-copy Vulkan Video decoding on Linux over a shared `VkDevice`

**Status:** proposed · **Date:** 2026-12-18

## Context

[ADR 3](0003-hardware-decoding-per-platform.md) left Linux decoding on a host-readback path
(`av_hwframe_transfer_data` from CUDA or VAAPI into host NV12, followed by `wgpu::Queue::write_texture`
back to the GPU) and noted that zero-copy on Linux would get its own ADR.

At 3840x2160 and 60 fps, each NV12 picture is 12.4 MB; copying it from VRAM to host memory and back
moves 1.49 GB/s over PCIe and accounts for the majority of the decode-to-draw time (5.16 ms/frame on
an RTX 5060 Ti in an offline 4K H.265 benchmark, with 1.11 ms on the render thread for `write_texture`).

Two zero-copy approaches were considered:

- **Direct sampling of FFmpeg's DPB `VkImage`.** FFmpeg's Vulkan Video decoder on NVIDIA uses
  coincident DPB/output images, so later P-frames transition the same `VkImage` back to
  `VK_IMAGE_LAYOUT_VIDEO_DECODE_DPB_KHR`. `wgpu` tracks texture layouts independently and cannot
  coordinate per-frame DPB layout transitions or wait on external Vulkan timeline semaphores inside
  `Queue::submit`.
- **Shared `VkDevice` with a GPU-local VRAM copy into pooled `wgpu` textures.** Create one `VkDevice`
  for `wgpu` and FFmpeg (via `wgpu_hal::vulkan::Adapter::open_with_callback`), enable Vulkan Video
  decode extensions and queues, and on the decoder thread copy each completed `AVVkFrame`'s luma and
  chroma planes directly in VRAM (`vkCmdCopyImage`, ~0.03 ms on discrete GPUs) into a pooled pair of
  `R8Unorm` / `Rg8Unorm` textures wrapped in `wgpu::Texture` with `initial_state = TextureUses::RESOURCE`.

## Decision

- `jetkvm-video` exposes a platform-neutral `request_device(adapter)` entrypoint returning
  `GraphicsDevice { device, queue, video: VideoContext }`, and `Decoder::with_context(VideoContext)`.
  Other platforms (macOS, Windows) keep the same interface and can later populate `VideoContext` for
  VideoToolbox or D3D11/D3D12 zero-copy without changing callers.
- On Linux, `request_device` probes the `wgpu` Vulkan adapter for Vulkan 1.3, Vulkan Video decode
  extensions (`VK_KHR_video_queue`, `VK_KHR_video_decode_queue`, `VK_KHR_video_decode_h265` /
  `VK_KHR_video_decode_h264`), `synchronization2`, `timelineSemaphore`, and a spare graphics or
  compute queue that never collides with `wgpu`'s `(family 0, index 0)` queue.
- When available, `request_device` opens the shared `VkDevice` through `wgpu-hal` and wraps it in
  `VideoContext`. `OpenDecoder` prefers `AV_HWDEVICE_TYPE_VULKAN` on that shared device and falls back
  to CUDA (NVDEC) or VAAPI host readback when Vulkan Video is unavailable or fails to open.
- Each decoded `AVVkFrame` is locked via `AVVulkanFramesContext::lock_frame`, copied in VRAM on the
  dedicated copy queue (waiting on FFmpeg's timeline semaphore on the GPU and signaling the next
  value), transitioned to `VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL`, and unreferenced immediately so
  the DPB pool is never starved.
- Pooled `wgpu::Texture` slots own their `VkImage` and `VkDeviceMemory` through `wgpu-hal`
  (`TextureMemory::Dedicated`, `drop_callback: None`), eliminating any `Device` <-> `Texture` drop
  cycle. `VideoRenderer::upload` takes `DecodedFrame` by value, caches bind groups per pool slot id,
  and retires replaced GPU frames inside `queue.on_submitted_work_done` so a slot cannot be reused
  while a prior render pass still samples it.
- All `unsafe` Vulkan and FFmpeg FFI stays inside `crates/jetkvm-video/src/decode/linux/`.

## Consequences

- Works across NVIDIA, AMD and Intel GPUs that implement Vulkan 1.3 Video Decode, with no vendor SDK.
- Zero host memory readback and zero `queue.write_texture` upload on the render thread: on an RTX 5060
  Ti decoding 271 real 4K H.265 frames, steady-state decode-to-draw drops from 5.16 ms/frame (181 fps)
  to 1.83 ms/frame (535 fps, 2.95x faster), with render-thread upload dropping from 1.11 ms to 0.00 ms
  and bit-exact pixel output (`max_channel_diff = 0`).
- Machines without Vulkan 1.3 Video Decode automatically fall back to CUDA or VAAPI host readback.
- `jetkvm-video` adds `ash` and `parking_lot` as Linux-only direct dependencies (both already present
  in `Cargo.lock` via `wgpu`), keeping `jetkvm-desktop` and `jetkvm-client` free of Vulkan and FFmpeg.

## References

- [ADR 3](0003-hardware-decoding-per-platform.md) (extended by this record for Linux zero-copy).
- `crates/jetkvm-video/src/decode/linux/vulkan.rs`, `crates/jetkvm-video/src/decode/linux/mod.rs`,
  `crates/jetkvm-video/src/render.rs`.
