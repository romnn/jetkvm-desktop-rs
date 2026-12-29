#!/usr/bin/env bash
# `run.sh moonlight|airplay|tailnet` tries the programs against one stand-in.
# The last line says `passed` or `failed`, and the exit code is 0 only for the first.
set -euo pipefail
cd "$(dirname "$0")/../.."

case "$*" in
    moonlight | airplay | tailnet) name=$1 ;;
    *) echo "name one of moonlight, airplay and tailnet, not '$*'" >&2 && exit 2 ;;
esac

verdict="failed"
# Ctrl-C ends what runs, but not what comes here.
finish() {
    trap '' INT TERM
    if [ "${started-}" ]; then
        compose logs --no-color > "$evidence/others.log" || true
        compose cp --all trial:/evidence/. "$evidence" || true
        compose down --volumes --remove-orphans || verdict="failed: its containers are still there"
        echo "the evidence is in $evidence"
    fi
    echo "$verdict"
    [ "$verdict" = passed ] || exit 1
}
trap finish EXIT
trap 'exit 1' INT TERM

compose() {
    docker compose --file "e2e/stand-ins/$name.yaml" "$@"
}

# UxPlay insists on FairPlay, which no release has (ADR 24).
[ "$name" != airplay ] || fairplay=(--features jetkvm-desktop-cast/fairplay)
cargo build --package jetkvm-desktop --package jetkvm-desktop-cast --package jetkvm-desktop-device \
    --bins --example clip "${fairplay[@]}"
compose build

mkdir -p target/stand-ins
evidence=$(mktemp --directory "target/stand-ins/$name-$(date +%Y%m%d-%H%M%S)-XXX")
started=yes
# Longer than everything takes, also on a busy computer.
timeout --foreground 900 docker compose --file "e2e/stand-ins/$name.yaml" run trial
verdict=passed
