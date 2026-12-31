# shellcheck shell=sh disable=SC2034
# Xorg with a plain window manager.
type=x11
# The sound server, which starts with the first program that uses it.
export SOUND=pulseaudio
export DISPLAY=:0

# Says which window has the focus, as the X server has it.
focus() {
    python3 -c '
from ctypes import *
x = CDLL("libX11.so.6")
x.XOpenDisplay.restype = c_void_p
display = c_void_p(x.XOpenDisplay(None) or exit(1))
window, revert = c_ulong(), c_int()
x.XGetInputFocus(display, byref(window), byref(revert))
print(hex(window.value))'
}

desktop() {
    (
        # xfwm4 takes the focus itself when it is ready. It gives it to a new window as of the last event that
        # it got, and the X server refuses that if it was before. The property is one more event.
        until window=$(focus) && xprop -root _NET_SUPPORTING_WM_CHECK | grep "$window\$"; do sleep 0.1; done
        xprop -root -format E2E 8s -set E2E ready
        arrange 1 --off || exit
        exec /opt/e2e/programs.sh
    ) &
    echo on | sudo tee /sys/class/drm/card*-Virtual-2/status
    # No screen saver, and no second press of a key that a busy computer releases late.
    exec xinit /usr/bin/xfwm4 --compositor=off -- /usr/bin/Xorg :0 vt1 -keeptty -s 0 -dpms -r
}

# Has the X server arrange its monitors, of which there are `$1`, the second one by these options of xrandr.
arrange() {
    count=$1
    shift
    timeout 60 xrandr --output Virtual-1 --primary --mode 1280x720 --output Virtual-2 "$@" >&2 || {
        echo "xrandr refuses: $*"
        return 3
    }
    monitors=$(timeout 60 xrandr --listactivemonitors)
    case $monitors in
    "Monitors: $count"*) ;;
    *)
        echo "Xorg has not $count monitors but $(echo "$monitors" | tr "\n" " ")"
        return 3
        ;;
    esac
}

session() {
    /opt/e2e/session Virtual-1 && return
    code=$?
    # For a session whose scene had no focus.
    echo "the focus is on $(focus) of these windows:" >&2
    xwininfo -root -tree >&2
    return $code
}

check() {
    session || return
    # OS Services shows the primary monitor, also beside a second one.
    # That one is on the right, as the scene's window stays where it is when its monitor moves.
    arrange 2 --mode 1024x768 --right-of Virtual-1 || return
    session
}
