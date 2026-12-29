# The computers of the stand-ins, each a target of its own.
# The programs of this repository come in when a stand-in starts.
FROM ubuntu:26.04@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd AS base
ENV DEBIAN_FRONTEND=noninteractive DISPLAY=:0
# Ubuntu's packages as of one day come only over HTTPS, for which its image has no certificates.
COPY --from=tailscale/tailscale:v1.106.6@sha256:b6f00ab1c0a8423591e587847c58ac21f64c043fc644a161a7f85791dbd94f45 \
    /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/
RUN echo 'APT::Snapshot "20261220T000000Z"; Acquire::https::CAInfo "/etc/ssl/certs/ca-certificates.crt";' \
        > /etc/apt/apt.conf.d/50snapshot \
    && apt-get -qq --error-on=any update \
    && apt-get -qq install --no-install-recommends ffmpeg iproute2 xvfb
# The clip shows three pictures of eight by two cells, a second each: the numbers 1B, 2D and 4E in bits, with a
# white cell for a one, and below them the opposite.
# As `jetkvm-desktop-device` and the `clip` example want it, it has an access unit delimiter before each picture
# and a keyframe only at the start.
RUN printf 'P4 8 2 \344\033' > 1.pbm && printf 'P4 8 2 \322\055' > 2.pbm && printf 'P4 8 2 \261\116' > 3.pbm \
    && set -- -loglevel error -framerate 1 -i %d.pbm -vf scale=1280:720:flags=neighbor,fps=60,format=yuv420p \
    && ffmpeg "$@" -c:v libx265 -x265-params log-level=error:aud=1:bframes=0:keyint=-1:repeat-headers=1 /clip.h265 \
    && ffmpeg "$@" -c:v libx264 -bf 0 -x264-params aud=1:keyint=-1:scenecut=0:repeat-headers=1 /clip.h264

FROM base AS moonlight
RUN apt-get -qq install --no-install-recommends fontconfig fonts-dejavu-core \
    libegl1 libgl1 libgl1-mesa-dri libopengl0 libxcb-cursor0 libxkbcommon-x11-0
ADD --checksum=sha256:787b0dcbd42ae90620e76fb8d77d7c441ba6473a91c2d7fc3a0fc2466f992437 --chmod=755 \
    https://github.com/moonlight-stream/moonlight-qt/releases/download/v6.2.0/Moonlight-6.2.0-x86_64.AppImage \
    /moonlight.AppImage
RUN /moonlight.AppImage --appimage-extract > /dev/null && ln -s /squashfs-root/AppRun /usr/local/bin/moonlight

FROM base AS airplay
RUN mkdir -p /run/dbus && apt-get -qq install --no-install-recommends avahi-daemon dbus gstreamer1.0-libav \
    gstreamer1.0-plugins-bad gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-x uxplay

# Only `task stand-in:cast-receiver` builds Open Screen, whose sources and tools take about 8 GB.
FROM base AS openscreen
RUN apt-get -qq install --no-install-recommends bzip2 ca-certificates curl file g++ git libavcodec-dev \
    libavformat-dev libavutil-dev libsdl2-dev libswresample-dev libswscale-dev lsb-release pkg-config python3 xz-utils
WORKDIR /build
ENV PATH="/build/depot_tools:${PATH}" DEPOT_TOOLS_UPDATE=0
RUN git clone --quiet --revision=f16280dcfa3b87960a46ddd57f019f0f6a66c683 \
        https://chromium.googlesource.com/chromium/tools/depot_tools.git \
    && ensure_bootstrap \
    && gclient config --name openscreen https://chromium.googlesource.com/openscreen \
    && gclient sync --no-history --shallow --revision dd93959109fdb354d6dc247a5a3fe988344c5fb6
WORKDIR /build/openscreen
# Without both libraries the receiver accepts a stream but never draws a picture.
RUN buildtools/linux64/gn gen out --args='is_debug=false symbol_level=0 use_sysroot=false \
        treat_warnings_as_errors=false have_ffmpeg=true have_libsdl2=true \
        ffmpeg_include_dirs=["/usr/include/x86_64-linux-gnu"] ffmpeg_lib_dirs=["/usr/lib/x86_64-linux-gnu"] \
        libsdl2_include_dirs=["/usr/include", "/usr/include/SDL2"]' \
    && python3 tools/licenses/licenses.py license_file --format notice --gn-out-dir out \
        --gn-target //cast/standalone_receiver:cast_receiver \
        --extra-third-party-dirs '["third_party/boringssl/src/third_party/fiat"]' NOTICE \
    && third_party/ninja/ninja -C out -j 7 cast_receiver

FROM scratch AS cast-receiver
COPY --from=openscreen /build/openscreen/out/cast_receiver /usr/local/bin/
COPY --from=openscreen /build/openscreen/NOTICE /usr/share/doc/cast_receiver/

FROM base AS google-cast
RUN mkdir -p /run/dbus && apt-get -qq install --no-install-recommends avahi-daemon avahi-utils dbus libsdl2-2.0-0
COPY --from=receiver /usr/ /usr/

# What the viewer takes from the computer it runs on.
FROM base AS viewer
RUN apt-get -qq install --no-install-recommends libx11-xcb1 libxcursor1 libxi6 libxkbcommon-x11-0 libxrandr2 \
    mesa-vulkan-drivers

FROM viewer AS tailnet
RUN apt-get -qq install --no-install-recommends iptables
COPY --from=headscale/headscale:0.29.9@sha256:283bc78297214ae91da36c90ac0ee71c81a98afc2d47e0f4bd1eecde049ae1c8 \
    /ko-app/headscale /usr/local/bin/
COPY --from=tailscale/tailscale:v1.106.6@sha256:b6f00ab1c0a8423591e587847c58ac21f64c043fc644a161a7f85791dbd94f45 \
    /usr/local/bin/tailscale /usr/local/bin/tailscaled /usr/local/bin/
