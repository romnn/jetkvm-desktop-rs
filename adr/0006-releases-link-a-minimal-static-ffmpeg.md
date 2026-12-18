# 6. Releases are glibc binaries that link a minimal FFmpeg statically

**Status:** proposed · **Date:** 2026-12-18

## Context

The client is released as prebuilt binaries for Linux, macOS and Windows, cross-built from Linux by goreleaser with cargo-zigbuild, and as a Homebrew cask.

A static musl binary cannot be the Linux release.
The client loads the window system's libraries, the Vulkan driver and the GPU's video decoder libraries from the system at runtime, and a static musl binary has no dynamic loader.
A dynamically linked musl binary cannot load them either, because the system built them against glibc.

The Linux decoder uses FFmpeg (ADR 3), whose `libavcodec` differs in version and licence between distributions: Ubuntu's is a GPL build.
A release that links the system's FFmpeg runs only on the distribution it was built for.

## Decision

Linux releases are `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu` binaries that zig links against an old glibc, so one binary runs on every current distribution: it needs glibc 2.30 and nothing else from the system to start.

They link FFmpeg statically, built from pinned, checksummed sources by `scripts/build-ffmpeg.sh` for each target before goreleaser builds:

- FFmpeg itself, configured as LGPL, with only `libavcodec` and `libavutil`, the H.264 and H.265 decoders and parsers.
- NVDEC and Vulkan video decoding, which need only NVIDIA's codec headers and the Vulkan headers at build time.
  FFmpeg loads the CUDA and Vulkan drivers when it runs, so the binary links no FFmpeg, CUDA or Vulkan library.
- No VAAPI: FFmpeg links libva rather than loading it, and libva cannot be linked statically here.

The `static-ffmpeg` feature of `jetkvm-video` switches `ffmpeg-sys-next` to that prefix, which `FFMPEG_DIR` names per target.
Development builds and CI keep linking the system's FFmpeg, so building from source needs only the distribution's development packages.

macOS and Windows link no FFmpeg; their decoders use the system's own APIs (ADR 3).

## Consequences

- A release decodes on NVIDIA GPUs through NVDEC.
  It decodes on Intel and AMD GPUs once the decoder uses FFmpeg's Vulkan video decoding, which their Mesa drivers provide; until then only a build from source decodes there, through VAAPI.
- The LGPL allows static linking because the complete source of the client and the script that builds FFmpeg are public, so anyone can relink it with another FFmpeg.
- FFmpeg 9.1 does not build against Vulkan headers newer than v1.4.369, which dropped an extension it names; the pins move together.
- The pinned sources are bumped by hand, like any dependency, once a release has cleared the dependency cooldown.

## References

- `scripts/build-ffmpeg.sh`, `.goreleaser.yaml`, `crates/jetkvm-video/Cargo.toml`
- [ADR 3](0003-hardware-decoding-per-platform.md) for the decoders per platform
