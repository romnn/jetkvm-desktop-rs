# shellcheck shell=sh disable=SC2034
# sway, as a small desktop on Wayland, and with a second monitor.
type=wayland
# The sound server, which starts with the first program that uses it.
export SOUND=pipewire
# The viewer has no picture of a monitor that sleeps, as `fall_asleep` has it.
export SLEEPS=true
export SWAYSOCK=/tmp/sway.sock

desktop() {
    # The scene's window and nothing that could cover it or take its focus.
    # A key held for longer than expected, as on a busy computer, must not count as pressed again.
    cat > /tmp/sway.conf <<'CONFIG'
xwayland disable
input type:keyboard {
    xkb_layout us
    repeat_rate 0
}
output Virtual-2 mode 1024x768 disable
exec /opt/e2e/programs.sh
CONFIG
    echo on | sudo tee /sys/class/drm/card*-Virtual-2/status
    # OS Services brings the first input device.
    export WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1
    exec sway --config /tmp/sway.conf
}

# Has sway arrange its monitors by the command `$1`, after which they have to be as `$2` says.
arrange() {
    # OS Services has a keyboard and mouse for each viewer, and a session must not take those of the last
    # one for its own.
    timeout 60 sh -c 'while swaymsg --raw --type get_inputs | grep -q identifier; do sleep 0.1; done' || {
        echo "sway keeps the keyboard and mouse of the last viewer"
        return 3
    }
    swaymsg "$1" >&2 || {
        echo "sway refuses: $1"
        return 3
    }
    monitors=$(swaymsg --raw --type get_outputs | python3 -c '
import json, sys
place = "{name} {rect[width]}x{rect[height]}+{rect[x]}+{rect[y]}".format
print(*sorted(place(**output) for output in json.load(sys.stdin) if output["active"]))')
    [ "$monitors" = "$2" ] || {
        echo "sway has the monitors $monitors, not $2"
        return 3
    }
}

# Has the monitor sleep after two seconds without input, and wake with the next, as people have sway do it.
fall_asleep() {
    swaymsg "exec swayidle timeout 2 'swaymsg \"output * power off\"' resume 'swaymsg \"output * power on\"'"
}

check() {
    arrange 'output Virtual-2 disable' 'Virtual-1 1280x720+0+0' || return
    /opt/e2e/session Virtual-1 || return
    # OS Services shows the first monitor, also beside a second one, on whichever side.
    arrange 'output Virtual-1 position 0 0, output Virtual-2 enable position 1280 0' \
        'Virtual-1 1280x720+0+0 Virtual-2 1024x768+1280+0' || return
    /opt/e2e/session Virtual-1 || return
    arrange 'output Virtual-2 position 0 0, output Virtual-1 position 1024 0' \
        'Virtual-1 1280x720+1024+0 Virtual-2 1024x768+0+0' || return
    /opt/e2e/session Virtual-1 || return
    arrange 'output Virtual-1 disable' 'Virtual-2 1024x768+0+0' || return
    /opt/e2e/session Virtual-2
}
