# 3. Hardware decoding per platform, behind one owned frame type

**Status:** proposed, partly superseded by [ADR 20](0020-windows-decodes-through-the-same-ffmpeg.md) · **Date:** 2026-12-18

## Context

The KVM sends H.265 or H.264 at up to 3840x2160 and 60 frames per second.
Software decoding at that size costs several CPU cores and adds latency, which defeats the point of a native client.
Each platform has one best decoder, and each delivers its frames in a different kind of memory with its own lifetime rules.

## Decision

- **macOS:** VideoToolbox, called directly through the `objc2-video-toolbox` bindings, with the length-prefixed units and parameter sets it takes rewritten from the Annex B stream.
  Its output buffers are NV12 backed by IOSurfaces.
  The first version locks a buffer's planes for reading and uploads the clean aperture's rows with their real stride, like host planes; on Apple silicon that memory is shared with the GPU, so nothing is read back.
  Importing the IOSurfaces into Metal without the upload (`CVMetalTextureCache`, wrapped by wgpu's `texture_from_raw`) is a later step with its own ADR.
- **Linux:** FFmpeg's hardware decoders through the `ffmpeg-sys-next` bindings: NVDEC through the `cuda` device on NVIDIA, VAAPI on Intel and AMD, one implementation for both.
  Releases link FFmpeg statically ([ADR 6](0006-releases-link-everything-they-can-statically.md)).
  The first version reads each decoded NV12 frame back to host memory, releases the hardware surface at once, and uploads the planes with their real strides.
  Zero-copy on Linux is a later step with its own ADR.
- **Windows:** Microsoft's H.264 and HEVC decoder transforms from Media Foundation, found with `MFTEnumEx` among the synchronous video decoders by their CLSIDs and required to be Direct3D 11 aware.
  Handed a device manager for a Direct3D 11 device of their own, they decode through DXVA on any GPU vendor, into textures on that device, and the decoder drives them with the plain synchronous loop of `ProcessInput` and `ProcessOutput`.
  Vendors' asynchronous hardware transforms are not used, because NVIDIA ships none.
  The first version copies the visible rectangle of each shown picture through a staging texture into tight host NV12 planes.
  Sharing the textures with wgpu is a later step with its own ADR.
- There is no software decoder.
  A machine without a supported hardware decoder gets an error that names what is missing.
  [ADR 11](0011-software-decoding-is-the-last-backend.md) supersedes this on Linux and macOS.
- The decoder picks the codec from the payload the device actually sends, not from the offer.

### The decoded frame owns its storage

`jetkvm-desktop-video` hands out one opaque `DecodedFrame` with private platform storage: owned host planes on Linux and Windows, a retained and locked CoreVideo buffer on macOS.
The frame carries its size, crop and colour metadata, which drive the texture size and the conversion shader.
The renderer keeps whatever backs a frame alive until the GPU has finished the submission that samples it, so replacing the newest frame can never free an image in use.

### Parameter sets and resets have one owner

A parameter set arriving says what is available; the first slice of a picture says what is active.
The decoder keeps every set the stream carries in a fixed slot per ID (H.264 SPS 0–31 and PPS 0–255, H.265 VPS 0–15, SPS 0–15 and PPS 0–63), where a set with the same ID replaces the slot's, and treats an ID outside its range as a malformed stream.
For each picture it follows the PPS its first slice names to that PPS's SPS, and in H.265 to the SPS's VPS, and decodes with a format description built from exactly that chain.
A chain whose bytes differ from the current one replaces the description, and the session stays when VideoToolbox accepts the new description and the pixel format stays.
A session opens in one place only: at a random-access picture whose chain is complete, which also replaces a session that cannot follow its change.
A change the session cannot follow at a dependent picture fails, and so does a random-access picture with a set missing, so the caller asks for another keyframe.
After a failure, or after lost access units, the decoder drops its session, keeps the stored sets, and discards dependent pictures until such a picture arrives ([ADR 10](0010-recovery-and-input-have-one-owner-each.md)).
On Windows, Microsoft's decoder keeps the parameter sets itself.

### Unsafe code stays in the FFI modules

The workspace denies `unsafe_code`.
Only the modules that wrap FFmpeg, VideoToolbox, CoreVideo, Media Foundation or the wgpu HAL import allow it, each with `#[expect(unsafe_code, reason = "...")]`, and every unsafe block carries a `// SAFETY:` comment.

## Consequences

- macOS decodes without FFmpeg.
  The colour description comes from the format description VideoToolbox builds from the parameter sets, which every macOS release since 10.7 provides.
- HEVC on Windows needs Microsoft's HEVC Video Extensions from the Microsoft Store.
  Without them, or on a GPU that cannot decode the stream through DXVA, decoding fails with an error that names the codec; there is no fallback.
- Ubuntu's FFmpeg is a GPL build (`avcodec_license()`), which is fine for development.
  Releases link an LGPL build of their own instead ([ADR 6](0006-releases-link-everything-they-can-statically.md)).
- Intel and AMD support is claimed only once it has been tested on such a machine.
- 10-bit streams (H.265 Main10, decoded as P010) are not supported; the decoders and the renderer take 8-bit NV12 only.
- BT.2020 colour is drawn with the BT.709 matrix, since the conversion shader knows only BT.601 and BT.709.

## References

- `crates/jetkvm-desktop-video/src/decode`, `crates/jetkvm-desktop-video/src/frame.rs`.
- FFmpeg licensing: <https://ffmpeg.org/legal.html>
- Direct3D 11 video decoding in Media Foundation: <https://learn.microsoft.com/windows/win32/medfound/supporting-direct3d-11-video-decoding-in-media-foundation>
