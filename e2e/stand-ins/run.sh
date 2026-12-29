#!/usr/bin/env bash
# `run.sh moonlight|airplay|google-cast|tailnet` tries the programs against one stand-in.
# The last line says `passed` or `failed`, and the exit code is 0 only for the first.
set -euo pipefail
cd "$(dirname "$0")/../.."

case "$*" in
    moonlight | airplay | google-cast | tailnet) name=$1 ;;
    *) echo "name one of moonlight, airplay, google-cast and tailnet, not '$*'" >&2 && exit 2 ;;
esac

compose() {
    docker compose --file "e2e/stand-ins/$name.yaml" "$@"
}

# From the first container on, `finish` takes the place of this.
trap 'echo failed' EXIT

if [ "$name" = google-cast ] && [ ! -x target/stand-ins/cast-receiver/usr/local/bin/cast_receiver ]; then
    echo "build the receiver first with 'task stand-in:cast-receiver'" >&2
    exit 1
fi

# UxPlay insists on FairPlay, which no release has (ADR 24).
[ "$name" != airplay ] || fairplay=(--features jetkvm-desktop-cast/fairplay)
cargo build --package jetkvm-desktop --package jetkvm-desktop-cast --package jetkvm-desktop-device \
    --bins --example clip "${fairplay[@]}"
compose build

mkdir -p target/stand-ins
evidence=$(mktemp --directory "target/stand-ins/$name-$(date +%Y%m%d-%H%M%S)-XXX")
verdict=failed

finish() {
    trap '' INT TERM
    compose logs --no-color > "$evidence/others.log" || echo "what the other computers said is not complete"
    compose cp --all trial:/evidence/. "$evidence" || echo "the picture and the log of the program are missing"
    # Docker takes Ctrl-C itself, which does not reach it in a session of its own.
    setsid --wait docker compose --file "e2e/stand-ins/$name.yaml" down --volumes --remove-orphans ||
        verdict="failed: its containers are still there"
    echo "the evidence is in $evidence"
    echo "$verdict"
    [ "$verdict" = passed ] || exit 1
}

interrupt() {
    trap '' INT TERM
    # Compose can still be starting containers until `timeout` has stopped it.
    local trial=${!-}
    if [ "$trial" ]; then
        kill "$trial"
        wait "$trial" || true
    fi
    exit 1
}
trap finish EXIT
trap interrupt INT TERM

# The limit is longer than everything takes, also on a busy computer.
# Ctrl-C ends the `wait`, while Bash would wait for a command in front to end by itself.
timeout --kill-after=10 900 docker compose --file "e2e/stand-ins/$name.yaml" \
    run --no-tty --interactive=false trial &
wait "$!"
verdict=passed
