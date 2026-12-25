# 25. Decoded pictures stay on the GPU on macOS through Metal

**Status:** proposed · **Date:** 2026-12-25

Extends [ADR 3](0003-hardware-decoding-per-platform.md) for macOS.

## Context

[ADR 3](0003-hardware-decoding-per-platform.md) left macOS locking each VideoToolbox pixel buffer
on the CPU and uploading its NV12 planes through `wgpu`, deferring Metal import to its own ADR.
VideoToolbox already decodes into IOSurface-backed buffers that CoreVideo's Metal texture cache
can expose directly on `wgpu`'s Metal device, using macOS 10.13 APIs inside the macOS 11 baseline
of [ADR 7](0007-macos-api-tiers-are-features.md).

## Decision

- **Path selection:** on a Metal adapter with hardware decoding enabled, `request_device` borrows
  `wgpu`'s Metal device to create one mutex-guarded CoreVideo texture cache in `VideoContext`,
  reusing Linux's selection with no new option.
- **Direct textures:** VideoToolbox requests Metal-compatible IOSurface NV12 buffers.
  Each uncropped picture wraps plane 0 and plane 1 through the cache and adopts them as read-only
  `wgpu` Metal textures, feeding the same colour conversion and shader as the CPU path.
- **Lifetime:** each adopted texture carries a `wgpu` drop callback retaining its CoreVideo
  texture and a shared owner of the pixel buffer and cache (never `wgpu::Device`, avoiding
  cycles).
  `wgpu`'s submission lifetime tracker holds both textures until Metal's completion handler
  finishes every draw sampling them, then drops them; once both drop, the owner releases the pixel
  buffer and flushes the cache so VideoToolbox reclaims it at once.
  Because replacing the drawn picture never recycles an in-use buffer, macOS does not wait for the
  prior draw before uploading.
- **Fallback:** cropped pictures (non-zero origin, left or top extended pixels, or a clean
  aperture smaller than the planes), Metal import failures, non-Metal adapters and software
  decoding take the CPU upload path without error; binding on another device returns an error.
  CoreVideo and Metal calls run inside an autorelease pool so the decoder thread does not leak.

## Consequences

- Decoded macOS pictures stay on the GPU with no CPU copy, no intermediate GPU copy pass (unlike
  [ADR 8](0008-vulkan-video-on-linux.md)) and no render-thread draw wait.
- No macOS API tier feature is needed; unsafe CoreVideo and Metal interop stays in `decode/macos/`.
- Cropped streams still upload through the CPU; UV sub-rectangle sampling can cover them later.
- macOS CI verifies GPU delivery, pixel equality with CPU upload, buffer release and crop
  fallback.
- On the Mac that CI runs on, a 4K picture is ready to be drawn after 9 ms rather than 21 ms in
  H.265, and after 10 ms rather than 22 ms in H.264.
  It decodes 105 pictures a second there rather than 46, so 60 a second fit.
