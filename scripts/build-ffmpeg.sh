#!/bin/sh
# Builds the static FFmpeg that the Linux release links, for one Rust target, into a prefix that
# `FFMPEG_DIR` then names.
#
# It holds only the H.264 and H.265 decoders, with NVDEC and Vulkan video decoding.
# Both need only headers here: FFmpeg loads the CUDA and Vulkan drivers when it runs, so the
# binary links no FFmpeg, CUDA or Vulkan library.
# VAAPI is left out, since FFmpeg can only link libva, not load it.
#
# Usage: build-ffmpeg.sh <rust-target> <prefix>
set -eu

target=$1
mkdir -p "$2"
prefix=$(cd "$2" && pwd)

ffmpeg_version=9.1
ffmpeg_sha256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
nvcodec_version=n13.1.15.0
nvcodec_sha256=2255bc74d038b95aa4be30f5f66322c2176acbdb90ada1851db6993536fbeaf7
vulkan_version=v1.4.369
vulkan_sha256=a63c6efc6f611e46aa83d65947398d548a718d3a32075e7b2238a930b3a42ced

case "$target" in
x86_64-unknown-linux-gnu) arch=x86_64 ;;
aarch64-unknown-linux-gnu) arch=aarch64 ;;
*)
    echo "build-ffmpeg.sh: no FFmpeg build for $target" >&2
    exit 1
    ;;
esac

# A finished prefix records what it was built from, so a rebuild with the same inputs is skipped.
inputs="$target ffmpeg-$ffmpeg_version $nvcodec_version $vulkan_version"
if [ "$(cat "$prefix/built-from" 2>/dev/null)" = "$inputs" ]; then
    exit 0
fi

work="$prefix.build"
rm -rf "$work" "$prefix"
mkdir -p "$work/bin" "$work/deps/include" "$prefix"

fetch() {
    curl -sSfL --retry 5 -o "$work/$2" "$1"
    echo "$3  $work/$2" | sha256sum -c --quiet
    tar -xf "$work/$2" -C "$work"
}
fetch "https://ffmpeg.org/releases/ffmpeg-$ffmpeg_version.tar.xz" ffmpeg.tar.xz "$ffmpeg_sha256"
fetch "https://github.com/FFmpeg/nv-codec-headers/archive/refs/tags/$nvcodec_version.tar.gz" \
    nvcodec.tar.gz "$nvcodec_sha256"
fetch "https://github.com/KhronosGroup/Vulkan-Headers/archive/refs/tags/$vulkan_version.tar.gz" \
    vulkan.tar.gz "$vulkan_sha256"

make -C "$work/nv-codec-headers-$nvcodec_version" PREFIX="$work/deps" install
cp -R "$work/Vulkan-Headers-${vulkan_version#v}/include/." "$work/deps/include/"

# zig compiles for the same target and glibc as cargo-zigbuild, which links the result.
for tool in cc ar ranlib; do
    case "$tool" in
    cc) command="zig cc -target $arch-linux-gnu" ;;
    *) command="zig $tool" ;;
    esac
    printf '#!/bin/sh\nexec %s "$@"\n' "$command" >"$work/bin/$tool"
    chmod +x "$work/bin/$tool"
done

cd "$work/ffmpeg-$ffmpeg_version"
PKG_CONFIG_PATH="$work/deps/lib/pkgconfig" ./configure \
    --prefix="$prefix" \
    --enable-cross-compile --arch="$arch" --target-os=linux \
    --cc="$work/bin/cc" --ar="$work/bin/ar" --ranlib="$work/bin/ranlib" \
    --extra-cflags="-I$work/deps/include" \
    --enable-static --disable-shared --enable-pic \
    --disable-autodetect --disable-everything --disable-programs --disable-doc \
    --disable-avdevice --disable-avformat --disable-avfilter --disable-swscale \
    --disable-swresample --disable-network --disable-x86asm \
    --enable-decoder=h264,hevc --enable-parser=h264,hevc \
    --enable-ffnvcodec --enable-nvdec --enable-hwaccel=h264_nvdec,hevc_nvdec \
    --enable-vulkan --enable-hwaccel=h264_vulkan,hevc_vulkan
# zig's glibc still exports sysctl, which glibc 2.32 removed with its header, so configure finds
# the function but the build cannot include the header.
sed -i 's/^#define HAVE_SYSCTL 1$/#define HAVE_SYSCTL 0/' config.h
make -j"$(nproc)"
make install

rm -rf "$work"
echo "$inputs" >"$prefix/built-from"
