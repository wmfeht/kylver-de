#!/usr/bin/env bash
# SPDX-License-Identifier: MIT

set -euo pipefail

# Non-interactive in-guest smoke test verifying an installed `kylver-de`
# Arch Linux package over SSH or serial console.

REQUIRE_SESSION=0
CHECK_RESTART=0
DRY_RUN=0

PASS_COUNT=0
FAIL_COUNT=0
SKIP_COUNT=0

usage() {
  cat <<'EOF'
Usage: smoke-test-guest.sh [OPTIONS]

Run non-interactive verification checks inside an Arch Linux QEMU VM where
`kylver-de` has been installed via pacman.

Options:
  --require-session   Fail if a live Kylver session is not active (requires
                      `kylverctl ping` plus running `kylver-shell` and
                      `kylver-portal`)
  --check-restart     Stop and restart `kylver-session.target` without
                      rebooting and verify all managed units recover
  --dry-run           Print the planned smoke checks without executing them
  -h, --help          Show this help message and exit
EOF
}

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

pass() {
  PASS_COUNT=$((PASS_COUNT + 1))
  printf '[PASS] %s\n' "$*"
}

fail() {
  FAIL_COUNT=$((FAIL_COUNT + 1))
  printf '[FAIL] %s\n' "$*" >&2
}

skip() {
  SKIP_COUNT=$((SKIP_COUNT + 1))
  printf '[SKIP] %s\n' "$*"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --require-session)
      REQUIRE_SESSION=1
      shift
      ;;
    --check-restart)
      CHECK_RESTART=1
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      die "unknown option '$1' (run with --help for usage)"
      ;;
  esac
done

BINARIES=(
  kylver
  kylver-broker
  kylver-plugin-preview
  kylver-portal
  kylver-recorder
  kylver-shell
  kylver-dock
  kylver-settings
  kylverctl
)

DBUS_SERVICES=(
  /usr/share/dbus-1/services/org.kylver.Compositor.service
  /usr/share/dbus-1/services/org.kylver.Notifications.service
  /usr/share/dbus-1/services/org.freedesktop.impl.portal.desktop.kylver.service
)

SYSTEMD_UNITS=(
  /usr/lib/systemd/user/kylver-session.target
  /usr/lib/systemd/user/kylver.service
  /usr/lib/systemd/user/kylver-shell.service
  /usr/lib/systemd/user/kylver-broker.service
  /usr/lib/systemd/user/xdg-desktop-portal-kylver.service
)

MIN_EXTENSIONS=18
MIN_SEARCH_PROVIDERS=5
MIN_SYNC_TARGETS=17

if [[ "${DRY_RUN}" -eq 1 ]]; then
  printf '[dry-run] Would verify pacman database (`pacman -Q kylver-de` and `pacman -Qk kylver-de`)\n'
  printf '[dry-run] Would verify %s binaries in /usr/bin and zero missing ldd libraries: %s\n' "${#BINARIES[@]}" "${BINARIES[*]}"
  printf '[dry-run] Would verify PAM policy, Wayland session, desktop entry, portal descriptors, 3 D-Bus services, 5 systemd units, preset, NVIDIA profile, license, emojis.json, input.toml, rules/kylver-settings.toml, >= %d extensions, >= %d search providers, and >= %d sync targets\n' \
    "${MIN_EXTENSIONS}" "${MIN_SEARCH_PROVIDERS}" "${MIN_SYNC_TARGETS}"
  printf '[dry-run] Would verify systemd user unit syntax via `systemd-analyze`\n'
  printf '[dry-run] Would verify `kylver --version`, `kylverctl --help`, and `kylverctl login-manager status --root <tmp>`\n'
  if [[ "${REQUIRE_SESSION}" -eq 1 ]]; then
    printf '[dry-run] Would require live session (`kylverctl ping`, `kylver-shell`, `kylver-portal`)\n'
  else
    printf '[dry-run] Would check live session (`kylverctl ping`, `kylver-shell`, `kylver-portal`) if active\n'
  fi
  if [[ "${CHECK_RESTART}" -eq 1 ]]; then
    printf '[dry-run] Would stop and restart `kylver-session.target` without rebooting and verify all 4 managed units return active\n'
  fi
  printf '[dry-run] Dry run complete; no checks executed.\n'
  exit 0
fi

# 1. Pacman database and file integrity
if pkg_ver="$(pacman -Q kylver-de 2>&1)"; then
  pass "pacman -Q kylver-de -> ${pkg_ver}"
else
  fail "pacman -Q kylver-de failed: ${pkg_ver}"
fi

if check_out="$(pacman -Qk kylver-de 2>&1)"; then
  pass "pacman -Qk kylver-de reports zero missing files"
else
  fail "pacman -Qk kylver-de reported missing/corrupted files: ${check_out}"
fi

# 2. All binaries exist, are executable, on PATH, and have zero missing shared libs
for bin in "${BINARIES[@]}"; do
  bin_path="/usr/bin/${bin}"
  if [[ -x "${bin_path}" ]]; then
    pass "binary executable: ${bin_path}"
  else
    fail "binary missing or not executable: ${bin_path}"
    continue
  fi

  if resolved="$(command -v "${bin}" 2>/dev/null)"; then
    pass "binary on PATH: ${bin} -> ${resolved}"
  else
    fail "binary not found on PATH: ${bin}"
  fi

  if ldd_out="$(ldd "${bin_path}" 2>&1)"; then
    if grep -q "not found" <<< "${ldd_out}"; then
      missing_libs="$(grep "not found" <<< "${ldd_out}" | tr '\n' '; ')"
      fail "missing shared libraries for ${bin_path}: ${missing_libs}"
    else
      pass "ldd clean (zero missing libraries): ${bin_path}"
    fi
  else
    fail "ldd failed on ${bin_path}: ${ldd_out}"
  fi
done

# 3. FHS integration files and bundled assets
if [[ -f /etc/pam.d/kylver-lock ]] && grep -q '^#%PAM-1\.0' /etc/pam.d/kylver-lock; then
  pass "PAM policy present and valid: /etc/pam.d/kylver-lock"
else
  fail "PAM policy missing or invalid header: /etc/pam.d/kylver-lock"
fi

if [[ -f /usr/share/wayland-sessions/kylver.desktop ]] && grep -q '^Exec=' /usr/share/wayland-sessions/kylver.desktop; then
  pass "Wayland session entry present: /usr/share/wayland-sessions/kylver.desktop"
else
  fail "Wayland session entry missing or invalid: /usr/share/wayland-sessions/kylver.desktop"
fi

if [[ -f /usr/share/applications/kylver-settings.desktop ]]; then
  pass "Settings desktop entry present: /usr/share/applications/kylver-settings.desktop"
else
  fail "Settings desktop entry missing: /usr/share/applications/kylver-settings.desktop"
fi

for portal_file in \
  /usr/share/xdg-desktop-portal/portals/kylver.portal \
  /usr/share/xdg-desktop-portal/kylver-portals.conf; do
  if [[ -s "${portal_file}" ]]; then
    pass "XDG portal descriptor present: ${portal_file}"
  else
    fail "XDG portal descriptor missing or empty: ${portal_file}"
  fi
done

for dbus_file in "${DBUS_SERVICES[@]}"; do
  if [[ -f "${dbus_file}" ]] && grep -q '^\[D-BUS Service\]$' "${dbus_file}"; then
    pass "D-Bus service file present with [D-BUS Service] header: ${dbus_file}"
  else
    fail "D-Bus service file missing or bad header casing: ${dbus_file}"
  fi
done

for unit_file in "${SYSTEMD_UNITS[@]}"; do
  if [[ -s "${unit_file}" ]]; then
    pass "systemd user unit present: ${unit_file}"
  else
    fail "systemd user unit missing or empty: ${unit_file}"
  fi
done

for asset_file in \
  /usr/share/kylver/emojis/emojis.json \
  /usr/share/kylver/input.toml \
  /usr/share/kylver/rules/kylver-settings.toml \
  /usr/lib/systemd/user-preset/90-kylver.preset \
  /usr/share/nvidia/nvidia-application-profiles-rc.d/50-kylver.json \
  /usr/share/licenses/kylver-de/LICENSE; do
  if [[ -s "${asset_file}" ]]; then
    pass "bundled asset present: ${asset_file}"
  else
    fail "bundled asset missing or empty: ${asset_file}"
  fi
done

check_plugin_dir() {
  local label="$1"
  local dir="$2"
  local min_count="$3"
  local count=0
  if [[ -d "${dir}" ]]; then
    shopt -s nullglob
    local manifest
    for manifest in "${dir}"/kylver.*/manifest.toml; do
      if [[ -f "${manifest}" ]]; then
        count=$((count + 1))
      fi
    done
    shopt -u nullglob
  fi
  if [[ "${count}" -ge "${min_count}" ]]; then
    pass "bundled ${label} verified: ${count} (>= ${min_count})"
  else
    fail "expected at least ${min_count} bundled ${label} under ${dir}, found ${count}"
  fi
}

check_plugin_dir "extensions" /usr/share/kylver/extensions "${MIN_EXTENSIONS}"
check_plugin_dir "search providers" /usr/share/kylver/search_providers "${MIN_SEARCH_PROVIDERS}"
check_plugin_dir "sync targets" /usr/share/kylver/sync "${MIN_SYNC_TARGETS}"

check_asset_pack_dir() {
  local label="$1"
  local dir="$2"
  local count=0
  if [[ -d "${dir}" ]]; then
    shopt -s nullglob
    local manifest
    for manifest in "${dir}"/*/manifest.toml; do
      if [[ -f "${manifest}" ]]; then
        count=$((count + 1))
      fi
    done
    shopt -u nullglob
  fi
  if [[ "${count}" -ge 1 ]]; then
    pass "bundled ${label} verified: ${count}"
  else
    fail "expected at least 1 bundled ${label} pack under ${dir}, found ${count}"
  fi
}

check_asset_pack_dir "decorations" /usr/share/kylver/decorations
check_asset_pack_dir "layouts" /usr/share/kylver/layouts

# 4. Systemd user unit syntax verification
if command -v systemd-analyze >/dev/null 2>&1; then
  analyze_args=()
  analyze_help="$(systemd-analyze verify --help 2>&1 || true)"
  if [[ "${analyze_help}" == *--recursive-errors* ]]; then
    analyze_args+=(--recursive-errors=no)
  fi

  if analyze_out="$(systemd-analyze --user verify "${analyze_args[@]}" "${SYSTEMD_UNITS[@]}" 2>&1)"; then
    pass "systemd-analyze --user verify passed for all ${#SYSTEMD_UNITS[@]} units"
  elif analyze_out_sys="$(systemd-analyze verify "${analyze_args[@]}" "${SYSTEMD_UNITS[@]}" 2>&1)"; then
    pass "systemd-analyze verify passed for all ${#SYSTEMD_UNITS[@]} units"
  else
    fail "systemd-analyze verify failed: ${analyze_out_sys:-${analyze_out}}"
  fi
else
  fail "systemd-analyze not found on PATH"
fi

# 5. CLI smoke execution
if ver_out="$(/usr/bin/kylver --version 2>&1)"; then
  pass "kylver --version -> ${ver_out}"
else
  fail "kylver --version failed: ${ver_out}"
fi

if /usr/bin/kylverctl --help >/dev/null 2>&1; then
  pass "kylverctl --help exited 0"
else
  fail "kylverctl --help failed"
fi

if /usr/bin/kylver-plugin-preview --help >/dev/null 2>&1; then
  pass "kylver-plugin-preview --help exited 0"
else
  fail "kylver-plugin-preview --help failed"
fi

lm_tmp="$(mktemp -d)"
if lm_out="$(/usr/bin/kylverctl login-manager status --root "${lm_tmp}" 2>&1)"; then
  pass "kylverctl login-manager status --root <tmp> exited 0"
else
  fail "kylverctl login-manager status --root <tmp> failed: ${lm_out}"
fi
rm -rf "${lm_tmp}"

# 6. Live session verification (enforced when --require-session or session detected)
session_active=0
if [[ -n "${WAYLAND_DISPLAY:-}" || -n "${KYLVER_SOCKET:-}" ]]; then
  session_active=1
elif command -v pgrep >/dev/null 2>&1 && pgrep -x kylver >/dev/null 2>&1; then
  session_active=1
fi

if [[ "${REQUIRE_SESSION}" -eq 1 || "${session_active}" -eq 1 ]]; then
  kylverctl_args=()
  if [[ -z "${KYLVER_SOCKET:-}" && -z "${WAYLAND_DISPLAY:-}" ]]; then
    runtime_dir="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
    shopt -s nullglob
    for sock in "${runtime_dir}"/kylver-*.sock; do
      if [[ -S "${sock}" ]]; then
        kylverctl_args=(--socket "${sock}")
        break
      fi
    done
    shopt -u nullglob
  fi

  if ping_out="$(/usr/bin/kylverctl "${kylverctl_args[@]}" ping 2>&1)"; then
    pass "live session: kylverctl ping succeeded (${ping_out})"
  else
    fail "live session: kylverctl ping failed: ${ping_out}"
  fi

  if command -v pgrep >/dev/null 2>&1 && pgrep -x kylver-shell >/dev/null 2>&1; then
    pass "live session: kylver-shell process is running"
  else
    fail "live session: kylver-shell process is not running"
  fi

  if (command -v pgrep >/dev/null 2>&1 && pgrep -x kylver-portal >/dev/null 2>&1) \
    || systemctl --user is-active --quiet xdg-desktop-portal-kylver.service 2>/dev/null; then
    pass "live session: kylver-portal is running"
  else
    fail "live session: kylver-portal is not running"
  fi
else
  skip "live session checks (no active kylver session detected; pass --require-session to enforce)"
fi

# 7. Optional session stop-and-restart verification without rebooting
if [[ "${CHECK_RESTART}" -eq 1 ]]; then
  MANAGED_UNITS=(
    kylver.service
    kylver-shell.service
    kylver-broker.service
    xdg-desktop-portal-kylver.service
  )
  if ! command -v systemctl >/dev/null 2>&1; then
    fail "restart check: systemctl not found on PATH"
  elif ! systemctl --user stop kylver-session.target graphical-session.target xdg-desktop-autostart.target 2>&1; then
    fail "restart check: failed to stop kylver-session.target"
  else
    stop_ok=1
    for unit in "${MANAGED_UNITS[@]}"; do
      state="$(systemctl --user show -p ActiveState --value "${unit}" 2>/dev/null || printf 'unknown')"
      if [[ "${state}" != "inactive" && "${state}" != "failed" ]]; then
        fail "restart check: ${unit} did not stop cleanly (ActiveState=${state})"
        stop_ok=0
      fi
    done
    if [[ "${stop_ok}" -eq 1 ]]; then
      pass "restart check: all managed units stopped cleanly"
    fi
    systemctl --user reset-failed "${MANAGED_UNITS[@]}" >/dev/null 2>&1 || true
    if systemctl --user start kylver-session.target 2>&1; then
      start_ok=1
      for unit in "${MANAGED_UNITS[@]}"; do
        if ! systemctl --user is-active --quiet "${unit}"; then
          fail "restart check: ${unit} is not active after restarting kylver-session.target"
          start_ok=0
        fi
      done
      if [[ "${start_ok}" -eq 1 ]]; then
        pass "restart check: all managed units returned active without reboot"
      fi
    else
      fail "restart check: failed to start kylver-session.target"
    fi
  fi
fi

printf '\nGuest smoke test summary: %d passed, %d failed, %d skipped.\n' \
  "${PASS_COUNT}" "${FAIL_COUNT}" "${SKIP_COUNT}"

if [[ "${FAIL_COUNT}" -gt 0 ]]; then
  exit 1
fi
