#!/bin/sh
# `screen.sh <area> <pictures> <program>…` runs a program on a screen of its own until that shows these pictures
# of the clip one after the other, such as `123`, in the area, such as `800:450:0:75`.
# `/evidence` then has the picture of the screen, and what the program said.
set -eu
area=$1 pictures=$2
shift 2
mkdir -p /evidence
Xvfb :0 -screen 0 1280x720x24 -nolisten tcp 2> /evidence/screen.log &
grab() { ffmpeg -nostdin -loglevel error -f x11grab -framerate 5 -video_size 1280x720 -i :0 "$@"; }
until grab -frames:v 1 -y /evidence/screen.png 2> /dev/null; do
    kill -0 $! || exit 1
    sleep 0.2
done
"$@" > /evidence/program.log 2>&1 &
echo "ready: the screen waits for the clip"

# The brightness of each cell says which picture it is, and none is another one mirrored or turned.
while grab -t 6 -vf "crop=$area,scale=8:2:flags=area,format=gray" -f rawvideo - > /tmp/cells; do
    grab -frames:v 1 -y /evidence/screen.png
    seen=$(od -An -v -tu1 -w16 /tmp/cells | awk '{ for (i = 1; i <= 16; i++) printf "%d", ($i > 127); print "" }' |
        sed 's/^0001101111100100$/1/; s/^0010110111010010$/2/; s/^0100111010110001$/3/; s/^..*..$/-/' |
        uniq | tr -d '\n')
    case $seen in *"$pictures"*) exit ;; esac
    kill -0 $! || break
done
tail -n 40 /evidence/program.log
exit 1
