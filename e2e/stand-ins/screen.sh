#!/bin/sh
# `screen.sh <area> <program>…` runs a program on a screen of its own until that shows the test clip in the
# area, such as `800x450+0+75`.
# `/evidence` then has the picture of the screen, and what the program said.
set -eu
area=$(echo "$1" | tr x+ ::)
shift
mkdir -p /evidence
Xvfb :0 -screen 0 1280x720x24 -nolisten tcp 2> /evidence/screen.log &
until [ -S /tmp/.X11-unix/X0 ]; do sleep 0.1; done
"$@" > /evidence/program.log 2>&1 &
program=$!
echo "ready: waiting for the clip on the screen"

# The clip moves, so no picture of it is like its first one to the last pixel.
# All of them are within 15 dB of it, though, and nothing else that was on such a screen came above 12.
alike='average:\(1[5-9]\|[2-9][0-9]\)'
for _ in $(seq 120); do
    sleep 1
    ffmpeg -nostdin -loglevel error -y -f x11grab -video_size 1280x720 -i :0 -frames:v 1 /evidence/screen.png
    if ffmpeg -nostdin -i /evidence/screen.png -i /clip.h264 -frames:v 1 \
        -lavfi "[0]crop=$area,scale=1280:720,format=yuv420p[screen];[screen][1]psnr" -f null - 2>&1 |
        grep -q "$alike"; then
        echo "passed: the screen shows the clip"
        exit
    fi
    # Once more after the program has ended is enough.
    kill -0 "$program" 2> /dev/null || break
done
tail -n 40 /evidence/program.log
echo "failed: the screen does not show the clip"
exit 1
