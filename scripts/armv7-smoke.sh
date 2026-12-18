#!/usr/bin/env bash
# Start an armv7 unarrd under qemu-arm with the four personalities on a
# copy of the fixtures, require `/ping` OK from each, then stop it. The
# proof, on every pull request, that the 32-bit ARM build runs: the image
# jobs, which build it for the release, only run after a merge.
#
#   scripts/armv7-smoke.sh <armv7 unarrd>
#
# ARMV7_SMOKE_TIMEOUT: seconds to wait for the four (default 300; a debug
# build under emulation imports the fixtures in a minute or so).
set -euo pipefail

bin="$(realpath "${1:?usage: $0 <armv7 unarrd>}")"
REPO="$(cd "$(dirname "$0")/.." && pwd)"
TIMEOUT="${ARMV7_SMOKE_TIMEOUT:-300}"
APPS="sonarr radarr prowlarr lidarr"
declare -A PORT=([sonarr]=8989 [radarr]=7878 [prowlarr]=9696 [lidarr]=8686)

file "$bin" | grep -q 'ELF 32-bit LSB .*ARM, EABI5' || { file "$bin"; echo "not an armv7 binary: $bin" >&2; exit 1; }
command -v qemu-arm >/dev/null || { echo "qemu-arm is not installed (apt-get install qemu-user)" >&2; exit 1; }

data="$(mktemp -d)"
pid=
stop() {
    if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
        kill -TERM "$pid"
        for _ in $(seq 60); do kill -0 "$pid" 2>/dev/null || break; sleep 1; done
        kill -KILL "$pid" 2>/dev/null || true
    fi
    rm -rf "$data"
}
trap stop EXIT
for app in $APPS; do
    mkdir -p "$data/$app"
    cp "$REPO/tests/fixtures/$app/config.xml" "$REPO/tests/fixtures/$app/$app.db" "$data/$app/"
done

qemu-arm "$bin" --data "$data" --personalities "${APPS// /,}" --bind 127.0.0.1 >"$data/unarrd.log" 2>&1 &
pid=$!
start=$SECONDS
declare -A ok=()
while [ ${#ok[@]} -lt 4 ]; do
    if ! kill -0 "$pid" 2>/dev/null; then
        tail -50 "$data/unarrd.log"
        echo "unarrd (armv7) exited before every personality answered" >&2
        exit 1
    fi
    if [ $((SECONDS - start)) -ge "$TIMEOUT" ]; then
        tail -50 "$data/unarrd.log"
        echo "no /ping OK within ${TIMEOUT}s from: $(for a in $APPS; do [ -n "${ok[$a]:-}" ] || printf '%s ' "$a"; done)" >&2
        exit 1
    fi
    for app in $APPS; do
        [ -n "${ok[$app]:-}" ] && continue
        if curl -fsS -m 5 "http://127.0.0.1:${PORT[$app]}/ping" 2>/dev/null | grep -q '"OK"'; then
            ok[$app]=1
            echo "$app: /ping OK after $((SECONDS - start))s"
        fi
    done
    sleep 1
done
# As the musl step: a jemalloc setting it does not take is only a line on stderr.
if grep -q '<jemalloc>' "$data/unarrd.log"; then
    grep '<jemalloc>' "$data/unarrd.log"
    exit 1
fi
