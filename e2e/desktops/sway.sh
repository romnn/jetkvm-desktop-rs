# shellcheck shell=sh disable=SC2034
# sway, as a small desktop on Wayland, and with a second monitor.
packages='sway'
type=wayland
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

check() {
    /opt/e2e/session Virtual-1 || return
    # OS Services shows the first monitor, also beside a second one, on whichever side.
    swaymsg output Virtual-2 enable position 1280 0 >&2 && /opt/e2e/session Virtual-1 || return
    swaymsg output Virtual-2 position 0 0, output Virtual-1 position 1024 0 >&2 &&
        /opt/e2e/session Virtual-1 || return
    swaymsg output Virtual-1 disable >&2 && /opt/e2e/session Virtual-2
}
