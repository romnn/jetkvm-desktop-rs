# 6. Releases link everything they can statically, and load only what the host must provide

**Status:** proposed, partly superseded by [ADR 19](0019-every-linux-build-links-one-static-ffmpeg.md) and [ADR 20](0020-windows-decodes-through-the-same-ffmpeg.md), extended by [ADR 61](0061-releases-for-six-kinds-of-computer.md) · **Date:** 2026-12-18

## Context

The client is released as prebuilt binaries for Linux, macOS and Windows, cross-built from Linux by goreleaser with cargo-zigbuild, and as a Homebrew cask.

A static musl binary cannot be the Linux release.
The client loads the window system's libraries, the Vulkan driver and the GPU's video decoder libraries from the system at runtime, and a static musl binary has no dynamic loader.
A dynamically linked musl binary cannot load them either, because the system built them against glibc.

The Linux decoder uses FFmpeg (ADR 3), whose `libavcodec` differs in version and licence between distributions: Ubuntu's is a GPL build.
A release that links the system's FFmpeg runs only on the distribution it was built for.

## Decision

A release links every library it can statically, so it runs the same on every machine and needs nothing installed beside it.
Only what has to match the host comes from the system:

- glibc and its loader on Linux;
- the window system and the GPU drivers, which winit, wgpu and FFmpeg load at runtime rather than link, so a missing one disables a feature instead of stopping the binary from starting;
- the system frameworks on macOS and Windows.

A new dependency follows the same rule.

Linux releases are `x86_64-unknown-linux-gnu.2.30` and `aarch64-unknown-linux-gnu.2.30` binaries: zig links them against glibc 2.30, so one binary runs on any distribution with glibc 2.30 or newer.
Beyond glibc it needs only what any graphical program needs: a display server and a Vulkan driver, which for video must decode the stream's codec through Vulkan video, or an NVIDIA driver and GPU that decode it through NVDEC.

They link FFmpeg statically, built by `scripts/build-ffmpeg.sh` from pinned, checksummed sources for each target, into a directory of each release run's own:

- FFmpeg itself, configured as LGPL, with only `libavcodec`, `libavutil`, and the H.264 and H.265 decoders, including their hand-written x86 and ARM SIMD; NASM assembles the x86 part.
- Vulkan video ([ADR 8](0008-vulkan-video-on-linux.md)), which needs only Khronos' Vulkan headers at build time, pinned to a version FFmpeg builds with: FFmpeg loads the Vulkan loader when it runs.
- NVDEC, which needs only NVIDIA's codec headers at build time: FFmpeg loads the CUDA driver when it runs.
  Neither links a library into the binary, so it needs no more than glibc's `libc`, `libm`, `libpthread` and `libdl` and the dynamic loader.
- No VAAPI: FFmpeg links libva rather than loading it, and libva cannot be linked statically here.

`FFMPEG_DIR` names the prefix for `ffmpeg-sys-next`, and the `static-ffmpeg` feature of `jetkvm-desktop-video` makes it link that prefix statically.
Development builds and CI link the system's FFmpeg without the feature, so building from source needs only the distribution's development packages.

macOS decodes without FFmpeg (ADR 3), and links it only to read the videos of
[ADR 93](0093-the-sound-of-a-tv-matches-its-picture-by-one-number.md).
Windows links the one of [ADR 20](0020-windows-decodes-through-the-same-ffmpeg.md).

Every archive carries the LGPL text and a notice, and every release attaches the FFmpeg source it was built from.

## Consequences

- A release decodes video on any GPU whose Vulkan driver decodes the codec, and which has queues for FFmpeg beside the renderer's ([ADR 8](0008-vulkan-video-on-linux.md)), and on NVIDIA GPUs through NVDEC as before.
  A build from source also decodes through VAAPI, which covers Intel and AMD GPUs whose drivers lack Vulkan video.
- The LGPL allows the static link: the notice names the attached FFmpeg source and the build script, and the client's source is public, so anyone can relink it against another FFmpeg.
- Each release run builds FFmpeg anew, a few minutes per Linux target, so changed build flags can never ship stale libraries.
- The pinned sources are bumped by hand, like any dependency, once a release has cleared the dependency cooldown.

## References

- `scripts/build-ffmpeg.sh`, `.goreleaser.yaml`, `crates/jetkvm-desktop-video/Cargo.toml`, `licenses/NOTICE.md`
- [ADR 3](0003-hardware-decoding-per-platform.md) for the decoders per platform
