# shellcheck shell=sh disable=SC2034
# GNOME on Wayland, drawn by the processor.
type=wayland
# The sound server, which starts with the first program that uses it.
export SOUND=pipewire

desktop() {
    # Neither the overview nor the welcome of a first start.
    echo '{"parentMode": "user", "hasOverview": false, "showWelcomeDialog": false}' |
        sudo tee /usr/share/gnome-shell/modes/e2e.json
    # A key held for longer than expected, as on a busy computer, must not count as pressed again.
    gsettings set org.gnome.desktop.peripherals.keyboard repeat false
    # What GNOME tells its programs, which start without its session here.
    export WAYLAND_DISPLAY=wayland-0
    (
        until [ -S "$XDG_RUNTIME_DIR/wayland-0" ]; do sleep 0.1; done
        XAUTHORITY=$(echo "$XDG_RUNTIME_DIR"/.mutter-Xwaylandauth.*) DISPLAY=:0 /opt/e2e/programs.sh
    ) &
    exec gnome-shell --wayland --mode=e2e
}

check() {
    /opt/e2e/session Virtual-1
}
