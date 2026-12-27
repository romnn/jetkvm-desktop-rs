# shellcheck shell=sh disable=SC2034
# GNOME on Wayland, drawn by the processor.
packages='gnome-shell xwayland'
type=wayland

desktop() {
    # Neither the overview nor the welcome of a first start.
    echo '{"parentMode": "user", "hasOverview": false, "showWelcomeDialog": false}' |
        sudo tee /usr/share/gnome-shell/modes/e2e.json
    # A key held for longer than expected, as on a busy computer, must not count as pressed again.
    gsettings set org.gnome.desktop.peripherals.keyboard repeat false
    export WAYLAND_DISPLAY=wayland-0
    (until [ -S "$XDG_RUNTIME_DIR/wayland-0" ]; do sleep 0.1; done; /opt/e2e/programs.sh) &
    exec gnome-shell --wayland --mode=e2e
}

check() {
    /opt/e2e/session Virtual-1
}
