#!/bin/sh
# Builds the static FFmpeg that the Linux release links, for one Rust target, into a new prefix
# that `FFMPEG_DIR` then names.
#
# It holds only `libavcodec` and `libavutil` with the H.264 and H.265 decoders, their x86 and ARM
# SIMD, NVDEC and Vulkan video.
# Those two need only headers here, NVIDIA's codec headers and Khronos' Vulkan headers, since FFmpeg
# loads the CUDA driver and the Vulkan loader when it runs.
# The FFmpeg source it was built from is left in the prefix, for the release to attach.
#
# It needs zig, make, curl and nasm, which assembles the x86 SIMD.
#
# Usage: build-ffmpeg.sh <rust-target with glibc version> <new prefix>
# such as: build-ffmpeg.sh x86_64-unknown-linux-gnu.2.30 target/ffmpeg/1/x86_64-unknown-linux-gnu.2.30
set -eu

target=$1
prefix=$2

ffmpeg_version=9.1
ffmpeg_sha256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
nvcodec_version=n13.1.15.0
nvcodec_sha256=2255bc74d038b95aa4be30f5f66322c2176acbdb90ada1851db6993536fbeaf7
# 1.4.370 dropped a macro that FFmpeg 9.1 uses.
vulkan_headers_version=1.4.369
vulkan_headers_sha256=a63c6efc6f611e46aa83d65947398d548a718d3a32075e7b2238a930b3a42ced

case "$target" in
x86_64-unknown-linux-gnu.*) arch=x86_64 ;;
aarch64-unknown-linux-gnu.*) arch=aarch64 ;;
*)
    echo "build-ffmpeg.sh: needs a Linux gnu target with its glibc version, not $target" >&2
    exit 1
    ;;
esac
glibc=${target#*-gnu.}

# A prefix is built once: rebuilding one in place would leave Cargo linking the old libraries,
# since it reruns FFmpeg's bindings only when FFMPEG_DIR changes.
mkdir -p "$(dirname "$prefix")"
mkdir "$prefix"
prefix=$(cd "$prefix" && pwd)
work="$prefix.build"
mkdir "$work"

fetch() {
    curl -sSfL --retry 5 -o "$work/$2" "$1"
    echo "$3  $work/$2" | sha256sum -c --quiet
    tar -xf "$work/$2" -C "$work"
}
fetch "https://ffmpeg.org/releases/ffmpeg-$ffmpeg_version.tar.xz" \
    "ffmpeg-$ffmpeg_version.tar.xz" "$ffmpeg_sha256"
fetch "https://github.com/FFmpeg/nv-codec-headers/archive/refs/tags/$nvcodec_version.tar.gz" \
    nvcodec.tar.gz "$nvcodec_sha256"
fetch "https://github.com/KhronosGroup/Vulkan-Headers/archive/refs/tags/v$vulkan_headers_version.tar.gz" \
    vulkan-headers.tar.gz "$vulkan_headers_sha256"

make -C "$work/nv-codec-headers-$nvcodec_version" PREFIX="$work/deps" install
cp -R "$work/Vulkan-Headers-$vulkan_headers_version/include/." "$work/deps/include/"

# zig compiles for the same target and glibc as cargo-zigbuild, which links the result.
cd "$work/ffmpeg-$ffmpeg_version"
PKG_CONFIG_PATH="$work/deps/lib/pkgconfig" ./configure \
    --prefix="$prefix" \
    --enable-cross-compile --arch="$arch" --target-os=linux \
    --cc="zig cc -target $arch-linux-gnu.$glibc" --ar="zig ar" --ranlib="zig ranlib" \
    --extra-cflags="-I$work/deps/include" \
    --enable-static --disable-shared --enable-pic \
    --disable-autodetect --disable-everything --disable-programs --disable-doc \
    --disable-avdevice --disable-avformat --disable-avfilter --disable-swscale \
    --disable-swresample --disable-network \
    --enable-decoder=h264,hevc \
    --enable-ffnvcodec --enable-nvdec --enable-vulkan --enable-pthreads \
    --enable-hwaccel=h264_nvdec,hevc_nvdec,h264_vulkan,hevc_vulkan
# zig's glibc still exports sysctl, which glibc 2.32 removed with its header, so configure finds
# the function but the build cannot include the header.
sed -i 's/^#define HAVE_SYSCTL 1$/#define HAVE_SYSCTL 0/' config.h
make -j"$(nproc)"
make install

mv "$work/ffmpeg-$ffmpeg_version.tar.xz" "$prefix/"
rm -rf "$work"
