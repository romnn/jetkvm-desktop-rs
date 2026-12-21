# 19. Every Linux build links one pinned static FFmpeg, which reaches libva only when VAAPI opens

**Status:** proposed, extended to Windows by [ADR 20](0020-windows-decodes-through-the-same-ffmpeg.md) · **Date:** 2026-12-21

Supersedes how [ADR 6](0006-releases-link-everything-they-can-statically.md) builds and links
FFmpeg: the rule that development builds and CI link the system's FFmpeg, the release's "No VAAPI",
and `FFMPEG_DIR` with the `static-ffmpeg` feature.
Also supersedes the FFmpeg 7.1 and 8 that [ADR 8](0008-vulkan-video-on-linux.md)'s Vulkan backend
builds against beside 9.1.

## Context

Development builds and CI linked the distribution's FFmpeg, which `task deps:linux` installed with
sudo.
What a build from source could decode in hardware, and the bindings it compiled against, followed
that FFmpeg.
A Homebrew FFmpeg 9.1 had no hardware decoders at all, the binary did not start without
`LD_LIBRARY_PATH`, and clippy failed there while CI passed
([#51](https://github.com/romnn/jetkvm-desktop-rs/issues/51)).

Releases linked the static FFmpeg of ADR 6, which had no VAAPI, because FFmpeg links libva rather
than loading it.
libva itself cannot be linked into the binary.
It loads the VAAPI driver that the distribution installed, each driver exports one
`__vaDriverInit_1_N` for the libva it was built against and works only with a libva at least that
new, and the drivers' directory differs between distributions.
So the libva has to be the system's.

The bindings crate, `ffmpeg-sys-next`, reads a finished FFmpeg from `FFMPEG_DIR` before any build
script of ours runs, and regenerates its bindings only when that variable's value changes.
Its own build clones an unpinned FFmpeg branch and configures it its own way.
With it, a pinned FFmpeg had to be built by a step before Cargo, into a path that changes with the
recipe and that `.cargo/config.toml` repeats.

## Decision

Every Linux build, for development, CI and release, links the static FFmpeg that the workspace's
`jetkvm-desktop-ffmpeg-sys` crate builds in its `build.rs`, from the pinned, checksummed sources of
its recipe, `build-ffmpeg.sh`, with its own NASM.
The crate replaces `ffmpeg-sys-next`: it generates the bindings with bindgen and links FFmpeg's two
archives, so a plain `cargo build` builds FFmpeg first, with no task before it and no path to keep
in sync ([ADR 15](0015-established-crates-over-our-own.md): no crate builds a pinned FFmpeg).

- A built FFmpeg is kept under `$JETKVM_DESKTOP_FFMPEG_CACHE/<target>/<key>`, which
  `.cargo/config.toml` points into `target/ffmpeg`, or under `OUT_DIR` without the variable.
  The key hashes the recipe, the target and the C compiler Cargo uses for it, so a changed recipe,
  or a release's compiler for glibc 2.30, gets a prefix of its own, which every build profile
  shares.
- FFmpeg is built with the target's C compiler from the `cc` crate: the system's for a build on this
  machine, cargo-zigbuild's zig for a release.
- FFmpeg is built with VAAPI against the headers of libva 2.0.0, the first `libva.so.2`.
  In place of libva and libva-drm it links stubs that Implib.so generates, an archive of their own
  after FFmpeg's; each stub looks its function up among the libraries already loaded the first time
  it is called.
- The `vaapi` backend loads the system's `libva.so.2` and `libva-drm.so.2` for the whole process
  before it creates a device, and does not open where either is missing.

With the oldest `libva.so.2`'s headers, FFmpeg calls only functions that every `libva.so.2` exports:
a call to a newer function is either left out by FFmpeg's version checks or does not compile.

## Consequences

- Building from source on Linux, `cargo install --git` included, needs a C toolchain, curl, python3,
  xz, pkg-config and libclang, but no FFmpeg; libclang stays until the bindings can be checked in
  ([#10](https://github.com/romnn/jetkvm-desktop-rs/issues/10)).
  The first build downloads the sources and builds FFmpeg in a minute or two, and so does the
  first build after the recipe changes.
- Every Linux build decodes with the release's backends and compiles against its bindings.
  The Vulkan backend builds against the pinned FFmpeg 9.1 alone.
- Only the FFmpeg enums the decoder matches on are Rust enums, since the pinned FFmpeg writes only
  the values its headers declare; the others, flag sets among them, and Vulkan's stay integers.
- Releases decode through VAAPI too, on Intel and AMD GPUs whose drivers lack Vulkan video.
  The binary still needs only glibc to start.
- Without libva, the `vaapi` backend reports that it did not load and the next backend takes over.
  A stub that cannot find its function aborts the process, which the headers' version rules out for
  any `libva.so.2`.
- The release carries Implib.so's MIT notice, for the stubs generated from its templates.

## References

- `crates/jetkvm-desktop-ffmpeg-sys/`,
  `crates/jetkvm-desktop-video/src/decode/ffmpeg/linux/vaapi.rs`,
  `.cargo/config.toml`, `.goreleaser.yaml`, `licenses/NOTICE.md`
- [Implib.so](https://github.com/yugr/Implib.so)
- [ADR 8](0008-vulkan-video-on-linux.md) for the order of the Linux backends
