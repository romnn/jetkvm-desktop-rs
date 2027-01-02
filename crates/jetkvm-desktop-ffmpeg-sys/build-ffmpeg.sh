#!/bin/sh
# Builds the static FFmpeg that every Linux and Windows build links into a new prefix; the crate's
# `build.rs` runs it once for each version of this recipe, target and C compiler.
#
# It holds only `libavcodec` and `libavutil` with the H.264 and H.265 decoders, their x86 and ARM
# SIMD, and the hardware decoders of the target's system: Vulkan video, on Linux also NVDEC and
# VAAPI, and on Windows D3D11VA.
# None of them adds a library the binary needs to start: FFmpeg loads the CUDA driver, the Vulkan
# loader and Direct3D 11 when it runs, and its calls into libva go through stubs that find libva's
# functions only once `jetkvm-desktop-video` has loaded the system's libva.
# The prefix also holds the headers that the bindings need, and the FFmpeg source it was built
# from, for the release to attach.
#
# It needs make and curl, for Linux also pkg-config and python3, which runs the stub generator,
# and the commands that CC, AR and RANLIB give for the target, and HOST_CC for the machine it runs
# on, each a program with its arguments.
#
# For `calibration`, it also opens the files that phones, cameras, screen recorders and video calls make, and decodes
# their pictures and sound, old ones included, with `libavformat`, `libswscale` and `libswresample`.
#
# A Mac decodes its stream without FFmpeg, so it has only the `calibration` one, without any hardware decoder.
#
# Usage: build-ffmpeg.sh <linux | windows | macos> <x86_64 | aarch64> <new prefix> <streams | calibration>
set -eu

os=$1
arch=$2
prefix=$3
reads=$4

ffmpeg_version=9.1
ffmpeg_sha256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
nvcodec_version=n13.1.15.0
nvcodec_sha256=2255bc74d038b95aa4be30f5f66322c2176acbdb90ada1851db6993536fbeaf7
# 1.4.370 dropped a macro that FFmpeg 9.1 uses.
vulkan_headers_version=1.4.369
vulkan_headers_sha256=a63c6efc6f611e46aa83d65947398d548a718d3a32075e7b2238a930b3a42ced
nasm_version=2.16.03
nasm_sha256=1412a1c760bbd05db026b6c0d1657affd6631cd0a63cddb6f73cc6d4aa616148
# The first libva.so.2, whose headers declare VA-API 1.0.0.
libva_version=2.0.0
libva_api_version=1.0.0
libva_sha256=dce5e21ffe6083a230814493e806f9e622d11570d633d48ca2f6bd103f6afe3e
# FFmpeg decodes AV1 only in hardware by itself.
dav1d_version=1.6.0
dav1d_sha256=bf6e056c1260cd0de03bacc41a49c738809750c7c3544ec2629070dc512562b7
implib_commit=a3e167cf978a5b8a38ec0f710d8c4331e8dcdd9a
implib_sha256=c4fdcae8a6a7db45eb636e5b862be3da914e666d66a803944aedbeeefe0c70aa

case "$os-$arch" in
linux-x86_64 | linux-aarch64 | windows-x86_64 | windows-aarch64 | macos-x86_64 | macos-aarch64) ;;
*)
    echo "build-ffmpeg.sh: builds for Linux, Windows or macOS on x86_64 or aarch64, not $os on $arch" >&2
    exit 1
    ;;
esac

# Each run builds in a work directory of its own, removed when the run ends, and the prefix
# appears only once complete, so builds of the same prefix that run at once never see each other's
# halves.
mkdir -p "$(dirname "$prefix")"
prefix=$(cd "$(dirname "$prefix")" && pwd)/$(basename "$prefix")
work=$(mktemp -d "$prefix.build.XXXXXX")
trap 'rm -rf "$work"' EXIT

fetch() {
    # Without --retry-all-errors, curl gives up when the server resets the connection.
    curl -sSfL --retry 5 --retry-all-errors -o "$work/$2" "$1"
    # Every Mac has the first, and the `sha256sum` of a newer one takes other options than that of Linux and MSYS2.
    if command -v shasum >/dev/null; then
        echo "$3  $work/$2" | shasum -a 256 -c --quiet
    else
        echo "$3  $work/$2" | sha256sum -c --quiet
    fi
    tar -xf "$work/$2" -C "$work"
}
fetch "https://ffmpeg.org/releases/ffmpeg-$ffmpeg_version.tar.xz" \
    "ffmpeg-$ffmpeg_version.tar.xz" "$ffmpeg_sha256"

# NASM assembles the x86 SIMD; it runs on the build machine, so it is built for that.
x86asm=
if [ "$arch" = x86_64 ]; then
    fetch "https://www.nasm.us/pub/nasm/releasebuilds/$nasm_version/nasm-$nasm_version.tar.xz" \
        nasm.tar.xz "$nasm_sha256"
    # NASM's own build stamps the date, which clang's warnings forbid.
    # Its default target builds the programs with the suffix the build machine gives them.
    (cd "$work/nasm-$nasm_version" &&
        CC="$HOST_CC" CFLAGS="-O2 -Wno-date-time" ./configure >/dev/null && make >/dev/null)
    x86asm="--x86asmexe=$work/nasm-$nasm_version/nasm"
fi

# FFmpeg decodes with Vulkan video through these headers, and `build.rs` generates the bindings
# with them beside FFmpeg's.
vulkan_headers=https://github.com/KhronosGroup/Vulkan-Headers/archive/refs/tags
fetch "$vulkan_headers/v$vulkan_headers_version.tar.gz" vulkan-headers.tar.gz \
    "$vulkan_headers_sha256"
deps="$work/deps"
mkdir -p "$deps/include" "$work/prefix/lib" "$work/prefix/include"
cp -R "$work/Vulkan-Headers-$vulkan_headers_version/include/." "$deps/include/"
cp -R "$deps/include/vulkan" "$deps/include/vk_video" "$work/prefix/include/"

vulkan="CONFIG_H264_VULKAN_HWACCEL CONFIG_HEVC_VULKAN_HWACCEL"

# The other hardware decoders of the target's system, with what configure needs to find them.
if [ "$os" = linux ]; then
    mkdir -p "$deps/include/va" "$deps/lib/pkgconfig"
    fetch "https://github.com/FFmpeg/nv-codec-headers/archive/refs/tags/$nvcodec_version.tar.gz" \
        nvcodec.tar.gz "$nvcodec_sha256"
    fetch "https://github.com/intel/libva/archive/refs/tags/$libva_version.tar.gz" \
        libva.tar.gz "$libva_sha256"
    fetch "https://github.com/yugr/Implib.so/archive/$implib_commit.tar.gz" \
        implib.tar.gz "$implib_sha256"
    make -C "$work/nv-codec-headers-$nvcodec_version" PREFIX="$deps" install

    # libva has to be the system's, the one its drivers were built for, so FFmpeg is built
    # against libva's headers and links stubs in place of the library.
    # Implib.so generates the stubs: with --no-dlopen, each looks its function up with dlsym in
    # the libraries already loaded, the first time it is called, and aborts if it is missing.
    # FFmpeg calls them only on a device `jetkvm-desktop-video` opened after loading libva and
    # libva-drm.
    # The headers are the oldest libva.so.2's, so FFmpeg can call only functions that every
    # libva.so.2 has: a call to a newer one is either gated on the headers' version or fails to
    # compile.
    libva="$work/libva-$libva_version"
    cp "$libva"/va/*.h "$libva/va/drm/va_drm.h" "$deps/include/va/"
    major=${libva_api_version%%.*}
    minor=${libva_api_version#*.}
    minor=${minor%.*}
    micro=${libva_api_version##*.}
    sed -e "s/@VA_API_MAJOR_VERSION@/$major/" -e "s/@VA_API_MINOR_VERSION@/$minor/" \
        -e "s/@VA_API_MICRO_VERSION@/$micro/" -e "s/@VA_API_VERSION@/$libva_api_version/" \
        "$libva/va/va_version.h.in" >"$deps/include/va/va_version.h"
    # Every libva and libva-drm function FFmpeg's H.264 and H.265 decoding references; a missing
    # one fails the final link.
    cat >"$work/va.def" <<'EOF'
LIBRARY libva.so.2
EXPORTS
    vaBeginPicture
    vaCreateBuffer
    vaCreateConfig
    vaCreateContext
    vaCreateImage
    vaCreateSurfaces
    vaDeriveImage
    vaDestroyBuffer
    vaDestroyConfig
    vaDestroyContext
    vaDestroyImage
    vaDestroySurfaces
    vaEndPicture
    vaErrorStr
    vaGetDisplayDRM
    vaGetImage
    vaInitialize
    vaMapBuffer
    vaMaxNumImageFormats
    vaMaxNumProfiles
    vaPutImage
    vaQueryConfigProfiles
    vaQueryImageFormats
    vaQuerySurfaceAttributes
    vaQueryVendorString
    vaRenderPicture
    vaSetDriverName
    vaSetErrorCallback
    vaSetInfoCallback
    vaSyncSurface
    vaTerminate
    vaUnmapBuffer
EOF
    python3 "$work/Implib.so-$implib_commit/implib-gen.py" --quiet --no-dlopen \
        --target "$arch-linux-gnu" --outdir "$work/stubs" "$work/va.def"
    $CC -O2 -fPIC -c "$work/stubs/va.tramp.S" -o "$work/stubs/va-tramp.o"
    $CC -O2 -fPIC -c "$work/stubs/va.init.c" -o "$work/stubs/va-init.o"
    $AR rcs "$deps/lib/libva.a" "$work/stubs/va-tramp.o" "$work/stubs/va-init.o"
    # configure finds libva and libva-drm through pkg-config and links a test against each.
    export PKG_CONFIG_PATH="$deps/lib/pkgconfig"
    cat >"$deps/lib/pkgconfig/libva.pc" <<EOF
Name: libva
Description: stubs for libva's functions
Version: $libva_api_version
Cflags: -I$deps/include
Libs: -L$deps/lib -lva -ldl
EOF
    cat >"$deps/lib/pkgconfig/libva-drm.pc" <<EOF
Name: libva-drm
Description: stubs for libva-drm's functions
Version: $libva_api_version
Requires: libva
EOF

    # `build.rs` links the stubs after libavcodec and libavutil.
    cp "$deps/lib/libva.a" "$work/prefix/lib/libva_stubs.a"

    system="--target-os=linux --enable-vulkan --enable-pic --enable-pthreads --enable-ffnvcodec --enable-nvdec
        --enable-vaapi"
    hwaccels=h264_vulkan,hevc_vulkan,h264_nvdec,hevc_nvdec,h264_vaapi,hevc_vaapi
    required="CONFIG_H264_NVDEC_HWACCEL CONFIG_HEVC_NVDEC_HWACCEL CONFIG_H264_VAAPI_HWACCEL
        CONFIG_HEVC_VAAPI_HWACCEL HAVE_VAAPI_DRM $vulkan"
elif [ "$os" = macos ]; then
    system="--target-os=darwin --enable-pic --enable-pthreads"
    hwaccels=
    required=HAVE_PTHREADS
else
    # FFmpeg loads d3d11.dll and dxgi.dll when it opens a device; the headers it decodes with
    # come with the compiler's MinGW.
    # The `d3d11va2` decoders, which run on a device as the decoder opens them, are built in the
    # objects of the older `d3d11va` ones, so both are enabled.
    system="--target-os=mingw32 --enable-vulkan --enable-w32threads --enable-d3d11va"
    hwaccels=h264_vulkan,hevc_vulkan,h264_d3d11va,h264_d3d11va2,hevc_d3d11va,hevc_d3d11va2
    required="CONFIG_H264_D3D11VA_HWACCEL CONFIG_H264_D3D11VA2_HWACCEL
        CONFIG_HEVC_D3D11VA_HWACCEL CONFIG_HEVC_D3D11VA2_HWACCEL HAVE_W32THREADS $vulkan"
fi

case "$reads" in
streams)
    formats="--disable-avformat --disable-swscale --disable-swresample --enable-decoder=h264,hevc"
    ;;
calibration)
    # By who makes them: phones, then screen recorders and video calls, then cameras, then old computers.
    video=h264,hevc,h263,mpeg4,apv,prores,vp8,vp9,vvc
    video=$video,mjpeg,mpeg1video,mpeg2video,mpegvideo,vc1,dvvideo
    video=$video,msmpeg4v1,msmpeg4v2,msmpeg4v3,wmv1,wmv2,wmv3
    sound=aac,aac_latm,alac,apac,amrnb,amrwb,qcelp,evrc,opus,vorbis,flac
    sound=$sound,mp2,mp3,ac3,eac3,dca,wmav1,wmav2,wmapro,wmavoice
    sound=$sound,pcm_alaw,pcm_mulaw,pcm_u8,pcm_s8,pcm_s16le,pcm_s16be,pcm_s24le,pcm_s24be
    sound=$sound,pcm_s32le,pcm_s32be,pcm_f32le,pcm_f32be,pcm_dvd,pcm_bluray
    sound=$sound,adpcm_ms,adpcm_ima_wav,adpcm_ima_qt
    parsers=h264,hevc,h263,mpeg4video,apv,vp8,vp9,vvc,mjpeg,mpegvideo,vc1,dvaudio
    parsers=$parsers,aac,aac_latm,opus,vorbis,flac,mpegaudio,ac3,dca
    # The ones in the second line are streams alone, by which FFmpeg recognizes what is in an MPEG file.
    files=mov,matroska,avi,mpegts,mpegps,asf,ogg,dv
    files=$files,mpegvideo,m4v,h264,hevc,vvc,aac,mp3,ac3,eac3,dts
    formats="--enable-protocol=file --enable-demuxer=$files
        --enable-libdav1d --enable-decoder=libdav1d,$video,$sound --enable-parser=av1,$parsers"

    fetch "https://downloads.videolan.org/pub/videolan/dav1d/$dav1d_version/dav1d-$dav1d_version.tar.xz" \
        dav1d.tar.xz "$dav1d_sha256"
    # Its own build takes Meson and Ninja, and is mostly about its assembly.
    # A short video plays fast enough without that, and then all it takes is to compile its files, those that are
    # templates once for 8 bits a sample and once for more.
    (
        cd "$work/dav1d-$dav1d_version"
        {
            echo '#define CONFIG_8BPC 1'
            echo '#define CONFIG_16BPC 1'
            if [ "$os" = windows ]; then
                echo '#define _WIN32_WINNT 0x0601'
                echo '#define UNICODE 1'
            else
                echo '#define HAVE_POSIX_MEMALIGN 1'
                echo '#define HAVE_UNISTD_H 1'
            fi
        } >config.h
        echo "#define DAV1D_VERSION \"$dav1d_version\"" >vcs_version.h
        flags="-std=c11 -O2 -fPIC -w -D_GNU_SOURCE -I. -I include -I include/dav1d -I src"
        # `$CC` and `$flags` hold several words each.
        # shellcheck disable=SC2086
        for source in src/*.c; do
            object=$(basename "$source" .c)
            case "$object" in
            *_tmpl)
                $CC $flags -DBITDEPTH=8 -c "$source" -o "${object}_8.o"
                $CC $flags -DBITDEPTH=16 -c "$source" -o "${object}_16.o"
                ;;
            *) $CC $flags -c "$source" -o "$object.o" ;;
            esac
        done
        if [ "$os" = windows ]; then
            # shellcheck disable=SC2086
            $CC $flags -c src/win32/thread.c -o win32_thread.o
        fi
        $AR rcs "$work/prefix/lib/libdav1d.a" ./*.o
        $RANLIB "$work/prefix/lib/libdav1d.a"
        cp -R include/dav1d "$deps/include/"
    )
    mkdir -p "$deps/lib/pkgconfig"
    export PKG_CONFIG_PATH="$deps/lib/pkgconfig"
    # cargo-zigbuild sets it for a Mac, and it would be put in front of the two folders below.
    unset PKG_CONFIG_SYSROOT_DIR
    cat >"$deps/lib/pkgconfig/dav1d.pc" <<EOF
Name: dav1d
Description: AV1 decoder
Version: $dav1d_version
Cflags: -I$deps/include
Libs: -L$work/prefix/lib -ldav1d
EOF
    ;;
*)
    echo "build-ffmpeg.sh: builds for streams or calibration, not $reads" >&2
    exit 1
    ;;
esac

# The target's compiler is the one Cargo uses for its C code, which for a release is
# cargo-zigbuild's zig, so FFmpeg is built for the same C library as the binary.
# `$system` and `$formats` hold several flags, split at whitespace.
cd "$work/ffmpeg-$ffmpeg_version"
if [ "$os" = macos ]; then
    # configure gives the linker `-dynamic`, which Apple's does anyway and zig's does not know.
    # zig's then fails every test that links, and configure finds no library.
    # It also asks nm for what a Mac puts in front of each name, and the nm of Linux may not read a Mac's files.
    sed -e 's/-Wl,-dynamic,/-Wl,/' -e 's/^extern_prefix=.*/extern_prefix=_/' configure >configure.new
    cat configure.new >configure
fi
# shellcheck disable=SC2086
./configure \
    --prefix="$work/prefix" \
    --enable-cross-compile --arch="$arch" $system \
    --extra-cflags="-I$deps/include" \
    --cc="$CC" --ar="$AR" --ranlib="$RANLIB" --host-cc="$HOST_CC" ${x86asm:+"$x86asm"} \
    --enable-static --disable-shared \
    --disable-autodetect --disable-everything --disable-programs --disable-doc \
    --disable-avdevice --disable-avfilter --disable-network $formats \
    ${hwaccels:+--enable-hwaccel="$hwaccels"}
# configure drops a hardware decoder whose dependencies it does not find, and only warns.
for define in $required; do
    if ! grep -q "^#define $define 1$" config.h config_components.h; then
        echo "build-ffmpeg.sh: configure left out $define" >&2
        exit 1
    fi
done
# zig's glibc 2.30 still exports sysctl, which glibc 2.32 removed with its header, so configure
# finds the function but the build cannot include the header.
sed 's/^#define HAVE_SYSCTL 1$/#define HAVE_SYSCTL 0/' config.h >config.h.new
mv config.h.new config.h
make
make install
# FFmpeg's pkg-config files name the work directory and libva; `build.rs` reads the prefix itself.
rm -r "$work/prefix/lib/pkgconfig"

mv "$work/ffmpeg-$ffmpeg_version.tar.xz" "$work/prefix/"
# A run that finished first has published the same prefix already.
# A Mac knows no `-T`, without which `mv` would put this one into the other.
mv -T "$work/prefix" "$prefix" 2>/dev/null || [ -d "$prefix" ] || mv "$work/prefix" "$prefix"
