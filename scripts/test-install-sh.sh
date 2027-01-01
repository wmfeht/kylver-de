#!/usr/bin/env bash
# SPDX-License-Identifier: MIT

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
INSTALLER="${REPO_ROOT}/install.sh"

PASS_COUNT=0
FAIL_COUNT=0

TMP_ROOT="$(mktemp -d)"
trap 'rm -rf "${TMP_ROOT}"' EXIT

SIGNING_DIR="${TMP_ROOT}/signing"
mkdir -p "${SIGNING_DIR}"
TEST_KEY_PEM="${SIGNING_DIR}/test-key.pem"
TEST_TRUST_STORE="${SIGNING_DIR}/test-keys.json"
TEST_INSTALLER="${SIGNING_DIR}/install.sh"
EMPTY_KEYS_INSTALLER="${SIGNING_DIR}/install-empty-keys.sh"

openssl genpkey -algorithm ED25519 -out "${TEST_KEY_PEM}" >/dev/null 2>&1
TEST_PUB_HEX="$(python3 -c '
import sys
sys.path.insert(0, sys.argv[1])
import sign_update_manifest as s
from pathlib import Path
print(s.extract_raw_ed25519_pubkey(Path(sys.argv[2]), {}).hex())
' "${SCRIPT_DIR}" "${TEST_KEY_PEM}")"
printf '["%s"]\n' "${TEST_PUB_HEX}" > "${TEST_TRUST_STORE}"
python3 - "${INSTALLER}" "${TEST_INSTALLER}" "${EMPTY_KEYS_INSTALLER}" "${TEST_PUB_HEX}" <<'PY'
import re, sys
from pathlib import Path

src = Path(sys.argv[1]).read_text(encoding="utf-8")
pattern = re.compile(r"^RELEASE_PUBLIC_KEYS=\([^)]*\)", flags=re.MULTILINE)
test_src, count = pattern.subn(f'RELEASE_PUBLIC_KEYS=("{sys.argv[4]}")', src, count=1)
if count != 1:
    raise SystemExit("install.sh is missing RELEASE_PUBLIC_KEYS=(...)")
empty_src, _ = pattern.subn("RELEASE_PUBLIC_KEYS=()", src, count=1)
Path(sys.argv[2]).write_text(test_src, encoding="utf-8")
Path(sys.argv[3]).write_text(empty_src, encoding="utf-8")
PY
chmod +x "${TEST_INSTALLER}" "${EMPTY_KEYS_INSTALLER}"

resolve_real_kylverctl() {
  if [[ -n "${KYLVERCTL_TEST_BIN:-}" && -x "${KYLVERCTL_TEST_BIN}" ]]; then
    printf '%s\n' "${KYLVERCTL_TEST_BIN}"
    return 0
  fi
  cargo build --quiet --manifest-path "${REPO_ROOT}/Cargo.toml" -p kylverctl >&2
  printf '%s\n' "${CARGO_TARGET_DIR:-${REPO_ROOT}/target}/debug/kylverctl"
}

REAL_KYLVERCTL="$(resolve_real_kylverctl)"

pass() {
  PASS_COUNT=$((PASS_COUNT + 1))
  printf 'PASS: %s\n' "$1"
}

fail() {
  FAIL_COUNT=$((FAIL_COUNT + 1))
  printf 'FAIL: %s\n' "$1" >&2
}

assert_eq() {
  local label="$1"
  local expected="$2"
  local actual="$3"
  if [[ "${expected}" == "${actual}" ]]; then
    pass "${label}"
  else
    fail "${label} (expected '${expected}', got '${actual}')"
  fi
}

assert_contains() {
  local label="$1"
  local haystack="$2"
  local needle="$3"
  if [[ "${haystack}" == *"${needle}"* ]]; then
    pass "${label}"
  else
    fail "${label} (missing '${needle}' in output)"
    printf -- '--- output ---\n%s\n--------------\n' "${haystack}" >&2
  fi
}

assert_not_contains() {
  local label="$1"
  local haystack="$2"
  local needle="$3"
  if [[ "${haystack}" != *"${needle}"* ]]; then
    pass "${label}"
  else
    fail "${label} (unexpectedly found '${needle}' in output)"
    printf -- '--- output ---\n%s\n--------------\n' "${haystack}" >&2
  fi
}

assert_file_exists() {
  local label="$1"
  local path="$2"
  if [[ -e "${path}" ]]; then
    pass "${label}"
  else
    fail "${label} (missing file: ${path})"
  fi
}

assert_file_missing() {
  local label="$1"
  local path="$2"
  if [[ ! -e "${path}" ]]; then
    pass "${label}"
  else
    fail "${label} (file should not exist: ${path})"
  fi
}

new_sandbox() {
  local name="$1"
  local box="${TMP_ROOT}/${name}"
  mkdir -p \
    "${box}/bin" \
    "${box}/root/etc/sddm.conf.d" \
    "${box}/root/etc/systemd/system" \
    "${box}/root/usr/lib/systemd/system" \
    "${box}/root/usr/share/wayland-sessions" \
    "${box}/root/usr/share/xdg-desktop-portal" \
    "${box}/root/sys/class/drm" \
    "${box}/root/var/lib" \
    "${box}/home/.config/kylver" \
    "${box}/state"

  cat > "${box}/root/etc/group" <<'EOF'
root:x:0:
seat:x:901:
video:x:902:
input:x:903:
i2c:x:904:
EOF

  for u in NetworkManager.service bluetooth.service power-profiles-daemon.service seatd.service sddm.service greetd.service; do
    : > "${box}/root/usr/lib/systemd/system/${u}"
  done

  : > "${box}/installed-pkgs.txt"
  : > "${box}/commands.log"

  cat > "${box}/bin/pacman" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "pacman $*" >> "${MOCK_LOG}"
if [[ "${1:-}" == "-Qq" ]]; then
  grep -Fxq "${2:-}" "${MOCK_INSTALLED_PKGS}"
  exit $?
fi
if [[ "${1:-}" == "-Q" ]]; then
  if grep -Fxq "${2:-}" "${MOCK_INSTALLED_PKGS}"; then
    printf '%s %s\n' "${2}" "${MOCK_KYLVER_VERSION:-0.1.0.alpha.1-1}"
    exit 0
  fi
  exit 1
fi
if [[ "${1:-}" == "-S" ]]; then
  shift
  while [[ $# -gt 0 ]]; do
    case "$1" in
      -*) shift ;;
      *)
        if ! grep -Fxq "$1" "${MOCK_INSTALLED_PKGS}"; then
          echo "$1" >> "${MOCK_INSTALLED_PKGS}"
        fi
        if [[ "$1" == "greetd-tuigreet" && -n "${KYLVER_ROOT_PREFIX:-}" ]]; then
          mkdir -p "${KYLVER_ROOT_PREFIX}/usr/bin"
          printf '#!/bin/sh\n' > "${KYLVER_ROOT_PREFIX}/usr/bin/tuigreet"
          chmod 755 "${KYLVER_ROOT_PREFIX}/usr/bin/tuigreet"
        fi
        shift
        ;;
    esac
  done
  exit 0
fi
if [[ "${1:-}" == "-U" ]]; then
  shift
  for arg in "$@"; do
    case "${arg}" in
      -*) ;;
      *)
        if ! grep -Fxq "kylver-de" "${MOCK_INSTALLED_PKGS}"; then
          echo "kylver-de" >> "${MOCK_INSTALLED_PKGS}"
        fi
        ;;
    esac
  done
  exit 0
fi
if [[ "${1:-}" == "-R" ]]; then
  shift
  for arg in "$@"; do
    case "${arg}" in
      -*) ;;
      *)
        grep -Fxv "${arg}" "${MOCK_INSTALLED_PKGS}" > "${MOCK_INSTALLED_PKGS}.tmp" || true
        mv "${MOCK_INSTALLED_PKGS}.tmp" "${MOCK_INSTALLED_PKGS}"
        ;;
    esac
  done
  exit 0
fi
exit 0
EOF

  cat > "${box}/bin/usermod" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "usermod $*" >> "${MOCK_LOG}"
EOF

  cat > "${box}/bin/systemctl" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "systemctl $*" >> "${MOCK_LOG}"
if [[ "${1:-}" == "is-enabled" ]]; then
  exit 1
fi
if [[ "${1:-}" == "is-active" ]]; then
  exit 1
fi
if [[ "${1:-}" == "show" ]]; then
  echo "loaded"
  exit 0
fi
exit 0
EOF

  cat > "${box}/bin/lspci" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "${MOCK_LSPCI:-}"
EOF

  cat > "${box}/bin/systemd-detect-virt" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "${MOCK_VIRT:-none}"
EOF

  cat > "${box}/bin/kylverctl" <<'EOF'
#!/usr/bin/env bash
echo "kylverctl $*" >> "${MOCK_LOG}"
if [[ "${1:-}" == "doctor" ]]; then
  echo "doctor: ok"
  exit 0
fi
if [[ "${1:-}" == "login-manager" ]]; then
  exec "${REAL_KYLVERCTL}" "$@"
fi
EOF

  cat > "${box}/bin/curl" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "curl $*" >> "${MOCK_LOG}"
url=""
out=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    -o) out="$2"; shift 2 ;;
    --proto|--proto-redir|--max-redirs|--connect-timeout|--max-time|--max-filesize) shift 2 ;;
    -*) shift ;;
    *) url="$1"; shift ;;
  esac
done
if [[ -n "${MOCK_CURL_DIR:-}" ]]; then
  if [[ "${url}" == *"/releases/latest" && -f "${MOCK_CURL_DIR}/latest.json" ]]; then
    if [[ -n "${out}" ]]; then cp "${MOCK_CURL_DIR}/latest.json" "${out}"; else cat "${MOCK_CURL_DIR}/latest.json"; fi
    exit 0
  fi
  if [[ "${url}" == *"/releases?per_page="* && -f "${MOCK_CURL_DIR}/releases.json" ]]; then
    if [[ -n "${out}" ]]; then cp "${MOCK_CURL_DIR}/releases.json" "${out}"; else cat "${MOCK_CURL_DIR}/releases.json"; fi
    exit 0
  fi
  local_name="$(basename "${url}")"
  if [[ -f "${MOCK_CURL_DIR}/${local_name}" ]]; then
    if [[ -n "${out}" ]]; then cp "${MOCK_CURL_DIR}/${local_name}" "${out}"; else cat "${MOCK_CURL_DIR}/${local_name}"; fi
    exit 0
  fi
fi
exit 22
EOF

  chmod +x "${box}/bin/"*
  printf '%s\n' "${box}"
}

run_in_box() {
  local box="$1"
  shift
  local installer_bin="${MOCK_INSTALLER_BIN:-${TEST_INSTALLER}}"
  env \
    PATH="${MOCK_PATH:-${box}/bin:/usr/bin:/bin}" \
    HOME="${box}/home" \
    KYLVER_ROOT_PREFIX="${box}/root" \
    KYLVER_USER_HOME="${box}/home" \
    KYLVER_CONFIG_DIR="${box}/home/.config/kylver" \
    KYLVER_STATE_DIR="${box}/state" \
    KYLVER_TARGET_USER="tester" \
    KYLVER_ARCH="${MOCK_ARCH:-x86_64}" \
    KYLVER_SKIP_SUDO=1 \
    KYLVER_REPO_ROOT="${REPO_ROOT}" \
    KYLVER_RELEASE_BASE_URL="https://mock.local/releases" \
    KYLVER_API_URL="https://mock.local/releases/latest" \
    KYLVER_API_LIST_URL="https://mock.local/releases?per_page=30" \
    MOCK_LOG="${box}/commands.log" \
    MOCK_INSTALLED_PKGS="${box}/installed-pkgs.txt" \
    MOCK_KYLVER_VERSION="${MOCK_KYLVER_VERSION:-0.1.0.alpha.1-1}" \
    MOCK_LSPCI="${MOCK_LSPCI:-}" \
    MOCK_VIRT="${MOCK_VIRT:-none}" \
    MOCK_CURL_DIR="${MOCK_CURL_DIR:-}" \
    REAL_KYLVERCTL="${REAL_KYLVERCTL}" \
    bash "${installer_bin}" "$@"
}

setup_os_release() {
  local box="$1"
  local content="$2"
  printf '%s\n' "${content}" > "${box}/root/etc/os-release"
}

setup_fake_release() {
  local box="$1"
  local tag="$2"
  local arch="$3"
  local tamper="${4:-0}"
  local rel_dir="${box}/releases"
  mkdir -p "${rel_dir}"

  local raw_ver="${tag#v}"
  local pkgver="${raw_ver}"
  if [[ "${raw_ver}" == *-* ]]; then
    pkgver="${raw_ver%%-*}${raw_ver#*-}"
  fi
  local pkg_name="kylver-de-${pkgver}-1-${arch}.pkg.tar.zst"
  printf 'fake-pkg-payload-%s-%s\n' "${tag}" "${arch}" > "${rel_dir}/${pkg_name}"
  local sum
  sum="$(sha256sum "${rel_dir}/${pkg_name}" | awk '{ print $1 }')"
  printf '%s  %s\n' "${sum}" "${pkg_name}" > "${rel_dir}/SHA256SUMS"
  printf '{"tag_name":"%s"}\n' "${tag}" > "${rel_dir}/latest.json"

  UPDATE_SIGNING_KEY="$(cat "${TEST_KEY_PEM}")" python3 "${SCRIPT_DIR}/sign_update_manifest.py" \
    --repository "wmfeht/kylver-de" \
    --tag "${tag}" \
    --source-commit "0123456789abcdef0123456789abcdef01234567" \
    --artifact "${arch}-unknown-linux-gnu:arch-pkg:${rel_dir}/${pkg_name}" \
    --trust-store "${TEST_TRUST_STORE}" \
    --out-dir "${rel_dir}"

  if [[ "${tamper}" -eq 1 ]]; then
    # Keep identical byte length so tampering exercises the SHA-256 verification path.
    local orig_len
    orig_len="$(wc -c < "${rel_dir}/${pkg_name}" | tr -d '[:space:]')"
    python3 -c '
import sys
p, n = sys.argv[1], int(sys.argv[2])
open(p, "wb").write(b"X" * n)
' "${rel_dir}/${pkg_name}" "${orig_len}"
  fi
  printf '%s\n' "${rel_dir}"
}

test_syntax_and_lint() {
  if bash -n "${INSTALLER}" && bash -n "${BASH_SOURCE[0]}"; then
    pass "bash -n syntax check for install.sh and test-install-sh.sh"
  else
    fail "bash -n syntax check failed"
  fi

  if command -v shellcheck >/dev/null 2>&1; then
    if shellcheck "${INSTALLER}" "${BASH_SOURCE[0]}"; then
      pass "shellcheck passed"
    else
      fail "shellcheck reported issues"
    fi
  else
    printf 'SKIP: shellcheck not installed in environment\n'
  fi
}

test_cli_validation() {
  local box out rc
  box="$(new_sandbox cli)"
  setup_os_release "${box}" 'ID=arch
PRETTY_NAME="Arch Linux"'

  out="$(run_in_box "${box}" --help)"
  assert_contains "--help prints usage" "${out}" "Usage: install.sh"

  set +e
  run_in_box "${box}" --target=gentoo >/dev/null 2>&1; rc=$?
  set -e
  assert_eq "invalid --target fails" "1" "${rc}"

  set +e
  run_in_box "${box}" --session-mode=invalid >/dev/null 2>&1; rc=$?
  set -e
  assert_eq "invalid --session-mode fails" "1" "${rc}"

  set +e
  run_in_box "${box}" --purge-config >/dev/null 2>&1; rc=$?
  set -e
  assert_eq "--purge-config without --uninstall fails" "1" "${rc}"

  set +e
  run_in_box "${box}" --from-source --uninstall >/dev/null 2>&1; rc=$?
  set -e
  assert_eq "--from-source with --uninstall fails" "1" "${rc}"

  set +e
  run_in_box "${box}" --bogus-flag >/dev/null 2>&1; rc=$?
  set -e
  assert_eq "unknown flag fails" "1" "${rc}"

  set +e
  run_in_box "${box}" --version '../bad' >/dev/null 2>&1; rc=$?
  set -e
  assert_eq "invalid --version fails" "1" "${rc}"

  set +e
  MOCK_ARCH=i686 run_in_box "${box}" --dry-run >/dev/null 2>&1; rc=$?
  set -e
  assert_eq "unsupported architecture fails" "1" "${rc}"
}

test_os_detection() {
  local box out rc

  box="$(new_sandbox detect-arch)"
  setup_os_release "${box}" 'ID=arch
PRETTY_NAME="Arch Linux"'
  out="$(run_in_box "${box}" --dry-run)"
  assert_contains "detects Vanilla Arch" "${out}" "Target profile : arch"

  box="$(new_sandbox detect-omarchy-id)"
  setup_os_release "${box}" 'ID=omarchy
ID_LIKE=arch
PRETTY_NAME="Omarchy"'
  out="$(run_in_box "${box}" --dry-run)"
  assert_contains "detects Omarchy via os-release ID" "${out}" "Target profile : omarchy"

  box="$(new_sandbox detect-omarchy-dropin)"
  setup_os_release "${box}" 'ID=arch
PRETTY_NAME="Arch Linux"'
  : > "${box}/root/etc/sddm.conf.d/99-omarchy-login.conf"
  out="$(run_in_box "${box}" --dry-run)"
  assert_contains "detects Omarchy via 99-omarchy-login.conf" "${out}" "Target profile : omarchy"

  box="$(new_sandbox detect-omarchy-pkg)"
  setup_os_release "${box}" 'ID=arch
PRETTY_NAME="Arch Linux"'
  printf 'omarchy-settings\n' > "${box}/installed-pkgs.txt"
  out="$(run_in_box "${box}" --dry-run)"
  assert_contains "detects Omarchy via pacman package" "${out}" "Target profile : omarchy"

  box="$(new_sandbox detect-unsupported)"
  setup_os_release "${box}" 'ID=ubuntu
ID_LIKE=debian
PRETTY_NAME="Ubuntu 24.04 LTS"'
  set +e
  out="$(run_in_box "${box}" --dry-run 2>&1)"; rc=$?
  set -e
  assert_eq "unsupported distro exits non-zero" "1" "${rc}"
  assert_contains "unsupported distro points to README FHS staging" "${out}" "README.md"

  out="$(run_in_box "${box}" --target=omarchy --dry-run)"
  assert_contains "--target=omarchy overrides detection" "${out}" "Target profile : omarchy"
}

test_gpu_vulkan_detection() {
  local box out

  box="$(new_sandbox gpu-amd)"
  setup_os_release "${box}" 'ID=arch'
  out="$(MOCK_LSPCI="03:00.0 VGA compatible controller: Advanced Micro Devices, Inc. [AMD/ATI] Radeon RX 7900" run_in_box "${box}" --dry-run)"
  assert_contains "AMD GPU selects vulkan-radeon" "${out}" "vulkan-radeon"

  box="$(new_sandbox gpu-intel)"
  setup_os_release "${box}" 'ID=arch'
  out="$(MOCK_LSPCI="00:02.0 VGA compatible controller: Intel Corporation Iris Xe Graphics" run_in_box "${box}" --dry-run)"
  assert_contains "Intel GPU selects vulkan-intel" "${out}" "vulkan-intel"

  box="$(new_sandbox gpu-nvidia)"
  setup_os_release "${box}" 'ID=arch'
  out="$(MOCK_LSPCI="01:00.0 VGA compatible controller: NVIDIA Corporation GeForce RTX 4090" run_in_box "${box}" --dry-run)"
  assert_contains "NVIDIA GPU selects nvidia-utils" "${out}" "nvidia-utils"

  box="$(new_sandbox gpu-virtio-vm)"
  setup_os_release "${box}" 'ID=arch'
  out="$(MOCK_VIRT="kvm" MOCK_LSPCI="00:02.0 Display controller: Red Hat, Inc. Virtio GPU" run_in_box "${box}" --dry-run)"
  assert_contains "QEMU/KVM VM selects vulkan-virtio" "${out}" "vulkan-virtio"
  assert_contains "QEMU/KVM VM selects vulkan-swrast" "${out}" "vulkan-swrast"
  assert_not_contains "VM skips ddcutil" "${out}" "ddcutil"

  box="$(new_sandbox gpu-sysfs)"
  setup_os_release "${box}" 'ID=arch'
  mkdir -p "${box}/root/sys/class/drm/card0/device"
  printf '0x1002\n' > "${box}/root/sys/class/drm/card0/device/vendor"
  out="$(run_in_box "${box}" --dry-run)"
  assert_contains "sysfs DRM vendor 0x1002 selects vulkan-radeon" "${out}" "vulkan-radeon"
}

test_arch_dry_run_minimal_and_decline() {
  local box out log

  box="$(new_sandbox arch-plan)"
  setup_os_release "${box}" 'ID=arch'
  ln -s /usr/lib/systemd/system/sddm.service "${box}/root/etc/systemd/system/display-manager.service"
  out="$(MOCK_LSPCI="03:00.0 VGA compatible controller: AMD Radeon" run_in_box "${box}" --dry-run)"
  assert_contains "dry-run includes ttf-firacode-nerd" "${out}" "ttf-firacode-nerd"
  assert_contains "dry-run includes desktop stack" "${out}" "networkmanager"
  assert_contains "dry-run leaves enabled sddm untouched" "${out}" "sddm (already enabled; left untouched)"
  assert_contains "dry-run lists user groups" "${out}" "seat video input i2c"
  assert_contains "dry-run lists systemd units" "${out}" "NetworkManager.service"
  log="$(cat "${box}/commands.log")"
  assert_not_contains "dry-run invokes no pacman -S/-U" "${log}" "pacman -S"
  assert_not_contains "dry-run invokes no usermod" "${log}" "usermod"

  out="$(MOCK_LSPCI="03:00.0 VGA compatible controller: AMD Radeon" run_in_box "${box}" --minimal --dry-run)"
  assert_not_contains "--minimal skips networkmanager" "${out}" "networkmanager"
  assert_not_contains "--minimal skips ttf-firacode-nerd" "${out}" "ttf-firacode-nerd"
  assert_contains "--minimal keeps vulkan-radeon" "${out}" "vulkan-radeon"

  out="$(printf 'n\n' | MOCK_LSPCI="03:00.0 VGA compatible controller: AMD Radeon" run_in_box "${box}" || true)"
  assert_contains "declined confirmation aborts cleanly" "${out}" "Aborted; no changes were made."
  log="$(cat "${box}/commands.log")"
  assert_not_contains "declined confirmation executes no usermod" "${log}" "usermod"
  assert_not_contains "declined confirmation executes no pacman -U" "${log}" "pacman -U"
}

test_arch_install_and_sha256() {
  local box rel_dir log out rc

  box="$(new_sandbox arch-install)"
  setup_os_release "${box}" 'ID=arch'
  rel_dir="$(setup_fake_release "${box}" "v0.1.0" "x86_64" 0)"
  out="$(MOCK_CURL_DIR="${rel_dir}" MOCK_LSPCI="03:00.0 VGA compatible controller: AMD Radeon" run_in_box "${box}" --yes)"
  assert_contains "verifies Ed25519 signature" "${out}" "Signature verified."
  assert_contains "verifies signed SHA-256 digest" "${out}" "Digest verified."
  assert_file_exists "writes installer state file" "${box}/state/install-source.toml"
  assert_contains "installer state records release-pkg origin" "$(cat "${box}/state/install-source.toml")" 'origin = "release-pkg"'
  assert_contains "runs post-install health check" "${out}" "doctor: ok"
  log="$(cat "${box}/commands.log")"
  assert_contains "installs package with pacman -U" "${log}" "pacman -U --needed --noconfirm"
  assert_contains "installs recommended packages with pacman -S" "${log}" "ttf-firacode-nerd"
  assert_contains "adds required groups with usermod" "${log}" "usermod -aG seat,video,input,i2c tester"
  assert_contains "enables NetworkManager.service" "${log}" "systemctl enable --now NetworkManager.service"
  assert_contains "enables bluetooth.service" "${log}" "systemctl enable --now bluetooth.service"
  assert_contains "enables power-profiles-daemon.service" "${log}" "systemctl enable --now power-profiles-daemon.service"
  assert_contains "invokes kylverctl doctor" "${log}" "kylverctl doctor"

  box="$(new_sandbox arch-tampered)"
  setup_os_release "${box}" 'ID=arch'
  rel_dir="$(setup_fake_release "${box}" "v0.1.0" "x86_64" 1)"
  set +e
  out="$(MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --yes 2>&1)"; rc=$?
  set -e
  assert_eq "tampered release fails" "1" "${rc}"
  assert_contains "tampered release reports SHA-256 mismatch" "${out}" "SHA-256 verification failed"
  log="$(cat "${box}/commands.log")"
  assert_not_contains "tampered release never invokes pacman -U" "${log}" "pacman -U"

  box="$(new_sandbox arch-missing-release)"
  setup_os_release "${box}" 'ID=arch'
  set +e
  out="$(run_in_box "${box}" --yes 2>&1)"; rc=$?
  set -e
  assert_eq "missing release with --yes exits non-zero" "1" "${rc}"
  assert_contains "missing release points to --from-source" "${out}" "--from-source"
}

test_omarchy_sddm_idempotency_and_uninstall() {
  local box rel_dir orig_autologin orig_login out log

  box="$(new_sandbox omarchy-sddm)"
  setup_os_release "${box}" 'ID=omarchy
ID_LIKE=arch
PRETTY_NAME="Omarchy"'
  rel_dir="$(setup_fake_release "${box}" "v0.1.0" "x86_64" 0)"
  : > "${box}/root/usr/share/xdg-desktop-portal/hyprland-portals.conf"
  mkdir -p "${box}/home/.config/xdg-desktop-portal"
  : > "${box}/home/.config/xdg-desktop-portal/portals.conf"
  printf 'user-config = true\n' > "${box}/home/.config/kylver/theme.toml"

  cat > "${box}/root/etc/sddm.conf.d/autologin.conf" <<'EOF'
[Autologin]
User=tester
Session=omarchy.desktop
EOF
  cat > "${box}/root/etc/sddm.conf.d/99-omarchy-login.conf" <<'EOF'
[Theme]
Current=omarchy

[Users]
RememberLastUser=true
RememberLastSession=true
EOF

  orig_autologin="$(cat "${box}/root/etc/sddm.conf.d/autologin.conf")"
  orig_login="$(cat "${box}/root/etc/sddm.conf.d/99-omarchy-login.conf")"

  out="$(MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --yes --session-mode=autologin)"
  assert_contains "Omarchy warns on generic user portals.conf" "${out}" "portals.conf"
  assert_contains "Omarchy notes omarchy-settings upgrade behavior" "${out}" "omarchy-settings"
  assert_contains "autologin sets Session=kylver.desktop" "$(cat "${box}/root/etc/sddm.conf.d/autologin.conf")" "Session=kylver.desktop"
  assert_eq "99-omarchy-login.conf without [Autologin] stays untouched" "${orig_login}" "$(cat "${box}/root/etc/sddm.conf.d/99-omarchy-login.conf")"
  assert_eq "original backup saved on first run" "${orig_autologin}" "$(cat "${box}/state/sddm-backup/files/etc/sddm.conf.d/autologin.conf")"
  log="$(cat "${box}/commands.log")"
  assert_contains "Omarchy SDDM delegates setup to kylverctl" "${log}" "kylverctl login-manager setup --mode autologin --manager sddm --target omarchy"
  assert_not_contains "Omarchy skips redundant desktop packages" "${log}" "pacman -S"

  # Re-run autologin: backup must still contain original Omarchy file.
  MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --yes --session-mode=autologin >/dev/null
  assert_eq "re-run autologin does not overwrite original backup" "${orig_autologin}" "$(cat "${box}/state/sddm-backup/files/etc/sddm.conf.d/autologin.conf")"

  # Switch to picker mode: disables [Autologin], backup still intact.
  MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --yes --session-mode=picker >/dev/null
  assert_contains "picker disables [Autologin]" "$(cat "${box}/root/etc/sddm.conf.d/autologin.conf")" "# disabled-by-kylver: [Autologin]"
  assert_eq "picker keeps original backup intact" "${orig_autologin}" "$(cat "${box}/state/sddm-backup/files/etc/sddm.conf.d/autologin.conf")"

  # Switch back to autologin: updates the original file instead of creating 99-kylver-autologin.conf.
  MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --yes --session-mode=autologin >/dev/null
  assert_file_missing "no stray 99-kylver-autologin.conf created" "${box}/root/etc/sddm.conf.d/99-kylver-autologin.conf"
  assert_contains "switching back to autologin restores Session=kylver.desktop" "$(cat "${box}/root/etc/sddm.conf.d/autologin.conf")" "Session=kylver.desktop"

  # Keep mode leaves SDDM untouched.
  local before_keep
  before_keep="$(cat "${box}/root/etc/sddm.conf.d/autologin.conf")"
  MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --yes --session-mode=keep >/dev/null
  assert_eq "keep mode leaves SDDM untouched" "${before_keep}" "$(cat "${box}/root/etc/sddm.conf.d/autologin.conf")"

  # Uninstall restores original SDDM config, removes kylver-de, preserves ~/.config/kylver.
  run_in_box "${box}" --uninstall --yes >/dev/null
  assert_eq "uninstall restores original autologin.conf" "${orig_autologin}" "$(cat "${box}/root/etc/sddm.conf.d/autologin.conf")"
  assert_file_missing "uninstall removes backup dir" "${box}/state/sddm-backup"
  assert_file_exists "uninstall keeps ~/.config/kylver by default" "${box}/home/.config/kylver/theme.toml"
  log="$(cat "${box}/commands.log")"
  assert_contains "uninstall delegates SDDM restore to kylverctl" "${log}" "kylverctl login-manager restore --state-dir ${box}/state"
  assert_contains "uninstall removes kylver-de via pacman -R" "${log}" "pacman -R --noconfirm kylver-de"
  assert_contains "uninstall reloads systemd --user" "${log}" "systemctl --user daemon-reload"

  # Re-running uninstall is idempotent.
  run_in_box "${box}" --uninstall --yes >/dev/null
  pass "re-running --uninstall is idempotent"

  # Uninstall with --purge-config removes ~/.config/kylver.
  run_in_box "${box}" --uninstall --purge-config --yes >/dev/null
  assert_file_missing "--purge-config removes ~/.config/kylver" "${box}/home/.config/kylver"
}

test_omarchy_precedence_and_created_dropin() {
  local box rel_dir orig_99

  box="$(new_sandbox omarchy-99-auto)"
  setup_os_release "${box}" 'ID=omarchy
ID_LIKE=arch'
  rel_dir="$(setup_fake_release "${box}" "v0.1.0" "x86_64" 0)"
  cat > "${box}/root/etc/sddm.conf.d/99-omarchy-login.conf" <<'EOF'
[Autologin]
User=tester
Session=omarchy.desktop
EOF
  orig_99="$(cat "${box}/root/etc/sddm.conf.d/99-omarchy-login.conf")"

  MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --yes --session-mode=autologin >/dev/null
  assert_contains "updates 99-omarchy-login.conf when it defines [Autologin]" "$(cat "${box}/root/etc/sddm.conf.d/99-omarchy-login.conf")" "Session=kylver.desktop"
  run_in_box "${box}" --uninstall --yes >/dev/null
  assert_eq "restores 99-omarchy-login.conf byte-for-byte" "${orig_99}" "$(cat "${box}/root/etc/sddm.conf.d/99-omarchy-login.conf")"

  box="$(new_sandbox omarchy-no-auto)"
  setup_os_release "${box}" 'ID=omarchy
ID_LIKE=arch'
  rel_dir="$(setup_fake_release "${box}" "v0.1.0" "x86_64" 0)"
  MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --yes --session-mode=autologin >/dev/null
  assert_file_exists "creates 99-kylver-autologin.conf when none exists" "${box}/root/etc/sddm.conf.d/99-kylver-autologin.conf"
  run_in_box "${box}" --uninstall --yes >/dev/null
  assert_file_missing "uninstall deletes created 99-kylver-autologin.conf" "${box}/root/etc/sddm.conf.d/99-kylver-autologin.conf"
}

test_from_source_and_fallback() {
  local box out log target_dir

  box="$(new_sandbox from-source)"
  setup_os_release "${box}" 'ID=arch'
  target_dir="${box}/cargo-target"
  mkdir -p "${target_dir}/arch-pkg"

  cat > "${box}/bin/makepkg" <<'EOF'
#!/usr/bin/env bash
echo "makepkg $*" >> "${MOCK_LOG}"
EOF
  cat > "${box}/bin/cargo" <<EOF
#!/usr/bin/env bash
set -euo pipefail
echo "cargo \$*" >> "\${MOCK_LOG}"
printf 'built-pkg\n' > "${target_dir}/arch-pkg/kylver-de-0.1.0-1-x86_64.pkg.tar.zst"
EOF
  chmod +x "${box}/bin/makepkg" "${box}/bin/cargo"

  out="$(CARGO_TARGET_DIR="${target_dir}" KYLVER_CARGO_PROFILE="release-fast" run_in_box "${box}" --yes --from-source --minimal)"
  log="$(cat "${box}/commands.log")"
  assert_contains "--from-source invokes xtask pkg-arch --makepkg" "${log}" "pkg-arch --makepkg"
  assert_contains "--from-source forwards --fast for release-fast" "${log}" "--fast"
  assert_contains "--from-source honors CARGO_TARGET_DIR" "${log}" "${target_dir}/arch-pkg"
  assert_contains "--from-source installs built pkg via pacman -U" "${log}" "pacman -U --needed --noconfirm ${target_dir}/arch-pkg/kylver-de-0.1.0-1-x86_64.pkg.tar.zst"
  assert_contains "--from-source runs doctor" "${out}" "doctor: ok"

  # Interactive fallback when prebuilt release is missing (no subshell drop of FROM_SOURCE=1).
  box="$(new_sandbox fallback-interactive)"
  setup_os_release "${box}" 'ID=arch'
  target_dir="${box}/cargo-target"
  mkdir -p "${target_dir}/arch-pkg"
  cat > "${box}/bin/makepkg" <<'EOF'
#!/usr/bin/env bash
echo "makepkg $*" >> "${MOCK_LOG}"
EOF
  cat > "${box}/bin/cargo" <<EOF
#!/usr/bin/env bash
set -euo pipefail
echo "cargo \$*" >> "\${MOCK_LOG}"
printf 'built-pkg\n' > "${target_dir}/arch-pkg/kylver-de-0.1.0-1-x86_64.pkg.tar.zst"
EOF
  chmod +x "${box}/bin/makepkg" "${box}/bin/cargo"

  # Answers: 3 (tty DM choice), y (confirm install), y (accept --from-source fallback)
  out="$(printf '3\ny\ny\n' | CARGO_TARGET_DIR="${target_dir}" run_in_box "${box}")"
  log="$(cat "${box}/commands.log")"
  assert_contains "interactive fallback triggers xtask pkg-arch" "${log}" "pkg-arch --makepkg"
  assert_contains "interactive fallback installs built package" "${log}" "pacman -U --needed --noconfirm ${target_dir}/arch-pkg/kylver-de-0.1.0-1-x86_64.pkg.tar.zst"
  assert_contains "interactive fallback prints TTY next step" "${out}" "kylver --session"
}

test_review_regressions() {
  local box rel_dir no_jq_bin out log rc target_dir

  # (a) fetch_latest_version_tag with compact multi-key JSON and no jq on PATH.
  box="$(new_sandbox latest-no-jq)"
  setup_os_release "${box}" 'ID=arch'
  rel_dir="$(setup_fake_release "${box}" "v0.1.0" "x86_64" 0)"
  printf '{"url":"https://api.github.com/repos/wmfeht/kylver-de/releases/1","tag_name":"v0.1.0","name":"Release"}\n' > "${rel_dir}/latest.json"

  no_jq_bin="${box}/no-jq-bin"
  mkdir -p "${no_jq_bin}"
  local cmd tool_path
  for cmd in awk bash basename cat chmod cp cut dirname env find grep head id install ln ls mkdir mktemp mv openssl printf python3 readlink rm rmdir sed sha256sum sort tail tee tr uname wc; do
    if [[ "${cmd}" == "python3" ]]; then
      tool_path="$(python3 -c 'import sys; print(sys.executable)' 2>/dev/null || command -v python3 || true)"
    else
      tool_path="$(command -v "${cmd}" || true)"
    fi
    [[ -n "${tool_path}" ]] && ln -sf "${tool_path}" "${no_jq_bin}/${cmd}"
  done

  out="$(env \
    PATH="${box}/bin:${no_jq_bin}" \
    HOME="${box}/home" \
    KYLVER_ROOT_PREFIX="${box}/root" \
    KYLVER_USER_HOME="${box}/home" \
    KYLVER_CONFIG_DIR="${box}/home/.config/kylver" \
    KYLVER_STATE_DIR="${box}/state" \
    KYLVER_TARGET_USER="tester" \
    KYLVER_ARCH="x86_64" \
    KYLVER_SKIP_SUDO=1 \
    KYLVER_REPO_ROOT="${REPO_ROOT}" \
    KYLVER_RELEASE_BASE_URL="https://mock.local/releases" \
    KYLVER_API_URL="https://mock.local/releases/latest" \
    MOCK_LOG="${box}/commands.log" \
    MOCK_INSTALLED_PKGS="${box}/installed-pkgs.txt" \
    MOCK_CURL_DIR="${rel_dir}" \
    bash "${TEST_INSTALLER}" --yes --minimal)"
  assert_contains "compact JSON without jq resolves tag_name v0.1.0" "${out}" "(v0.1.0)"
  assert_contains "compact JSON without jq verifies signed digest" "${out}" "Digest verified."

  printf '{"url":"https://example.test","tag_name":"../evil"}\n' > "${rel_dir}/latest.json"
  set +e
  out="$(env \
    PATH="${box}/bin:${no_jq_bin}" \
    HOME="${box}/home" \
    KYLVER_ROOT_PREFIX="${box}/root" \
    KYLVER_USER_HOME="${box}/home" \
    KYLVER_CONFIG_DIR="${box}/home/.config/kylver" \
    KYLVER_STATE_DIR="${box}/state" \
    KYLVER_TARGET_USER="tester" \
    KYLVER_ARCH="x86_64" \
    KYLVER_SKIP_SUDO=1 \
    KYLVER_REPO_ROOT="${REPO_ROOT}" \
    KYLVER_RELEASE_BASE_URL="https://mock.local/releases" \
    KYLVER_API_URL="https://mock.local/releases/latest" \
    MOCK_LOG="${box}/commands.log" \
    MOCK_INSTALLED_PKGS="${box}/installed-pkgs.txt" \
    MOCK_CURL_DIR="${rel_dir}" \
    bash "${TEST_INSTALLER}" --yes --minimal 2>&1)"; rc=$?
  set -e
  assert_eq "invalid tag_name rejected without jq" "1" "${rc}"
  assert_contains "invalid tag_name reports unavailable release" "${out}" "Could not determine latest prebuilt release"

  # (b) --from-source picks r10 (newer) over r9 and ignores .sig and debug packages.
  box="$(new_sandbox from-source-r10)"
  setup_os_release "${box}" 'ID=arch'
  target_dir="${box}/cargo-target"
  mkdir -p "${target_dir}/arch-pkg"
  printf 'old\n' > "${target_dir}/arch-pkg/kylver-de-0.1.0-r9-x86_64.pkg.tar.zst"
  touch -t 202601010000 "${target_dir}/arch-pkg/kylver-de-0.1.0-r9-x86_64.pkg.tar.zst"
  printf 'new\n' > "${target_dir}/arch-pkg/kylver-de-0.1.0-r10-x86_64.pkg.tar.zst"
  touch -t 202601020000 "${target_dir}/arch-pkg/kylver-de-0.1.0-r10-x86_64.pkg.tar.zst"
  printf 'sig\n' > "${target_dir}/arch-pkg/kylver-de-0.1.0-r10-x86_64.pkg.tar.zst.sig"
  touch -t 202601030000 "${target_dir}/arch-pkg/kylver-de-0.1.0-r10-x86_64.pkg.tar.zst.sig"
  printf 'dbg\n' > "${target_dir}/arch-pkg/kylver-de-debug-0.1.0-r10-x86_64.pkg.tar.zst"
  touch -t 202601030000 "${target_dir}/arch-pkg/kylver-de-debug-0.1.0-r10-x86_64.pkg.tar.zst"

  cat > "${box}/bin/makepkg" <<'EOF'
#!/usr/bin/env bash
echo "makepkg $*" >> "${MOCK_LOG}"
EOF
  cat > "${box}/bin/cargo" <<'EOF'
#!/usr/bin/env bash
echo "cargo $*" >> "${MOCK_LOG}"
EOF
  chmod +x "${box}/bin/makepkg" "${box}/bin/cargo"

  CARGO_TARGET_DIR="${target_dir}" run_in_box "${box}" --yes --from-source --minimal >/dev/null
  log="$(cat "${box}/commands.log")"
  assert_contains "--from-source selects r10 over r9 (ignoring .sig and debug)" "${log}" "pacman -U --needed --noconfirm ${target_dir}/arch-pkg/kylver-de-0.1.0-r10-x86_64.pkg.tar.zst"
  assert_not_contains "--from-source does not install r9" "${log}" "kylver-de-0.1.0-r9-"

  # (c) --purge-config refuses trailing-slash USER_HOME and honors KYLVER_USER_HOME over XDG_CONFIG_HOME.
  box="$(new_sandbox purge-safety)"
  setup_os_release "${box}" 'ID=arch'
  mkdir -p "${box}/alt-home/.config/kylver" "${box}/inherited-xdg/kylver"
  : > "${box}/alt-home/.config/kylver/theme.toml"
  : > "${box}/inherited-xdg/kylver/keep-me.toml"

  set +e
  out="$(env \
    PATH="${box}/bin:/usr/bin:/bin" \
    HOME="${box}/home" \
    KYLVER_ROOT_PREFIX="${box}/root" \
    KYLVER_USER_HOME="${box}/home" \
    KYLVER_CONFIG_DIR="${box}/home/" \
    KYLVER_STATE_DIR="${box}/state" \
    KYLVER_TARGET_USER="tester" \
    KYLVER_SKIP_SUDO=1 \
    MOCK_LOG="${box}/commands.log" \
    MOCK_INSTALLED_PKGS="${box}/installed-pkgs.txt" \
    bash "${INSTALLER}" --uninstall --purge-config --yes 2>&1)"; rc=$?
  set -e
  assert_eq "--purge-config refuses USER_HOME with trailing slash" "1" "${rc}"
  assert_contains "--purge-config prints unsafe path refusal" "${out}" "refusing to purge unsafe config path"
  assert_file_exists "USER_HOME was not deleted" "${box}/home"

  env \
    PATH="${MOCK_PATH:-${box}/bin:/usr/bin:/bin}" \
    HOME="${box}/home" \
    XDG_CONFIG_HOME="${box}/inherited-xdg" \
    KYLVER_ROOT_PREFIX="${box}/root" \
    KYLVER_USER_HOME="${box}/alt-home" \
    KYLVER_STATE_DIR="${box}/state" \
    KYLVER_TARGET_USER="tester" \
    KYLVER_SKIP_SUDO=1 \
    MOCK_LOG="${box}/commands.log" \
    MOCK_INSTALLED_PKGS="${box}/installed-pkgs.txt" \
    bash "${INSTALLER}" --uninstall --purge-config --yes >/dev/null
  assert_file_missing "KYLVER_USER_HOME config dir was purged" "${box}/alt-home/.config/kylver"
  assert_file_exists "inherited XDG_CONFIG_HOME/kylver was left untouched" "${box}/inherited-xdg/kylver/keep-me.toml"
}

test_omarchy_greetd_idempotency_and_uninstall() {
  local box rel_dir orig_greetd orig_stale_sddm out log

  box="$(new_sandbox omarchy-greetd)"
  setup_os_release "${box}" 'ID=omarchy
ID_LIKE=arch
PRETTY_NAME="Omarchy"'
  rel_dir="$(setup_fake_release "${box}" "v0.1.0" "x86_64" 0)"
  mkdir -p "${box}/root/etc/greetd"
  ln -s /usr/lib/systemd/system/greetd.service "${box}/root/etc/systemd/system/display-manager.service"

  # Stale SDDM drop-in from pre-4.6 Omarchy must stay untouched when greetd is active.
  cat > "${box}/root/etc/sddm.conf.d/autologin.conf" <<'EOF'
[Autologin]
User=tester
Session=omarchy.desktop
EOF
  cat > "${box}/root/etc/greetd/config.toml" <<'EOF'
[terminal]
vt = 1
text_mode = false

[default_session]
command = "/usr/share/omarchy/default/splash/greeter tester"
user = "greeter"

[initial_session]
command = "/usr/share/omarchy/default/splash/login-session"
user = "tester"
EOF

  orig_greetd="$(cat "${box}/root/etc/greetd/config.toml")"
  orig_stale_sddm="$(cat "${box}/root/etc/sddm.conf.d/autologin.conf")"

  out="$(MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --yes --session-mode=autologin)"
  assert_contains "Omarchy greetd autologin writes initial_session for Kylver" "$(cat "${box}/root/etc/greetd/config.toml")" "command = \"systemd-cat --identifier=kylver-session /usr/bin/kylver --session\""
  assert_contains "Omarchy greetd autologin sets target user" "$(cat "${box}/root/etc/greetd/config.toml")" 'user = "tester"'
  assert_contains "Omarchy greetd autologin sets agreety fallback" "$(cat "${box}/root/etc/greetd/config.toml")" "agreety --cmd '/usr/bin/kylver --session'"
  assert_contains "Omarchy greetd notes omarchy-system-login restore" "${out}" "omarchy-system-login"
  assert_eq "stale SDDM autologin.conf stays untouched when greetd is active" "${orig_stale_sddm}" "$(cat "${box}/root/etc/sddm.conf.d/autologin.conf")"
  assert_eq "original greetd config backed up once" "${orig_greetd}" "$(cat "${box}/state/greetd-backup/files/etc/greetd/config.toml")"
  log="$(cat "${box}/commands.log")"
  assert_contains "Omarchy greetd delegates setup to kylverctl" "${log}" "kylverctl login-manager setup --mode autologin --manager greetd --target omarchy"
  assert_not_contains "Omarchy greetd autologin skips pacman -S" "${log}" "pacman -S"

  # Re-run autologin: original backup must remain intact.
  MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --yes --session-mode=autologin >/dev/null
  assert_eq "re-run autologin preserves original greetd backup" "${orig_greetd}" "$(cat "${box}/state/greetd-backup/files/etc/greetd/config.toml")"

  # Switch to picker mode: installs greetd-tuigreet and configures session picker without [initial_session].
  MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --yes --session-mode=picker >/dev/null
  log="$(cat "${box}/commands.log")"
  assert_contains "greetd picker installs greetd-tuigreet" "${log}" "pacman -S --needed --noconfirm greetd-tuigreet"
  assert_contains "greetd picker configures tuigreet with wayland-sessions" "$(cat "${box}/root/etc/greetd/config.toml")" "tuigreet --time --sessions /usr/share/wayland-sessions"
  assert_not_contains "greetd picker omits [initial_session]" "$(cat "${box}/root/etc/greetd/config.toml")" "[initial_session]"
  assert_eq "picker keeps original greetd backup intact" "${orig_greetd}" "$(cat "${box}/state/greetd-backup/files/etc/greetd/config.toml")"

  # Keep mode leaves greetd untouched.
  local before_keep
  before_keep="$(cat "${box}/root/etc/greetd/config.toml")"
  out="$(MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --yes --session-mode=keep)"
  assert_eq "greetd keep mode leaves config.toml untouched" "${before_keep}" "$(cat "${box}/root/etc/greetd/config.toml")"
  assert_contains "greetd keep mode prints session-mode hint" "${out}" "--session-mode=autologin or --session-mode=picker"

  # Uninstall restores original greetd config byte-for-byte.
  run_in_box "${box}" --uninstall --yes >/dev/null
  assert_eq "uninstall restores original greetd config.toml" "${orig_greetd}" "$(cat "${box}/root/etc/greetd/config.toml")"
  assert_file_missing "uninstall removes greetd-backup dir" "${box}/state/greetd-backup"
  assert_eq "uninstall leaves stale SDDM untouched" "${orig_stale_sddm}" "$(cat "${box}/root/etc/sddm.conf.d/autologin.conf")"
  log="$(cat "${box}/commands.log")"
  assert_contains "uninstall delegates greetd restore to kylverctl" "${log}" "kylverctl login-manager restore --state-dir ${box}/state"
}

test_uninstall_without_kylverctl_preserves_backups() {
  local box out clean_bin cmd tool_path
  box="$(new_sandbox uninstall-no-helper)"
  setup_os_release "${box}" 'ID=omarchy
ID_LIKE=arch'
  mkdir -p "${box}/state/greetd-backup/files/etc/greetd"
  printf 'orig\n' > "${box}/state/greetd-backup/files/etc/greetd/config.toml"
  printf 'modified\t/etc/greetd/config.toml\tfiles/etc/greetd/config.toml\n' > "${box}/state/greetd-backup/manifest.tsv"
  rm -f "${box}/bin/kylverctl"

  clean_bin="${box}/no-kylverctl-bin"
  mkdir -p "${clean_bin}"
  for cmd in awk bash basename cat chmod cp cut dirname env find grep head id install ln ls mkdir mktemp mv printf readlink rm rmdir sed sort tail tee tr uname wc; do
    tool_path="$(command -v "${cmd}" || true)"
    [[ -n "${tool_path}" ]] && ln -sf "${tool_path}" "${clean_bin}/${cmd}"
  done

  out="$(MOCK_PATH="${box}/bin:${clean_bin}" run_in_box "${box}" --uninstall --yes 2>&1)"
  assert_contains "missing kylverctl warns during uninstall restore" "${out}" "leaving login manager backups intact"
  assert_file_exists "missing kylverctl preserves backup manifest" "${box}/state/greetd-backup/manifest.tsv"
}

test_arch_greetd_and_local_pkg() {
  local box rel_dir orig_greetd out log pkg_file rc

  # (a) Existing greetd on Vanilla Arch + --pkg local archive.
  box="$(new_sandbox arch-greetd-existing)"
  setup_os_release "${box}" 'ID=arch'
  mkdir -p "${box}/root/etc/greetd"
  ln -s /usr/lib/systemd/system/greetd.service "${box}/root/etc/systemd/system/display-manager.service"
  cat > "${box}/root/etc/greetd/config.toml" <<'EOF'
[terminal]
vt = 1

[default_session]
command = "dbus-run-session Hyprland"
user = "tester"
EOF
  orig_greetd="$(cat "${box}/root/etc/greetd/config.toml")"
  pkg_file="${box}/kylver-de-0.1.0-1-x86_64.pkg.tar.zst"
  printf 'fake-local-pkg\n' > "${pkg_file}"

  out="$(run_in_box "${box}" --yes --minimal --pkg "${pkg_file}" --session-mode=autologin)"
  assert_contains "--pkg prints local package source" "${out}" "Package source : --pkg (${pkg_file})"
  assert_contains "Arch existing greetd autologin writes Kylver initial_session" "$(cat "${box}/root/etc/greetd/config.toml")" "/usr/bin/kylver --session"
  log="$(cat "${box}/commands.log")"
  assert_contains "--pkg installs local archive with pacman -U" "${log}" "pacman -U --needed --noconfirm ${pkg_file}"

  run_in_box "${box}" --uninstall --yes >/dev/null
  assert_eq "Arch greetd uninstall restores original config.toml" "${orig_greetd}" "$(cat "${box}/root/etc/greetd/config.toml")"

  # (b) Fresh Vanilla Arch choosing greetd interactively creates config.toml and enables without --now.
  box="$(new_sandbox arch-greetd-fresh)"
  setup_os_release "${box}" 'ID=arch'
  rel_dir="$(setup_fake_release "${box}" "v0.1.0" "x86_64" 0)"
  out="$(printf '2\n2\ny\n' | MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --pkg "${pkg_file}")"
  assert_file_exists "fresh Arch greetd creates /etc/greetd/config.toml" "${box}/root/etc/greetd/config.toml"
  assert_contains "fresh Arch greetd picker configures tuigreet" "$(cat "${box}/root/etc/greetd/config.toml")" "tuigreet --time --sessions /usr/share/wayland-sessions"
  log="$(cat "${box}/commands.log")"
  assert_contains "fresh Arch greetd enables greetd.service without --now" "${log}" "systemctl enable greetd.service"
  assert_not_contains "fresh Arch greetd does not pass --now to greetd.service" "${log}" "systemctl enable --now greetd.service"

  run_in_box "${box}" --uninstall --yes >/dev/null
  assert_file_missing "uninstall removes installer-created /etc/greetd/config.toml" "${box}/root/etc/greetd/config.toml"

  # (c) --pkg validation errors.
  set +e
  run_in_box "${box}" --pkg "${box}/missing.pkg.tar.zst" >/dev/null 2>&1; rc=$?
  set -e
  assert_eq "--pkg with missing file fails" "1" "${rc}"

  set +e
  run_in_box "${box}" --pkg "${pkg_file}" --uninstall >/dev/null 2>&1; rc=$?
  set -e
  assert_eq "--pkg with --uninstall fails" "1" "${rc}"

  set +e
  run_in_box "${box}" --pkg "${pkg_file}" --from-source >/dev/null 2>&1; rc=$?
  set -e
  assert_eq "--pkg with --from-source fails" "1" "${rc}"
}

test_curl_pipe_mode() {
  local box out
  box="$(new_sandbox curl-pipe)"
  setup_os_release "${box}" 'ID=arch'
  out="$(env \
    PATH="${box}/bin:/usr/bin:/bin" \
    HOME="${box}/home" \
    KYLVER_ROOT_PREFIX="${box}/root" \
    KYLVER_USER_HOME="${box}/home" \
    KYLVER_STATE_DIR="${box}/state" \
    KYLVER_TARGET_USER="tester" \
    KYLVER_ARCH="x86_64" \
    KYLVER_SKIP_SUDO=1 \
    bash -s -- --dry-run < "${INSTALLER}")"
  assert_contains "curl-pipe bash -s --dry-run works" "${out}" "Target profile : arch"
}

test_signed_manifest_and_upgrade() {
  local box rel_dir out log rc

  # (a) Unsigned release (only SHA256SUMS, no signed manifest) fails closed.
  box="$(new_sandbox unsigned-release)"
  setup_os_release "${box}" 'ID=arch'
  rel_dir="$(setup_fake_release "${box}" "v0.2.0" "x86_64" 0)"
  rm -f "${rel_dir}/kylver-update-manifest.json" "${rel_dir}/kylver-update-manifest.signatures.json"
  set +e
  out="$(MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --yes 2>&1)"; rc=$?
  set -e
  assert_eq "unsigned release fails closed" "1" "${rc}"
  assert_contains "unsigned release reports missing manifest" "${out}" "No signed release manifest"

  # (b) Tampered manifest bytes fail Ed25519 signature verification.
  box="$(new_sandbox tampered-manifest)"
  setup_os_release "${box}" 'ID=arch'
  rel_dir="$(setup_fake_release "${box}" "v0.2.0" "x86_64" 0)"
  printf ' ' >> "${rel_dir}/kylver-update-manifest.json"
  set +e
  out="$(MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --yes 2>&1)"; rc=$?
  set -e
  assert_eq "tampered manifest fails signature check" "1" "${rc}"
  assert_contains "tampered manifest reports untrusted signature" "${out}" "no trusted release key signed"

  # (c) Empty RELEASE_PUBLIC_KEYS fails closed and production installer rejects test keys.
  box="$(new_sandbox empty-trust-store)"
  setup_os_release "${box}" 'ID=arch'
  rel_dir="$(setup_fake_release "${box}" "v0.2.0" "x86_64" 0)"
  set +e
  out="$(MOCK_INSTALLER_BIN="${EMPTY_KEYS_INSTALLER}" MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --yes 2>&1)"; rc=$?
  set -e
  assert_eq "empty trust store fails closed" "1" "${rc}"
  assert_contains "empty trust store reports missing keys" "${out}" "no trusted release public keys"

  set +e
  out="$(MOCK_INSTALLER_BIN="${INSTALLER}" MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --yes 2>&1)"; rc=$?
  set -e
  assert_eq "production trust store rejects ephemeral test key" "1" "${rc}"
  assert_contains "production trust store reports untrusted signature" "${out}" "no trusted release key signed"

  # (d) --upgrade upgrades existing install without touching DM/groups and updates state.
  box="$(new_sandbox upgrade-flow)"
  setup_os_release "${box}" 'ID=arch'
  printf 'kylver-de\n' > "${box}/installed-pkgs.txt"
  rel_dir="$(setup_fake_release "${box}" "v0.2.0" "x86_64" 0)"
  out="$(MOCK_KYLVER_VERSION="0.1.0.alpha.1-1" MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --upgrade --yes)"
  assert_contains "--upgrade verifies signature" "${out}" "Signature verified."
  assert_contains "--upgrade prints shell restart guidance" "${out}" "systemctl --user restart kylver-shell.service"
  assert_contains "--upgrade writes installed_tag to state" "$(cat "${box}/state/install-source.toml")" 'installed_tag = "v0.2.0"'
  log="$(cat "${box}/commands.log")"
  assert_contains "--upgrade runs pacman -U" "${log}" "pacman -U --noconfirm"
  assert_not_contains "--upgrade skips usermod" "${log}" "usermod"

  # (e) --upgrade refuses downgrade without --allow-downgrade.
  set +e
  out="$(MOCK_KYLVER_VERSION="0.3.0-1" MOCK_CURL_DIR="${rel_dir}" run_in_box "${box}" --upgrade --yes 2>&1)"; rc=$?
  set -e
  assert_eq "--upgrade refuses downgrade by default" "1" "${rc}"
  assert_contains "--upgrade downgrade refusal message" "${out}" "refusing to downgrade"

  # (f) --uninstall removes installer state file.
  run_in_box "${box}" --uninstall --yes >/dev/null
  assert_file_missing "--uninstall removes install-source.toml state" "${box}/state/install-source.toml"
}

test_resolve_kylverctl_and_implicit_root_autologin() {
  local box out rc
  box="$(new_sandbox resolve-kylverctl)"

  # Source install.sh helper functions in a clean subshell without executing main.
  set +e
  out="$(
    bash -c '
      set -euo pipefail
      source "$1"
      ROOT_PREFIX=""
      SKIP_SUDO=0
      PATH="$2"
      resolve_kylverctl
    ' -- "${REPO_ROOT}/install.sh" "${box}/bin" 2>&1
  )"; rc=$?
  set -e
  if [[ -x /usr/bin/kylverctl ]]; then
    assert_eq "resolve_kylverctl prefers /usr/bin/kylverctl when ROOT_PREFIX is empty" "/usr/bin/kylverctl" "${out}"
  else
    assert_eq "resolve_kylverctl refuses PATH fallback without KYLVER_SKIP_SUDO=1" "1" "${rc}"
  fi

  set +e
  out="$(
    bash -c '
      set -euo pipefail
      source "$1"
      ROOT_PREFIX=""
      SKIP_SUDO=1
      PATH="$2"
      resolve_kylverctl
    ' -- "${REPO_ROOT}/install.sh" "${box}/bin" 2>&1
  )"; rc=$?
  set -e
  assert_eq "resolve_kylverctl allows fallback under SKIP_SUDO=1" "0" "${rc}"

  set +e
  out="$(
    bash -c '
      set -euo pipefail
      source "$1"
      LOGIN_MANAGER="greetd"
      TARGET="arch"
      EFFECTIVE_SESSION_MODE="autologin"
      TARGET_USER="root"
      TARGET_USER_EXPLICIT=0
      SKIP_SUDO=1
      ROOT_PREFIX="$2"
      STATE_DIR="$2/state"
      USER_HOME="$2/home"
      PATH="$2/bin:$PATH"
      apply_login_manager_mode
    ' -- "${REPO_ROOT}/install.sh" "${box}" 2>&1
  )"; rc=$?
  set -e
  assert_eq "implicit root autologin fails closed" "1" "${rc}"
  assert_contains "implicit root autologin mentions KYLVER_TARGET_USER" "${out}" "KYLVER_TARGET_USER"
}

main() {
  test_syntax_and_lint
  test_cli_validation
  test_os_detection
  test_gpu_vulkan_detection
  test_arch_dry_run_minimal_and_decline
  test_arch_install_and_sha256
  test_omarchy_sddm_idempotency_and_uninstall
  test_omarchy_precedence_and_created_dropin
  test_omarchy_greetd_idempotency_and_uninstall
  test_arch_greetd_and_local_pkg
  test_from_source_and_fallback
  test_review_regressions
  test_curl_pipe_mode
  test_signed_manifest_and_upgrade
  test_uninstall_without_kylverctl_preserves_backups
  test_resolve_kylverctl_and_implicit_root_autologin

  printf '\nSummary: %d passed, %d failed\n' "${PASS_COUNT}" "${FAIL_COUNT}"
  [[ "${FAIL_COUNT}" -eq 0 ]]
}

main "$@"
