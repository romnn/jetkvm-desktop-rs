# 25. Decoded pictures stay on the GPU on macOS through Metal

**Status:** proposed · **Date:** 2026-12-25

Extends [ADR 3](0003-hardware-decoding-per-platform.md) for macOS, keeping decoded VideoToolbox
pictures on the GPU without copying their planes through the CPU.

## Context

[ADR 3](0003-hardware-decoding-per-platform.md) left macOS decoding on a host upload path: locking
each VideoToolbox `CVPixelBuffer` for reading, packing strided rows when needed, and uploading both
NV12 planes into `wgpu` textures with `wgpu::Queue::write_texture`, deferring Metal IOSurface
import to its own ADR.

At 3840x2160 and 60 frames per second, each NV12 picture is 12.4 MB, or 744 MB/s of planes to pack,
stage and blit into Metal private textures.
Even on Apple silicon's unified memory, that work spends CPU time and memory bandwidth on every
shown picture.

VideoToolbox already decodes into IOSurface-backed NV12 pixel buffers, and CoreVideo's
`CVMetalTextureCache` wraps each plane directly as an `MTLTexture` on `wgpu`'s `MTLDevice`.
Every CoreVideo and Metal symbol it needs has been part of macOS since 10.13 (and the texture cache
itself since 10.11), well inside the macOS 11 baseline of
[ADR 7](0007-macos-api-tiers-are-features.md).

## Decision

### Shared Metal context, selected the same way as Linux

- `request_device` opens an ordinary `wgpu` device; Metal needs no extra device extensions or
  decoder queues beside `wgpu`'s.
- With `Acceleration::Hardware`, it borrows `wgpu`'s `MTLDevice` through
  `wgpu::Device::as_hal::<wgpu::hal::api::Metal>()` and creates one `CVMetalTextureCache` configured
  with `kCVMetalTextureUsage = MTLTextureUsageShaderRead`, stored in `VideoContext` behind a
  `parking_lot::Mutex` because CoreVideo does not guarantee concurrent calls on one cache are safe.
- With `Acceleration::Off` (`--software-decoding`), no texture cache is created;
  `VideoContext::default()` holds none either, and an adapter that is not Metal or fails to open a
  cache falls back to `VideoContext::default()`.
  No new option or mode is added.

### Metal-compatible buffers wrapped per plane

- When `VideoContext` carries a shared Metal cache, `Session::open` adds
  `kCVPixelBufferMetalCompatibilityKey = true` beside `kCVPixelBufferIOSurfacePropertiesKey` in
  VideoToolbox's destination attributes.
- On `take_picture`, each uncropped 8-bit NV12 buffer (clean aperture covering the full planes from
  `(0, 0)` and zero left or top extended-pixel padding; right and bottom macroblock padding such as
  1080 to 1088 is allowed) is wrapped through `CVMetalTextureCacheCreateTextureFromImage`: plane 0
  as `MTLPixelFormatR8Unorm` and plane 1 as `MTLPixelFormatRG8Unorm`.
- Before handing either plane to `wgpu`, the decoder verifies its `MTLTexture` type (`Type2D`),
  pixel format, dimensions, single mip/layer/sample counts, `ShaderRead` usage, non-framebuffer-only
  flag and matching vertical orientation (`CVMetalTextureIsFlipped == CVImageBufferIsFlipped`).
- Each plane is wrapped with `wgpu::hal::metal::Device::texture_from_raw` and adopted with
  `wgpu::Device::create_texture_from_hal::<wgpu::hal::api::Metal>` in `TextureUses::RESOURCE`.
- Colours, range (`420v` versus `420f`), bit depth (8-bit NV12 only) and chroma siting flow through
  the same `ColorSpace` uniform and `video.wgsl` shader as the CPU path.

### Lifetime owned by `wgpu`'s `LifetimeTracker` and `DropCallback`

- Each plane's `hal::metal::Texture` carries a `hal::DropCallback` owning its
  `CFRetained<CVMetalTexture>` and a shared `Arc<Backing>` owning the `CFRetained<CVPixelBuffer>`
  and the mutex-guarded `CVMetalTextureCache`.
  `Backing` intentionally does not hold `wgpu::Device`, so no reference cycle can form and
  `wgpu::Device` is never dropped re-entrantly inside `wgpu`'s maintenance lock.
- `wgpu_core`'s `LifetimeTracker` retains an `Arc` to every texture referenced by a submitted
  command buffer in `EncoderInFlight::trackers`, and drops it in `triage_submissions` only after
  `wgpu_hal`'s Metal command buffer `addCompletedHandler` signals that submission complete (on the
  next `queue.submit`, `device.poll`, or `queue` drop).
- When the last reference drops, `wgpu_hal::metal::Texture` drops its `MTLTexture` before its
  `DropGuard`; each plane's callback releases its `CVMetalTexture` before decrementing the shared
  `Backing`, and once both planes drop, `Backing::drop` releases the `CVPixelBuffer` and calls
  `CVMetalTextureCacheFlush(cache, 0)` so CoreVideo evicts the unused cache entries and returns the
  buffer to VideoToolbox's pool at once.
- Because replacing `VideoRenderer`'s current picture never recycles a buffer still sampled by the
  GPU, `GpuPicture::REUSES_IMAGES` is `false` and `VideoRenderer::draws_decoder_images()` returns
  `false` on macOS, avoiding Linux Vulkan's render-thread poll wait.

### Fallback to CPU upload

- A picture that is cropped (clean aperture smaller than its planes, or non-zero left/top offset or
  left/top extended pixels) or fails Metal import takes `HostPicture` (read-only lock and
  `write_texture`) without error.
- Binding an imported picture onto a different `wgpu::Device` returns `DecodeError::WrongDevice`.
- CoreVideo and Metal calls run inside `objc2::rc::autoreleasepool` so the long-lived decoder thread
  never accumulates autoreleased objects.

## Consequences

- Eliminates per-frame CPU row packing, staging copies and GPU upload blits on macOS, with no extra
  GPU copy pass (unlike Linux Vulkan's DPB copy in [ADR 8](0008-vulkan-video-on-linux.md)).
- Replacing a picture in the renderer never stalls waiting for the previous draw to finish.
- No macOS API tier feature is needed ([ADR 7](0007-macos-api-tiers-are-features.md)).
- `jetkvm-desktop-video` adds direct macOS dependencies on `objc2`, `objc2-metal` and
  `parking_lot`, all already present in `Cargo.lock`.
- All `unsafe` CoreVideo and Metal HAL interop stays inside
  `crates/jetkvm-desktop-video/src/decode/macos/`.
- Cropped streams with a clean aperture smaller than their planes or left/top crop still go through
  the CPU upload path; sampling a UV sub-rectangle in `video.wgsl` would cover them too if cropped
  streams ever become common.
- On macOS CI, unit tests verify GPU delivery, pixel equality with the CPU path across H.264 BT.709
  limited and H.265 BT.601 full streams, buffer release after GPU completion, and crop and import
  fallbacks; Mac owners can compare both hardware paths locally with
  `cargo run --release -p jetkvm-desktop-video --example decode -- --compare <file.h265>`.

## References

- [ADR 3](0003-hardware-decoding-per-platform.md), [ADR 7](0007-macos-api-tiers-are-features.md),
  [ADR 8](0008-vulkan-video-on-linux.md).
- `crates/jetkvm-desktop-video/src/decode/macos/metal.rs`,
  `crates/jetkvm-desktop-video/src/decode/macos/mod.rs`,
  `crates/jetkvm-desktop-video/src/render.rs`.
- Apple CoreVideo documentation: `CVMetalTextureCache` and `CVMetalTexture`.
