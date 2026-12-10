#!/usr/bin/env bash
set -euo pipefail

# Launches an isolated nested kylver development compositor window and spawns a terminal inside it.
# Usage: ./scripts/kylver-dev.sh [extra cargo/kylver args...]

width="${KYLVER_DEV_WIDTH:-1440}"
height="${KYLVER_DEV_HEIGHT:-900}"

terminal="${TERMINAL:-}"
if [[ -z "$terminal" ]]; then
  for candidate in foot ghostty kitty alacritty; do
    if command -v "$candidate" >/dev/null 2>&1; then
      terminal="$candidate"
      break
    fi
  done
fi

echo "==> Starting nested kylver dev compositor (${width}x${height})"
echo "    Shortcuts: Alt+Return (terminal) | Alt+Tab (focus) | Alt+Q (close) | Alt+Shift+E (quit)"

if [[ -n "$terminal" ]]; then
  exec cargo run -p kylver -- \
    --backend nested \
    --width "$width" \
    --height "$height" \
    "$@" -- "$terminal"
else
  exec cargo run -p kylver -- \
    --backend nested \
    --width "$width" \
    --height "$height" \
    "$@"
fi
