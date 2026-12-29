#!/usr/bin/env bash
# SPDX-License-Identifier: MIT

set -euo pipefail

# Builds kylver, kylver-shell, and kylverctl, then launches an isolated nested kylver development
# compositor window (with out-of-process GPU-free kylver-shell) and spawns a terminal inside it.
# Usage: ./scripts/kylver-dev.sh [extra kylver args...]
# Override build profile via KYLVER_PROFILE=debug|release|release-fast (default: debug).
# Override terminal via KYLVER_DEV_TERMINAL or TERMINAL (e.g. KYLVER_DEV_TERMINAL=ghostty).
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
  release-fast)
    bin_dir="${target_dir}/release-fast"
    cargo_profile_args+=(--profile release-fast)
    ;;
  *)
    echo "Unsupported KYLVER_PROFILE='${profile}' (expected 'debug', 'release', or 'release-fast')" >&2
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

has_executable() {
  local name="$1" dir
  [[ -n "${PATH:-}" ]] || return 1
  IFS=: read -r -a _path_dirs <<< "${PATH}"
  for dir in "${_path_dirs[@]}"; do
    [[ -n "$dir" ]] || continue
    if [[ -f "${dir}/${name}" && -x "${dir}/${name}" ]]; then
      return 0
    fi
  done
  return 1
}

# Mirrors kylver_core::parse_exec_argv and configured_terminal's launch_args stripping.
parse_terminal_cmd() {
  local input="$1"
  local -i len=${#input} i=0 has_current=0
  local current="" ch="" next=""
  term_cmd=()

  while (( i < len )); do
    ch="${input:i:1}"
    i+=1
    case "$ch" in
      "'")
        has_current=1
        while (( i < len )); do
          next="${input:i:1}"
          i+=1
          [[ "$next" == "'" ]] && break
          current+="$next"
        done
        ;;
      '"')
        has_current=1
        while (( i < len )); do
          next="${input:i:1}"
          i+=1
          if [[ "$next" == '"' ]]; then
            break
          elif [[ "$next" == '\' ]]; then
            if (( i < len )); then
              local esc="${input:i:1}"
              case "$esc" in
                '"'|'\'|'$'|'`')
                  current+="$esc"
                  i+=1
                  ;;
                *)
                  current+='\'
                  ;;
              esac
            else
              current+='\'
            fi
          else
            current+="$next"
          fi
        done
        ;;
      '\')
        if (( i < len )); then
          has_current=1
          current+="${input:i:1}"
          i+=1
        fi
        ;;
      [[:space:]])
        if (( has_current )); then
          term_cmd+=("$current")
          current=""
          has_current=0
        fi
        ;;
      *)
        has_current=1
        current+="$ch"
        ;;
    esac
  done

  if (( has_current )); then
    term_cmd+=("$current")
  fi

  if (( ${#term_cmd[@]} == 0 )) || [[ -z "${term_cmd[0]//[[:space:]]/}" ]]; then
    term_cmd=()
    return 1
  fi

  if (( ${#term_cmd[@]} > 1 )); then
    local last="${term_cmd[${#term_cmd[@]}-1]}"
    if [[ "$last" == "-e" || "$last" == "--" ]]; then
      unset 'term_cmd[${#term_cmd[@]}-1]'
    fi
  fi
  return 0
}

dev_terminal="${KYLVER_DEV_TERMINAL:-}"
env_terminal="${TERMINAL:-}"
declare -a term_cmd=()
used_env_override=false
if parse_terminal_cmd "$dev_terminal"; then
  used_env_override=true
elif parse_terminal_cmd "$env_terminal"; then
  used_env_override=true
elif has_executable foot; then
  term_cmd=(foot)
elif has_executable ghostty; then
  term_cmd=(ghostty --gtk-single-instance=false)
elif has_executable kitty; then
  term_cmd=(kitty --single-instance=no)
elif has_executable alacritty; then
  term_cmd=(alacritty)
elif has_executable wezterm; then
  term_cmd=(wezterm)
elif has_executable xdg-terminal-exec; then
  term_cmd=(xdg-terminal-exec)
fi

if [[ ${#term_cmd[@]} -gt 0 && "$used_env_override" == false ]]; then
  export KYLVER_DEV_TERMINAL="${term_cmd[*]}"
fi

declare -a extra_args=()
if [[ "$has_control_socket_arg" == false ]]; then
  extra_args+=(--control-socket "$control_sock")
fi

echo "==> Starting nested kylver dev compositor (${width}x${height})"
echo "    Shell binary: ${shell_bin} (out-of-process GPU-free kylver_shell_v1)"
if [[ ${#term_cmd[@]} -gt 0 ]]; then
  echo "    Auto-spawning: ${term_cmd[*]}"
else
  echo "    Warning: no supported terminal found (foot, ghostty, kitty, alacritty, wezterm, xdg-terminal-exec); set KYLVER_DEV_TERMINAL or TERMINAL" >&2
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
echo "    Nested shortcuts (Mod = Super or Alt): Mod+Space (launcher) | Mod+Return (terminal) | Mod+Q (close) | Mod+1..0 (workspaces) | Mod+Arrows (focus) | Mod+Minus/Equal (resize) | Mod+Slash (shortcuts) | Mod+Shift+E (quit)"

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
