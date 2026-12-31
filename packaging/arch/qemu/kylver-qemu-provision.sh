#!/usr/bin/env bash
# SPDX-License-Identifier: MIT

set -euo pipefail

# Idempotent root/chroot provisioning script for an Arch Linux QEMU VM image
# testing `kylver-de` from a local pacman repository (`kylver-local.db.tar.gz`).

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_TEMPLATE="${SCRIPT_DIR}/pacman-local.conf.in"

REPO_DIR="/mnt/kylver-repo"
REPO_NAME="kylver-local"
USER_NAME="kylver"
USER_PASSWORD="kylver"
AUTOLOGIN_MODE="keep" # keep | enable | disable
STOCK_MODE=0
DRY_RUN=0

usage() {
  cat <<'EOF'
Usage: kylver-qemu-provision.sh [OPTIONS]

Idempotently provision an Arch Linux root filesystem (inside `arch-chroot` or a
running QEMU guest as root) with `kylver-de`, minimal QEMU graphics/audio/seat
packages, test user account and groups, and optional TTY1 autologin.

Options:
  --repo-dir <DIR>       Directory containing `<repo-name>.db.tar.gz` and
                         `kylver-de-*.pkg.tar.*` (default: /mnt/kylver-repo)
  --repo-name <NAME>     Local pacman repository name (default: kylver-local)
  --user <USER>          Test login username (default: kylver)
  --password <PASS>      Test login password (default: kylver)
  --autologin            Configure TTY1 systemd autologin and ~/.bash_profile
                         launch of `exec kylver --session`
  --no-autologin         Remove TTY1 autologin drop-in and managed ~/.bash_profile
                         auto-launch block
  --stock                Install only kylver-de, VM Vulkan drivers, openssh, and
                         sudo (omit foot, ttf-firacode-nerd,
                         xdg-desktop-portal-gtk, and redundant PKGBUILD deps)
  --dry-run              Print planned provisioning steps without requiring root
                         or modifying the system
  -h, --help             Show this help message and exit
EOF
}

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

require_value() {
  local flag="$1"
  local remaining="$2"
  if [[ "${remaining}" -lt 2 ]]; then
    die "option ${flag} requires a value"
  fi
}

render_repo_snippet() {
  if [[ -f "${REPO_TEMPLATE}" ]]; then
    local line
    while IFS= read -r line || [[ -n "${line}" ]]; do
      case "${line}" in
        ''|'#'*|[[:space:]]*'#'*)
          continue
          ;;
        '[kylver-local]')
          printf '[%s]\n' "${REPO_NAME}"
          ;;
        *'@REPO_DIR@'*)
          # Split around `@REPO_DIR@` instead of `${var//...}` so bash 5.2+
          # `patsub_replacement` never expands `&` inside `REPO_DIR`.
          printf '%s%s%s\n' "${line%%@REPO_DIR@*}" "${REPO_DIR}" "${line#*@REPO_DIR@}"
          ;;
        *)
          printf '%s\n' "${line}"
          ;;
      esac
    done < "${REPO_TEMPLATE}"
  else
    printf '[%s]\nSigLevel = Optional TrustAll\nServer = file://%s\n' "${REPO_NAME}" "${REPO_DIR}"
  fi
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --repo-dir)
      require_value "$1" "$#"
      REPO_DIR="$2"
      shift 2
      ;;
    --repo-name)
      require_value "$1" "$#"
      REPO_NAME="$2"
      shift 2
      ;;
    --user)
      require_value "$1" "$#"
      USER_NAME="$2"
      shift 2
      ;;
    --password)
      require_value "$1" "$#"
      USER_PASSWORD="$2"
      shift 2
      ;;
    --autologin)
      AUTOLOGIN_MODE="enable"
      shift
      ;;
    --no-autologin)
      AUTOLOGIN_MODE="disable"
      shift
      ;;
    --stock)
      STOCK_MODE=1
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

if ! [[ "${REPO_NAME}" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]]; then
  die "invalid --repo-name '${REPO_NAME}' (must match [A-Za-z0-9][A-Za-z0-9._-]*)"
fi

if ! [[ "${USER_NAME}" =~ ^[a-z_][a-z0-9_-]*$ ]]; then
  die "invalid --user '${USER_NAME}' (must match POSIX username [a-z_][a-z0-9_-]*)"
fi

if [[ "${USER_PASSWORD}" == *$'\n'* ]]; then
  die "invalid --password: must not contain newlines"
fi

if [[ -z "${REPO_DIR}" || "${REPO_DIR}" != /* ]]; then
  die "--repo-dir must be an absolute path (got '${REPO_DIR}')"
fi

if [[ "${STOCK_MODE}" -eq 1 ]]; then
  PACKAGES=(
    kylver-de
    vulkan-virtio
    vulkan-swrast
    openssh
    sudo
  )
else
  PACKAGES=(
    kylver-de
    mesa
    vulkan-virtio
    vulkan-swrast
    foot
    ttf-firacode-nerd
    xdg-desktop-portal-gtk
    seatd
    polkit
    pipewire
    wireplumber
    dbus-broker
    openssh
    sudo
  )
fi

USER_GROUPS=(wheel video input seat render)

if [[ "${DRY_RUN}" -eq 1 ]]; then
  printf '[dry-run] Local pacman repo  : [%s] -> file://%s\n' "${REPO_NAME}" "${REPO_DIR}"
  printf '[dry-run] Stock mode         : %s\n' "$([[ "${STOCK_MODE}" -eq 1 ]] && printf 'yes' || printf 'no')"
  printf '[dry-run] Packages           : %s\n' "${PACKAGES[*]}"
  printf '[dry-run] Services to enable : seatd.service, sshd.service (if installed)\n'
  printf '[dry-run] Test user          : %s (groups: %s, sudoers: /etc/sudoers.d/90-kylver-qemu)\n' \
    "${USER_NAME}" "$(IFS=,; printf '%s' "${USER_GROUPS[*]}")"
  printf '[dry-run] TTY1 autologin     : %s\n' "${AUTOLOGIN_MODE}"
  printf '[dry-run] Rendered repo snippet:\n%s\n' "$(render_repo_snippet)"
  printf '[dry-run] Dry run complete; no changes were made.\n'
  exit 0
fi

if [[ "$(id -u)" -ne 0 ]]; then
  die "this script must be run as root (inside arch-chroot or QEMU guest)"
fi

if [[ ! -d "${REPO_DIR}" ]]; then
  die "local pacman repository directory does not exist: ${REPO_DIR}"
fi

if [[ ! -f "${REPO_DIR}/${REPO_NAME}.db.tar.gz" && ! -f "${REPO_DIR}/${REPO_NAME}.db" ]]; then
  die "local pacman repository database not found in ${REPO_DIR} (expected ${REPO_NAME}.db.tar.gz)"
fi

if [[ ! -f /etc/pacman.conf ]]; then
  die "/etc/pacman.conf not found; run this script inside an Arch Linux rootfs"
fi

TMP_PACMAN_CONF=""
SUDOERS_TMP=""
PROFILE_TMP=""
cleanup() {
  rm -f -- \
    ${TMP_PACMAN_CONF:+"${TMP_PACMAN_CONF}"} \
    ${SUDOERS_TMP:+"${SUDOERS_TMP}"} \
    ${PROFILE_TMP:+"${PROFILE_TMP}"}
}
trap cleanup EXIT

TMP_PACMAN_CONF="$(mktemp /tmp/kylver-pacman.XXXXXX.conf)"

# Build a temporary pacman.conf with the local repo appended so host/guest
# /etc/pacman.conf is never mutated or duplicated across repeated runs.
{
  cat /etc/pacman.conf
  printf '\n# Temporary local Kylver repository injected by kylver-qemu-provision.sh\n'
  render_repo_snippet
} > "${TMP_PACMAN_CONF}"

printf '==> [1/4] Installing kylver-de and QEMU desktop test stack from [%s]\n' "${REPO_NAME}"
pacman --config "${TMP_PACMAN_CONF}" -Syu --noconfirm --needed "${PACKAGES[@]}"

printf '==> [2/4] Enabling system services\n'
if [[ -f /usr/lib/systemd/system/seatd.service || -f /etc/systemd/system/seatd.service ]]; then
  systemctl enable seatd.service
fi
if [[ -f /usr/lib/systemd/system/sshd.service || -f /etc/systemd/system/sshd.service ]]; then
  systemctl enable sshd.service
fi

printf '==> [3/4] Provisioning test user %s and hardware access groups\n' "${USER_NAME}"
for grp in "${USER_GROUPS[@]}"; do
  if ! getent group "${grp}" >/dev/null 2>&1; then
    groupadd -r "${grp}"
  fi
done

GROUP_CSV="$(IFS=,; printf '%s' "${USER_GROUPS[*]}")"
if id -u "${USER_NAME}" >/dev/null 2>&1; then
  usermod -aG "${GROUP_CSV}" "${USER_NAME}"
else
  useradd -m -s /bin/bash -G "${GROUP_CSV}" "${USER_NAME}"
fi

printf '%s:%s\n' "${USER_NAME}" "${USER_PASSWORD}" | chpasswd

SUDOERS_TMP="$(mktemp /tmp/kylver-sudoers.XXXXXX)"
printf '%s ALL=(ALL:ALL) NOPASSWD: ALL\n' "${USER_NAME}" > "${SUDOERS_TMP}"
chmod 0440 "${SUDOERS_TMP}"
if command -v visudo >/dev/null 2>&1; then
  visudo -cf "${SUDOERS_TMP}" >/dev/null
fi
install -Dm0440 "${SUDOERS_TMP}" /etc/sudoers.d/90-kylver-qemu
rm -f "${SUDOERS_TMP}"
SUDOERS_TMP=""

USER_HOME="$(getent passwd "${USER_NAME}" | cut -d: -f6)"
USER_GROUP="$(id -gn "${USER_NAME}")"
if [[ -z "${USER_HOME}" || ! -d "${USER_HOME}" ]]; then
  die "failed to resolve home directory for user '${USER_NAME}'"
fi

AUTOLOGIN_DIR="/etc/systemd/system/getty@tty1.service.d"
AUTOLOGIN_CONF="${AUTOLOGIN_DIR}/autologin.conf"
BASH_PROFILE="${USER_HOME}/.bash_profile"
MARKER_BEGIN="# >>> kylver-qemu-autologin >>>"
MARKER_END="# <<< kylver-qemu-autologin <<<"

strip_managed_profile_block() {
  local profile_path="$1"
  local out_path="$2"
  if [[ -f "${profile_path}" ]]; then
    awk -v begin="${MARKER_BEGIN}" -v end="${MARKER_END}" '
      $0 == begin { skip = 1; next }
      $0 == end { skip = 0; next }
      !skip { print }
    ' "${profile_path}" > "${out_path}"
  else
    : > "${out_path}"
  fi
}

printf '==> [4/4] Configuring TTY1 autologin mode (%s)\n' "${AUTOLOGIN_MODE}"
case "${AUTOLOGIN_MODE}" in
  enable)
    mkdir -p "${AUTOLOGIN_DIR}"
    printf '%s\n' \
      '[Service]' \
      'ExecStart=' \
      'ExecStart=-/sbin/agetty -o '\''-p -f -- \\u'\'' --noclear --autologin '"${USER_NAME}"' %I $TERM' \
      > "${AUTOLOGIN_CONF}"
    chmod 0644 "${AUTOLOGIN_CONF}"

    PROFILE_TMP="$(mktemp /tmp/kylver-profile.XXXXXX)"
    strip_managed_profile_block "${BASH_PROFILE}" "${PROFILE_TMP}"
    cat >> "${PROFILE_TMP}" <<'EOF'
# >>> kylver-qemu-autologin >>>
# Auto-launch Kylver DE on TTY1.
# Kylver renders via native Vulkan (ash/wgpu):
#   - VirtIO-GPU Venus (`--gpu virgl`): uses virtio_icd automatically when DRM/Venus is exposed.
#   - Software fallback (`--gpu swrast` or headless without virgl): if no render node is present
#     and VK_DRIVER_FILES is unset, select Mesa's lavapipe ICD (`lvp_icd.*.json`).
if [[ -z "${WAYLAND_DISPLAY:-}" && -z "${DISPLAY:-}" && "$(tty 2>/dev/null || true)" == "/dev/tty1" ]]; then
  if [[ ! -e /dev/dri/renderD128 && -z "${VK_DRIVER_FILES:-}" ]]; then
    for _kylver_icd in /usr/share/vulkan/icd.d/lvp_icd.*.json; do
      if [[ -f "${_kylver_icd}" ]]; then
        export VK_DRIVER_FILES="${_kylver_icd}"
        break
      fi
    done
    unset _kylver_icd
  fi
  exec kylver --session
fi
# <<< kylver-qemu-autologin <<<
EOF
    install -Dm0644 -o "${USER_NAME}" -g "${USER_GROUP}" "${PROFILE_TMP}" "${BASH_PROFILE}"
    rm -f "${PROFILE_TMP}"
    PROFILE_TMP=""
    ;;
  disable)
    rm -f "${AUTOLOGIN_CONF}"
    rmdir "${AUTOLOGIN_DIR}" 2>/dev/null || true
    if [[ -f "${BASH_PROFILE}" ]]; then
      PROFILE_TMP="$(mktemp /tmp/kylver-profile.XXXXXX)"
      strip_managed_profile_block "${BASH_PROFILE}" "${PROFILE_TMP}"
      install -Dm0644 -o "${USER_NAME}" -g "${USER_GROUP}" "${PROFILE_TMP}" "${BASH_PROFILE}"
      rm -f "${PROFILE_TMP}"
      PROFILE_TMP=""
    fi
    ;;
  keep)
    ;;
esac

printf '\nProvisioning complete for user %s.\n' "${USER_NAME}"
