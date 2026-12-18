# 3. Hardware decoding per platform, behind one owned frame type

**Status:** proposed · **Date:** 2026-12-18

## Context

The KVM sends H.265 or H.264 at up to 3840x2160 and 60 frames per second.
Software decoding at that size costs several CPU cores and adds latency, which defeats the point of a native client.
Each platform has one best decoder, and each delivers its frames in a different kind of memory with its own lifetime rules.

## Decision

- **macOS:** VideoToolbox, called directly through the `objc2-video-toolbox` bindings.
  Its output buffers are backed by IOSurfaces and become Metal textures without a copy (`CVMetalTextureCache`), which wgpu wraps with `texture_from_raw` on the renderer's own Metal device.
- **Linux:** FFmpeg's hardware decoders through `rsmpeg`, linked dynamically: NVDEC through the `cuda` device on NVIDIA, VAAPI on Intel and AMD, one implementation for both.
  The first version reads each decoded NV12 frame back to host memory, releases the hardware surface at once, and uploads the planes with their real strides.
  Zero-copy on Linux is a later step with its own ADR.
- **Windows:** not yet.
- There is no software decoder.
  A machine without a supported hardware decoder gets an error that names what is missing.
- The decoder picks the codec from the payload the device actually sends, not from the offer.

### The decoded frame owns its storage

`jetkvm-video` hands out one opaque `DecodedFrame` with private platform storage: owned host planes on Linux, a retained CoreVideo buffer on macOS.
The frame carries its size, crop and colour metadata, which drive the texture size and the conversion shader.
The renderer keeps whatever backs a frame alive until the GPU has finished the submission that samples it, so replacing the newest frame can never free an image in use.

### Parameter sets and resets have one owner

The decoder keeps the active parameter sets (VPS, SPS, PPS), takes in-band updates, and rebuilds its session when they change.
After a reset it accepts nothing until a random-access frame whose parameter sets it has.

### Unsafe code stays in the FFI modules

The workspace denies `unsafe_code`.
Only the modules that wrap FFmpeg, VideoToolbox, CoreVideo or the wgpu HAL import allow it, each with `#[expect(unsafe_code, reason = "...")]`, and every unsafe block carries a `// SAFETY:` comment.

## Consequences

- macOS ships without FFmpeg.
- Ubuntu's FFmpeg is a GPL build (`avcodec_license()`), which is fine for development.
  Releases link an LGPL build of their own instead ([ADR 6](0006-releases-link-a-minimal-static-ffmpeg.md)).
- Intel and AMD support is claimed only once it has been tested on such a machine.

## References

- `crates/jetkvm-video/src/decode`, `crates/jetkvm-video/src/frame.rs`.
- FFmpeg licensing: <https://ffmpeg.org/legal.html>
