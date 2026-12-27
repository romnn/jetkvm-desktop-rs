# shellcheck shell=sh disable=SC2034
# Xorg with a plain window manager.
packages='xfwm4 xinit xserver-xorg-core'
type=x11

desktop() {
    # No screen saver, and no second press of a key that a busy computer releases late.
    exec xinit /bin/sh -c '/opt/e2e/programs.sh & exec xfwm4 --compositor=off' \
        -- /usr/bin/Xorg :0 vt1 -keeptty -s 0 -dpms -r
}

check() {
    /opt/e2e/session Virtual-1
}
