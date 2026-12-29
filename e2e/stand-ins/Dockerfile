# syntax=docker/dockerfile:1
# The computers of the stand-ins, each a target of its own.
# The programs of this repository come in when a stand-in starts.
FROM ubuntu:26.04@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd AS base
ENV DEBIAN_FRONTEND=noninteractive DISPLAY=:0
# Ubuntu's packages as of one day.
RUN apt-get -qq update && apt-get -qq install --no-install-recommends ca-certificates \
    && echo 'APT::Snapshot "20261220T000000Z";' > /etc/apt/apt.conf.d/50snapshot \
    && apt-get -qq --error-on=any update \
    && apt-get -qq install --no-install-recommends ffmpeg iproute2 xvfb
# Ten seconds with an access unit delimiter before each picture and a keyframe only at the start, as
# `jetkvm-desktop-device` and the `clip` example want them.
RUN set -- -loglevel error -f lavfi -i testsrc2=size=1280x720:rate=60:duration=10 -pix_fmt yuv420p \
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
