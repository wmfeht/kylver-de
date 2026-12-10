#!/usr/bin/env bash
set -euo pipefail

# Launches an isolated nested kylver development compositor window and spawns a terminal inside it.
# Usage: ./scripts/kylver-dev.sh [extra kylver args...]
# Override terminal via KYLVER_DEV_TERMINAL (e.g. KYLVER_DEV_TERMINAL=ghostty).

width="${KYLVER_DEV_WIDTH:-1440}"
height="${KYLVER_DEV_HEIGHT:-900}"

declare -a term_cmd=()
if [[ -n "${KYLVER_DEV_TERMINAL:-}" ]]; then
  # shellcheck disable=SC2206
  term_cmd=(${KYLVER_DEV_TERMINAL})
elif command -v foot >/dev/null 2>&1; then
  term_cmd=(foot)
elif command -v ghostty >/dev/null 2>&1; then
  term_cmd=(ghostty --gtk-single-instance=false)
elif command -v kitty >/dev/null 2>&1; then
  term_cmd=(kitty --single-instance=no)
elif command -v alacritty >/dev/null 2>&1; then
  term_cmd=(alacritty)
fi

echo "==> Starting nested kylver dev compositor (${width}x${height})"
if [[ ${#term_cmd[@]} -gt 0 ]]; then
  echo "    Auto-spawning: ${term_cmd[*]}"
fi
echo "    Layout: kylver.master (layouts/master/layout.luau — edits hot-reload live!)"
echo "    Shortcuts: Alt+Return (terminal) | Alt+LeftDrag (move/swap) | Alt+RightDrag (resize) | Alt+F (float) | Alt+Tab (focus) | Alt+Q (close) | Alt+Shift+E (quit)"

if [[ ${#term_cmd[@]} -gt 0 ]]; then
  exec cargo run -p kylver -- \
    --backend nested \
    --width "$width" \
    --height "$height" \
    "$@" -- "${term_cmd[@]}"
else
  exec cargo run -p kylver -- \
    --backend nested \
    --width "$width" \
    --height "$height" \
    "$@"
fi
