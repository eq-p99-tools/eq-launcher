#!/usr/bin/env bash
# Called with a temporary profile and an isolated Xvfb display.
set -euo pipefail
"$1" &
pid=$!
trap 'kill "$pid" 2>/dev/null || true; wait "$pid" || true' EXIT
for _ in {1..80}; do
    kill -0 "$pid" || { echo "Launcher exited before showing a window" >&2; exit 1; }
    if xwininfo -name "$2" 2>/dev/null | grep 'Map State: IsViewable'; then
        sleep 1
        kill -0 "$pid"
        exit 0
    fi
    sleep 0.25
done
echo "No visible '$2' window under Xvfb" >&2
exit 1
