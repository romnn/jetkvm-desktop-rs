# 20. Windows decodes through the same static FFmpeg as Linux: D3D11VA, then software

**Status:** proposed, extended by [ADR 30](0030-vulkan-video-on-windows.md) · **Date:** 2026-12-22

Supersedes the Windows decoder of [ADR 3](0003-hardware-decoding-per-platform.md), Media
Foundation's transforms and their need for the HEVC Video Extensions; the rule of
[ADR 6](0006-releases-link-everything-they-can-statically.md) that Windows links no FFmpeg; and
the exception of [ADR 11](0011-software-decoding-is-the-last-backend.md) that Windows keeps
hardware only.
Extends [ADR 19](0019-every-linux-build-links-one-static-ffmpeg.md)'s pinned static FFmpeg to
Windows.

## Context

Windows decoded only through Media Foundation's H.264 and HEVC transforms on Direct3D 11.
A machine without a usable hardware decoder, or a GPU that refused the stream, showed no video, and
H.265 needed Microsoft's HEVC Video Extensions from the Microsoft Store, which cost money.
The Windows decoder had its own decode loop and recovery, outside the `Fallback` that ADR 11 gives
Linux and macOS, so it kept its transform's references across a gap
([#27](https://github.com/romnn/jetkvm-desktop-rs/issues/27)).

FFmpeg drives the GPU's DXVA decoder itself through its D3D11VA hardware device, which takes the
H.265 profile from the GPU's driver, and loads `d3d11.dll` and `dxgi.dll` only when it opens a
device.
The decoder that Linux runs on FFmpeg is already independent of the platform but for its hardware
backends.

## Decision

- **Windows runs the decoder Linux runs**, `decode/ffmpeg`, with its backends, its `Fallback` and
  its recovery.
  Its backends are `d3d11va`, FFmpeg's D3D11VA device with each picture read back to host memory,
  the way `nvdec` and `vaapi` read theirs, and then `software`.
  Each platform's module under `decode/ffmpeg` names only its hardware backends.
- **Every Windows build links the pinned static FFmpeg of ADR 19**, built by the same recipe and
  `build.rs` for Windows targets, with D3D11VA and Windows threads in place of NVDEC, Vulkan video
  and VAAPI.
  Beyond the libraries every Windows binary links, it adds only `bcrypt`.
- **Native Windows builds use Rust's GNU toolchain**, the one the releases ship, in an MSYS2
  MINGW64 shell, which provides the POSIX shell, make and the MinGW compiler that the recipe needs.
  The MSVC toolchain is not supported.

## Consequences

- A Windows machine whose GPU cannot decode the stream decodes it on the CPU, and H.265 needs no
  extension from the Store.
- Windows recovers as Linux does: a gap retires the decoder, and the next random-access picture
  opens a fresh one, skipping the RASL pictures of a starting CRA picture.
- The `windows` crate leaves the video crate, and with it Media Foundation's readback, its
  blocking `Map` and its picture buffers allocated per picture.
  FFmpeg's D3D11VA readback also maps its staging texture without a deadline, as the other
  readback backends' calls do ([#35](https://github.com/romnn/jetkvm-desktop-rs/issues/35)).
- Building on Windows needs MSYS2 with make, diffutils, MinGW's gcc and clang, the last for
  bindgen, and a path without spaces for the FFmpeg cache, since FFmpeg's build splits its paths
  at spaces.
  CI's Windows job builds and tests the GNU target this way; the Linux lint job cross-checks it with
  cargo-zigbuild, as the release builds it.
- The Windows release carries FFmpeg's LGPL notice and source, as the Linux release does.

## References

- `crates/jetkvm-desktop-video/src/decode/ffmpeg/`, `crates/jetkvm-desktop-ffmpeg-sys/`,
  `.github/workflows/test.yaml`
- FFmpeg's D3D11VA device: `libavutil/hwcontext_d3d11va.c`
