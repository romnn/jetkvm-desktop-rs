#!/bin/sh
# `join.sh <name>` brings this computer into the tailnet under that name.
set -eu
tailscaled --state=mem: --no-logs-no-support 2> /tmp/tailscaled.log &
tailscale up --timeout 60s --login-server http://control:8080 --hostname "$1" \
    --auth-key "$(headscale preauthkeys create --tags tag:stand-in 2> /dev/null)"
