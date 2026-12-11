#!/usr/bin/env bash
set -euo pipefail

# Builds kylver, kylver-shell, and kylverctl, then launches an isolated nested kylver development
# compositor window (with out-of-process GPU-free kylver-shell) and spawns a terminal inside it.
# Usage: ./scripts/kylver-dev.sh [extra kylver args...]
# Override build profile via KYLVER_PROFILE=debug|release (default: debug).
# Override terminal via KYLVER_DEV_TERMINAL (e.g. KYLVER_DEV_TERMINAL=ghostty).
# Override control socket via KYLVER_DEV_SOCKET.

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "${script_dir}/.." && pwd)"
target_dir="${CARGO_TARGET_DIR:-${repo_root}/target}"
profile="${KYLVER_PROFILE:-debug}"

declare -a cargo_profile_args=()
case "$profile" in
  debug)
    bin_dir="${target_dir}/debug"
    ;;
  release)
    bin_dir="${target_dir}/release"
    cargo_profile_args+=(--release)
    ;;
  *)
    echo "Unsupported KYLVER_PROFILE='${profile}' (expected 'debug' or 'release')" >&2
    exit 1
    ;;
esac

width="${KYLVER_DEV_WIDTH:-1440}"
height="${KYLVER_DEV_HEIGHT:-900}"
control_sock="${KYLVER_DEV_SOCKET:-${XDG_RUNTIME_DIR:-/tmp}/kylver-dev-$$.sock}"

has_control_socket_arg=false
for arg in "$@"; do
  if [[ "$arg" == "--control-socket" || "$arg" == --control-socket=* ]]; then
    has_control_socket_arg=true
    break
  fi
done

echo "==> Building kylver, kylver-shell, kylver-settings, and kylverctl (${profile})"
cargo build --manifest-path "${repo_root}/Cargo.toml" "${cargo_profile_args[@]}" -p kylver -p kylver-shell -p kylver-settings -p kylverctl

kylver_bin="${bin_dir}/kylver"
shell_bin="${bin_dir}/kylver-shell"
settings_bin="${bin_dir}/kylver-settings"
ctl_bin="${bin_dir}/kylverctl"

export KYLVER_SHELL_BIN="${shell_bin}"
export KYLVER_SETTINGS_BIN="${settings_bin}"
export KYLVER_EXTENSIONS_DIR="${KYLVER_EXTENSIONS_DIR:-${repo_root}/extensions}"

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

declare -a extra_args=()
if [[ "$has_control_socket_arg" == false ]]; then
  extra_args+=(--control-socket "$control_sock")
fi

echo "==> Starting nested kylver dev compositor (${width}x${height})"
echo "    Shell binary: ${shell_bin} (out-of-process GPU-free kylver_shell_v1)"
if [[ ${#term_cmd[@]} -gt 0 ]]; then
  echo "    Auto-spawning: ${term_cmd[*]}"
fi
if [[ "$has_control_socket_arg" == false ]]; then
  echo "    Control CLI: ${ctl_bin} --socket ${control_sock} status"
  echo "                 ${ctl_bin} --socket ${control_sock} launcher toggle"
  echo "                 ${ctl_bin} --socket ${control_sock} settings [page]"
  echo "                 ${ctl_bin} --socket ${control_sock} bar toggle"
  echo "                 ${ctl_bin} --socket ${control_sock} layout cycle"
else
  echo "    Control CLI: ${ctl_bin} --socket <your-socket> status"
fi
echo "    Plugins: layouts/master/layout.luau & workflows/keybinds/keybinds.luau (live hot-reload!)"
echo "    Shortcuts (Mod = Alt): Mod+Space (launcher) | Mod+, (settings) | Mod+Return (terminal) | Mod+W (close) | Mod+1..5 (workspaces) | Mod+Arrows / Mod+Shift+HJKL (resize) | Mod+LeftDrag (move/swap) | Mod+RightDrag (resize) | Mod+F (float) | Mod+Shift+E (quit)"

if [[ ${#term_cmd[@]} -gt 0 ]]; then
  exec "${kylver_bin}" \
    --backend nested \
    --width "$width" \
    --height "$height" \
    "${extra_args[@]}" \
    "$@" -- "${term_cmd[@]}"
else
  exec "${kylver_bin}" \
    --backend nested \
    --width "$width" \
    --height "$height" \
    "${extra_args[@]}" \
    "$@"
fi
