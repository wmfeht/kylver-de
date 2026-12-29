#!/usr/bin/env bash
# SPDX-License-Identifier: MIT

set -euo pipefail

KYLVER_DEFAULT_REPO="wmfeht/kylver-de"
KYLVER_DESKTOP_PACKAGES=(
  networkmanager
  bluez
  upower
  power-profiles-daemon
  xdg-desktop-portal-gtk
  ttf-firacode-nerd
  foot
  ffmpeg
  bubblewrap
)
KYLVER_DMS=(sddm gdm greetd ly)

# Global CLI state
DRY_RUN=0
ASSUME_YES=0
TARGET_OVERRIDE=""
FROM_SOURCE=0
LOCAL_PKG_PATH=""
REQ_VERSION=""
MINIMAL=0
SESSION_MODE=""
DO_UNINSTALL=0
PURGE_CONFIG=0

# Resolved environment paths
ROOT_PREFIX=""
OS_RELEASE_PATH=""
USER_HOME=""
CONFIG_DIR=""
STATE_DIR=""
TARGET_USER=""
HOST_ARCH=""
REPO=""
RELEASE_BASE_URL=""
API_URL=""
SDDM_BACKUP_DIR=""
SDDM_MANIFEST=""
GREETD_BACKUP_DIR=""
GREETD_MANIFEST=""
SKIP_SUDO=0
LOCAL_REPO_ROOT=""

# Computed plan state
TARGET=""
TARGET_REASON=""
DETECTED_IS_VM=0
GPU_SUMMARY=""
VULKAN_PKGS=()
PLANNED_PKGS=()
SKIPPED_PKGS=()
PLANNED_GROUPS=()
PLANNED_SERVICES=()
ENABLE_SEATD_NOTE=0
EXISTING_DM=""
DM_CHOICE=""
LOGIN_MANAGER=""
EFFECTIVE_SESSION_MODE=""
SDDM_AUTOLOGIN_FILES=()
SDDM_CREATE_AUTOLOGIN=0
ACQUIRED_PKG_PATH=""
WORK_TMP=""

info() {
  printf '%s\n' "$*"
}

warn() {
  printf 'warning: %s\n' "$*" >&2
}

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

section() {
  printf '\n==> %s\n' "$*"
}

cleanup() {
  if [[ -n "${WORK_TMP}" && -d "${WORK_TMP}" ]]; then
    rm -rf "${WORK_TMP}"
  fi
}

usage() {
  cat <<'EOF'
Usage: install.sh [OPTIONS]

Install or uninstall kylver-de on Vanilla Arch Linux or Omarchy.

Works both from a local git checkout and piped via curl:
  curl -fsSL https://raw.githubusercontent.com/wmfeht/kylver-de/master/install.sh | bash -s -- [OPTIONS]

Options:
  --dry-run                        Print the planned actions without elevating or changing files
  -y, --yes                        Accept confirmation prompts automatically
  --target=arch|omarchy            Override auto-detected distribution profile
  --from-source                    Build the Arch package locally from source instead of downloading a release
  --pkg <path>                     Install a prebuilt local kylver-de Arch package (.pkg.tar.*)
  --version <tag>                  Install a specific release tag (e.g. v0.1.0)
  --minimal                        Skip recommended desktop stack packages on Vanilla Arch
  --session-mode=autologin|picker|keep
                                   Login manager session handoff mode for greetd / Omarchy SDDM
                                   (default: prompt, or keep with --yes on existing setups)
  --uninstall                      Remove kylver-de and restore backed-up SDDM/greetd configs
  --purge-config                   Also remove ~/.config/kylver (only valid with --uninstall)
  -h, --help                       Show this help message and exit

Environment overrides:
  KYLVER_ROOT_PREFIX               Prefix for system paths (default: empty)
  KYLVER_OS_RELEASE                Path to os-release (default: $KYLVER_ROOT_PREFIX/etc/os-release)
  KYLVER_USER_HOME                 Target user home directory (default: $HOME)
  KYLVER_CONFIG_DIR                User config directory (default: ~/.config/kylver)
  KYLVER_STATE_DIR                 Backup state directory (default: $KYLVER_ROOT_PREFIX/var/lib/kylver-installer)
  KYLVER_TARGET_USER               Target login user (default: $SUDO_USER or current user)
  KYLVER_ARCH                      Architecture override (default: uname -m)
  KYLVER_REPO                      GitHub repository slug (default: wmfeht/kylver-de)
  KYLVER_RELEASE_BASE_URL          GitHub releases base URL override
  KYLVER_API_URL                   GitHub latest release API URL override
  KYLVER_CARGO_PROFILE             Source build profile (release or release-fast)
  CARGO_TARGET_DIR                 Persistent Cargo build directory for --from-source
  KYLVER_SKIP_SUDO                 Set to 1 to run system commands without sudo
EOF
}

require_value() {
  local flag="$1"
  local remaining="$2"
  if [[ "${remaining}" -lt 2 ]]; then
    die "option ${flag} requires a value"
  fi
}

parse_args() {
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --dry-run)
        DRY_RUN=1
        shift
        ;;
      -y|--yes)
        ASSUME_YES=1
        shift
        ;;
      --target=*)
        TARGET_OVERRIDE="${1#--target=}"
        shift
        ;;
      --target)
        require_value "$1" "$#"
        TARGET_OVERRIDE="$2"
        shift 2
        ;;
      --from-source)
        FROM_SOURCE=1
        shift
        ;;
      --pkg=*)
        LOCAL_PKG_PATH="${1#--pkg=}"
        shift
        ;;
      --pkg)
        require_value "$1" "$#"
        LOCAL_PKG_PATH="$2"
        shift 2
        ;;
      --version=*)
        REQ_VERSION="${1#--version=}"
        shift
        ;;
      --version)
        require_value "$1" "$#"
        REQ_VERSION="$2"
        shift 2
        ;;
      --minimal)
        MINIMAL=1
        shift
        ;;
      --session-mode=*)
        SESSION_MODE="${1#--session-mode=}"
        shift
        ;;
      --session-mode)
        require_value "$1" "$#"
        SESSION_MODE="$2"
        shift 2
        ;;
      --uninstall)
        DO_UNINSTALL=1
        shift
        ;;
      --purge-config)
        PURGE_CONFIG=1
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
}

is_valid_version_tag() {
  [[ "$1" =~ ^v?[A-Za-z0-9][A-Za-z0-9._-]*$ ]]
}

strip_trailing_slashes() {
  local val="$1"
  while [[ "${val}" != "/" && "${val}" == */ ]]; do
    val="${val%/}"
  done
  printf '%s\n' "${val}"
}

validate_args() {
  if [[ -n "${TARGET_OVERRIDE}" ]]; then
    case "${TARGET_OVERRIDE}" in
      arch|omarchy) ;;
      *) die "invalid --target '${TARGET_OVERRIDE}' (expected 'arch' or 'omarchy')" ;;
    esac
  fi

  if [[ -n "${SESSION_MODE}" ]]; then
    case "${SESSION_MODE}" in
      autologin|picker|keep) ;;
      *) die "invalid --session-mode '${SESSION_MODE}' (expected 'autologin', 'picker', or 'keep')" ;;
    esac
  fi

  if [[ "${PURGE_CONFIG}" -eq 1 && "${DO_UNINSTALL}" -eq 0 ]]; then
    die "--purge-config requires --uninstall"
  fi

  if [[ "${DO_UNINSTALL}" -eq 1 && "${FROM_SOURCE}" -eq 1 ]]; then
    die "--from-source cannot be combined with --uninstall"
  fi

  if [[ -n "${LOCAL_PKG_PATH}" ]]; then
    if [[ "${DO_UNINSTALL}" -eq 1 ]]; then
      die "--pkg cannot be combined with --uninstall"
    fi
    if [[ "${FROM_SOURCE}" -eq 1 ]]; then
      die "--pkg cannot be combined with --from-source"
    fi
    if [[ -n "${REQ_VERSION}" ]]; then
      die "--pkg cannot be combined with --version"
    fi
    if [[ ! -f "${LOCAL_PKG_PATH}" ]]; then
      die "local package file not found: '${LOCAL_PKG_PATH}'"
    fi
  fi

  if [[ -n "${REQ_VERSION}" ]] && ! is_valid_version_tag "${REQ_VERSION}"; then
    die "invalid --version '${REQ_VERSION}'"
  fi
}

init_paths() {
  ROOT_PREFIX="${KYLVER_ROOT_PREFIX:-}"
  ROOT_PREFIX="${ROOT_PREFIX%/}"
  OS_RELEASE_PATH="${KYLVER_OS_RELEASE:-${ROOT_PREFIX}/etc/os-release}"
  USER_HOME="${KYLVER_USER_HOME:-${HOME:-}}"
  if [[ -n "${USER_HOME}" ]]; then
    USER_HOME="$(strip_trailing_slashes "${USER_HOME}")"
  fi
  if [[ -n "${KYLVER_CONFIG_DIR:-}" ]]; then
    CONFIG_DIR="$(strip_trailing_slashes "${KYLVER_CONFIG_DIR}")"
  elif [[ -n "${KYLVER_USER_HOME:-}" ]]; then
    CONFIG_DIR="${USER_HOME%/}/.config/kylver"
  elif [[ -n "${XDG_CONFIG_HOME:-}" ]]; then
    CONFIG_DIR="$(strip_trailing_slashes "${XDG_CONFIG_HOME}")/kylver"
  elif [[ -n "${USER_HOME}" ]]; then
    CONFIG_DIR="${USER_HOME%/}/.config/kylver"
  else
    CONFIG_DIR=""
  fi
  STATE_DIR="${KYLVER_STATE_DIR:-${ROOT_PREFIX}/var/lib/kylver-installer}"
  SDDM_BACKUP_DIR="${STATE_DIR}/sddm-backup"
  SDDM_MANIFEST="${SDDM_BACKUP_DIR}/manifest.tsv"
  GREETD_BACKUP_DIR="${STATE_DIR}/greetd-backup"
  GREETD_MANIFEST="${GREETD_BACKUP_DIR}/manifest.tsv"
  TARGET_USER="${KYLVER_TARGET_USER:-${SUDO_USER:-$(id -un)}}"
  HOST_ARCH="${KYLVER_ARCH:-$(uname -m)}"
  REPO="${KYLVER_REPO:-${KYLVER_DEFAULT_REPO}}"
  RELEASE_BASE_URL="${KYLVER_RELEASE_BASE_URL:-https://github.com/${REPO}/releases}"
  API_URL="${KYLVER_API_URL:-https://api.github.com/repos/${REPO}/releases/latest}"
  SKIP_SUDO="${KYLVER_SKIP_SUDO:-0}"
  LOCAL_REPO_ROOT="$(find_repo_root || true)"
}

sys_path() {
  printf '%s%s' "${ROOT_PREFIX}" "$1"
}

find_repo_root() {
  if [[ -n "${KYLVER_REPO_ROOT:-}" ]]; then
    if [[ -f "${KYLVER_REPO_ROOT}/Cargo.toml" && -f "${KYLVER_REPO_ROOT}/packaging/arch/PKGBUILD" ]]; then
      printf '%s\n' "${KYLVER_REPO_ROOT}"
      return 0
    fi
    return 1
  fi

  local src="${BASH_SOURCE[0]:-}"
  if [[ -n "${src}" && -f "${src}" ]]; then
    local dir
    dir="$(cd "$(dirname "${src}")" && pwd)"
    if [[ -f "${dir}/Cargo.toml" && -f "${dir}/packaging/arch/PKGBUILD" ]]; then
      printf '%s\n' "${dir}"
      return 0
    fi
  fi

  if [[ -f "${PWD}/Cargo.toml" && -f "${PWD}/packaging/arch/PKGBUILD" ]]; then
    printf '%s\n' "${PWD}"
    return 0
  fi
  return 1
}

run_priv() {
  if [[ "${SKIP_SUDO}" == "1" || "$(id -u)" -eq 0 ]]; then
    "$@"
  else
    command -v sudo >/dev/null 2>&1 || die "sudo is required to run: $*"
    sudo "$@"
  fi
}

run_as_target_user() {
  if [[ "${SKIP_SUDO}" == "1" || "$(id -un)" == "${TARGET_USER}" ]]; then
    "$@"
  elif [[ "$(id -u)" -eq 0 ]] && command -v runuser >/dev/null 2>&1; then
    runuser -u "${TARGET_USER}" -- "$@"
  elif [[ "$(id -u)" -eq 0 ]] && command -v sudo >/dev/null 2>&1; then
    sudo -u "${TARGET_USER}" "$@"
  else
    return 1
  fi
}

pkg_installed() {
  command -v pacman >/dev/null 2>&1 && pacman -Qq "$1" >/dev/null 2>&1
}

group_exists() {
  if [[ -n "${ROOT_PREFIX}" ]]; then
    local group_file
    group_file="$(sys_path /etc/group)"
    [[ -f "${group_file}" ]] && grep -q "^${1}:" "${group_file}"
    return $?
  fi
  if command -v getent >/dev/null 2>&1; then
    getent group "$1" >/dev/null 2>&1
  else
    local group_file
    group_file="$(sys_path /etc/group)"
    [[ -f "${group_file}" ]] && grep -q "^${1}:" "${group_file}"
  fi
}

user_in_group() {
  local user="$1"
  local group="$2"
  if [[ -n "${ROOT_PREFIX}" ]]; then
    local group_file members
    group_file="$(sys_path /etc/group)"
    [[ -f "${group_file}" ]] || return 1
    members="$(awk -F: -v g="${group}" '$1 == g { print $4; exit }' "${group_file}")"
    [[ ",${members}," == *",${user},"* ]]
    return $?
  fi
  local groups
  groups="$(id -nG "${user}" 2>/dev/null || true)"
  [[ " ${groups} " == *" ${group} "* ]]
}

unit_exists() {
  local unit="$1"
  local candidate
  for candidate in \
    "$(sys_path "/usr/lib/systemd/system/${unit}")" \
    "$(sys_path "/etc/systemd/system/${unit}")"; do
    if [[ -e "${candidate}" ]]; then
      return 0
    fi
  done
  if command -v systemctl >/dev/null 2>&1; then
    local state
    state="$(systemctl show -p LoadState --value "${unit}" 2>/dev/null || true)"
    [[ -n "${state}" && "${state}" != "not-found" ]]
    return $?
  fi
  return 1
}

unit_enabled() {
  local unit="$1"
  if [[ -n "${ROOT_PREFIX}" ]]; then
    local wants_dir hit
    for wants_dir in "${ROOT_PREFIX}/etc/systemd/system/"*.wants; do
      [[ -d "${wants_dir}" ]] || continue
      hit="${wants_dir}/${unit}"
      [[ -e "${hit}" || -L "${hit}" ]] && return 0
    done
    return 1
  fi
  command -v systemctl >/dev/null 2>&1 && systemctl is-enabled --quiet "${unit}" >/dev/null 2>&1
}

normalize_arch() {
  case "${HOST_ARCH}" in
    x86_64) HOST_ARCH="x86_64" ;;
    aarch64|arm64) HOST_ARCH="aarch64" ;;
    *)
      die "unsupported architecture '${HOST_ARCH}' (expected x86_64 or aarch64)"
      ;;
  esac
}

read_os_release_field() {
  local key="$1"
  local file="${OS_RELEASE_PATH}"
  [[ -r "${file}" ]] || return 0
  awk -F= -v k="${key}" '
    $1 == k {
      val = substr($0, length(k) + 2)
      gsub(/^["'\'']|["'\'']$/, "", val)
      print val
      exit
    }
  ' "${file}"
}

is_omarchy_detected() {
  local id
  id="$(read_os_release_field ID)"
  if [[ "${id}" == "omarchy" ]]; then
    TARGET_REASON="os-release ID=omarchy"
    return 0
  fi

  if [[ -f "$(sys_path /etc/sddm.conf.d/99-omarchy-login.conf)" ]]; then
    TARGET_REASON="found /etc/sddm.conf.d/99-omarchy-login.conf"
    return 0
  fi

  if [[ -d "$(sys_path /usr/share/omarchy)" ]]; then
    TARGET_REASON="found /usr/share/omarchy"
    return 0
  fi

  if [[ -n "${USER_HOME}" && -d "${USER_HOME}/.local/share/omarchy" ]]; then
    TARGET_REASON="found ~/.local/share/omarchy"
    return 0
  fi

  if pkg_installed omarchy-settings || pkg_installed omarchy; then
    TARGET_REASON="detected installed omarchy package"
    return 0
  fi

  return 1
}

detect_target() {
  if [[ -n "${TARGET_OVERRIDE}" ]]; then
    TARGET="${TARGET_OVERRIDE}"
    TARGET_REASON="explicit --target=${TARGET_OVERRIDE}"
    return 0
  fi

  local id id_like pretty
  id="$(read_os_release_field ID)"
  id_like="$(read_os_release_field ID_LIKE)"
  pretty="$(read_os_release_field PRETTY_NAME)"

  if is_omarchy_detected; then
    if [[ "${id}" == "omarchy" || "${id}" == "arch" || " ${id_like} " == *" arch "* || -f "$(sys_path /etc/arch-release)" ]]; then
      TARGET="omarchy"
      return 0
    fi
  fi

  if [[ "${id}" == "arch" || -f "$(sys_path /etc/arch-release)" ]]; then
    TARGET="arch"
    TARGET_REASON="os-release ID=${id:-arch} / /etc/arch-release"
    return 0
  fi

  die "unsupported distribution (${pretty:-${id:-unknown}}).
This installer supports Vanilla Arch Linux and Omarchy.
For other Linux distributions, follow the FHS staging instructions in README.md:
  mise run install-destdir -- --destdir /tmp/kylver-stage --prefix /usr
(Or pass --target=arch|omarchy to override detection.)"
}

detect_virt() {
  if command -v systemd-detect-virt >/dev/null 2>&1; then
    local virt
    virt="$(systemd-detect-virt 2>/dev/null || true)"
    if [[ -n "${virt}" && "${virt}" != "none" ]]; then
      printf '%s\n' "${virt}"
      return 0
    fi
  fi
  printf 'none\n'
}

add_unique_pkg() {
  local pkg="$1"
  local existing
  for existing in "${VULKAN_PKGS[@]:-}"; do
    [[ "${existing}" == "${pkg}" ]] && return 0
  done
  VULKAN_PKGS+=("${pkg}")
}

detect_gpu_vulkan() {
  VULKAN_PKGS=()
  DETECTED_IS_VM=0
  local virt pci_out="" vendor_file vendor="" saw_gpu=0

  virt="$(detect_virt)"
  if [[ "${virt}" != "none" ]]; then
    DETECTED_IS_VM=1
  fi

  if command -v lspci >/dev/null 2>&1; then
    pci_out="$(lspci 2>/dev/null | grep -iE 'vga|3d|display' || true)"
  fi

  if [[ -n "${pci_out}" ]]; then
    if grep -qiE 'amd|ati|radeon' <<< "${pci_out}"; then
      add_unique_pkg vulkan-radeon
      saw_gpu=1
    fi
    if grep -qiE 'intel' <<< "${pci_out}"; then
      add_unique_pkg vulkan-intel
      saw_gpu=1
    fi
    if grep -qiE 'nvidia' <<< "${pci_out}"; then
      add_unique_pkg nvidia-utils
      saw_gpu=1
    fi
    if grep -qiE 'virtio|red hat.*virtio|qemu' <<< "${pci_out}"; then
      add_unique_pkg vulkan-virtio
      add_unique_pkg vulkan-swrast
      DETECTED_IS_VM=1
      saw_gpu=1
    fi
  fi

  for vendor_file in "$(sys_path /sys/class/drm)"/card*/device/vendor; do
    [[ -r "${vendor_file}" ]] || continue
    vendor="$(tr '[:upper:]' '[:lower:]' < "${vendor_file}" | tr -d '[:space:]')"
    case "${vendor}" in
      0x1002) add_unique_pkg vulkan-radeon; saw_gpu=1 ;;
      0x8086) add_unique_pkg vulkan-intel; saw_gpu=1 ;;
      0x10de) add_unique_pkg nvidia-utils; saw_gpu=1 ;;
      0x1af4)
        add_unique_pkg vulkan-virtio
        add_unique_pkg vulkan-swrast
        DETECTED_IS_VM=1
        saw_gpu=1
        ;;
    esac
  done

  if [[ "${DETECTED_IS_VM}" -eq 1 ]]; then
    case "${virt}" in
      kvm|qemu)
        add_unique_pkg vulkan-virtio
        add_unique_pkg vulkan-swrast
        ;;
      *)
        [[ "${saw_gpu}" -eq 0 ]] && add_unique_pkg vulkan-swrast
        ;;
    esac
  elif [[ "${saw_gpu}" -eq 0 ]]; then
    add_unique_pkg vulkan-swrast
  fi

  if [[ "${DETECTED_IS_VM}" -eq 1 ]]; then
    GPU_SUMMARY="VM (${virt}); recommended Vulkan ICD: ${VULKAN_PKGS[*]}"
  elif [[ -n "${pci_out}" ]]; then
    GPU_SUMMARY="$(printf '%s' "${pci_out}" | head -n 1 | sed 's/^[0-9a-fA-F:.]* //'); recommended Vulkan ICD: ${VULKAN_PKGS[*]}"
  else
    GPU_SUMMARY="recommended Vulkan ICD: ${VULKAN_PKGS[*]}"
  fi
}

detect_enabled_dm() {
  EXISTING_DM=""
  local dm_link dm
  dm_link="$(sys_path /etc/systemd/system/display-manager.service)"
  if [[ -L "${dm_link}" ]]; then
    local target
    target="$(basename "$(readlink "${dm_link}")")"
    EXISTING_DM="${target%.service}"
    return 0
  fi

  for dm in "${KYLVER_DMS[@]}"; do
    if unit_enabled "${dm}.service"; then
      EXISTING_DM="${dm}"
      return 0
    fi
  done
}

# Interactive prompt helper that reads from /dev/tty only when the script itself is piped on stdin.
read_prompt() {
  local _rp_prompt="$1"
  local _rp_out_var="$2"
  local _rp_reply=""

  if [[ -t 0 ]]; then
    IFS= read -r -p "${_rp_prompt}" _rp_reply || true
  elif [[ -z "${BASH_SOURCE[0]:-}" ]]; then
    if [[ -r /dev/tty && -w /dev/tty ]]; then
      printf '%s' "${_rp_prompt}" > /dev/tty
      IFS= read -r _rp_reply < /dev/tty || true
    else
      return 1
    fi
  else
    printf '%s' "${_rp_prompt}"
    IFS= read -r _rp_reply || return 1
  fi
  printf -v "${_rp_out_var}" '%s' "${_rp_reply}"
  return 0
}

resolve_login_manager() {
  LOGIN_MANAGER=""
  if [[ "${EXISTING_DM}" == "greetd" || "${DM_CHOICE}" == "greetd" ]]; then
    LOGIN_MANAGER="greetd"
    return 0
  fi
  if [[ "${EXISTING_DM}" == "sddm" || "${DM_CHOICE}" == "sddm" ]]; then
    LOGIN_MANAGER="sddm"
    return 0
  fi
  if [[ -n "${EXISTING_DM}" ]]; then
    LOGIN_MANAGER="${EXISTING_DM}"
    return 0
  fi
  if [[ "${TARGET}" == "omarchy" ]]; then
    local greetd_conf
    greetd_conf="$(sys_path /etc/greetd/config.toml)"
    find_sddm_autologin_files
    if [[ -f "${greetd_conf}" && "${SDDM_CREATE_AUTOLOGIN}" -eq 1 ]]; then
      LOGIN_MANAGER="greetd"
    else
      LOGIN_MANAGER="sddm"
    fi
  fi
}

prompt_session_mode() {
  if [[ -n "${SESSION_MODE}" ]]; then
    EFFECTIVE_SESSION_MODE="${SESSION_MODE}"
    return 0
  fi

  if [[ "${ASSUME_YES}" -eq 1 || "${DRY_RUN}" -eq 1 ]]; then
    if [[ "${DM_CHOICE}" == "greetd" ]]; then
      EFFECTIVE_SESSION_MODE="picker"
    else
      EFFECTIVE_SESSION_MODE="keep"
    fi
    return 0
  fi

  local choice=""
  info ""
  if [[ "${LOGIN_MANAGER}" == "greetd" ]]; then
    info "greetd session handoff:"
    info "  1) autologin  Back up /etc/greetd/config.toml and autologin into Kylver"
    info "  2) picker     Back up /etc/greetd/config.toml and configure an interactive greeter"
    info "  3) keep       Leave /etc/greetd/config.toml untouched"
  else
    info "Omarchy SDDM session handoff:"
    info "  1) autologin  Back up SDDM config and set Session=kylver.desktop"
    info "  2) picker     Back up and disable autologin so SDDM shows both Kylver and Omarchy"
    info "  3) keep       Leave SDDM untouched (switch sessions manually)"
  fi
  if ! read_prompt "Choose session mode [1/2/3] (default: 3 keep): " choice; then
    warn "non-interactive session; defaulting to --session-mode=keep"
    EFFECTIVE_SESSION_MODE="keep"
    return 0
  fi

  case "${choice}" in
    1|autologin) EFFECTIVE_SESSION_MODE="autologin" ;;
    2|picker) EFFECTIVE_SESSION_MODE="picker" ;;
    3|keep|"") EFFECTIVE_SESSION_MODE="keep" ;;
    *) die "invalid session mode selection '${choice}'" ;;
  esac
}

prompt_dm_choice() {
  DM_CHOICE=""
  if [[ -n "${EXISTING_DM}" ]]; then
    return 0
  fi

  if [[ "${ASSUME_YES}" -eq 1 || "${DRY_RUN}" -eq 1 || "${MINIMAL}" -eq 1 ]]; then
    DM_CHOICE="tty"
    return 0
  fi

  local choice=""
  info ""
  info "No enabled display manager was detected."
  info "  1) sddm    Install and enable SDDM"
  info "  2) greetd  Install and enable greetd"
  info "  3) tty     Keep TTY launch (kylver --session)"
  if ! read_prompt "Choose login setup [1/2/3] (default: 3 tty): " choice; then
    DM_CHOICE="tty"
    return 0
  fi

  case "${choice}" in
    1|sddm) DM_CHOICE="sddm" ;;
    2|greetd) DM_CHOICE="greetd" ;;
    3|tty|"") DM_CHOICE="tty" ;;
    *) die "invalid display manager selection '${choice}'" ;;
  esac
}

sddm_file_has_autologin() {
  local file="$1"
  [[ -f "${file}" ]] || return 1
  awk '
    /^[[:space:]]*\[Autologin\][[:space:]]*$/ { found = 1; exit }
    END { exit(found ? 0 : 1) }
  ' "${file}"
}

sddm_list_contains() {
  local needle="$1"
  local item
  for item in "${SDDM_AUTOLOGIN_FILES[@]:-}"; do
    [[ "${item}" == "${needle}" ]] && return 0
  done
  return 1
}

find_sddm_autologin_files() {
  SDDM_AUTOLOGIN_FILES=()
  SDDM_CREATE_AUTOLOGIN=0

  local sddm_main sddm_dir file kind rel backup_rel abs backup_file
  sddm_main="$(sys_path /etc/sddm.conf)"
  sddm_dir="$(sys_path /etc/sddm.conf.d)"

  if sddm_file_has_autologin "${sddm_main}"; then
    SDDM_AUTOLOGIN_FILES+=("${sddm_main}")
  fi

  if [[ -d "${sddm_dir}" ]]; then
    while IFS= read -r file; do
      [[ -n "${file}" ]] || continue
      if sddm_file_has_autologin "${file}"; then
        SDDM_AUTOLOGIN_FILES+=("${file}")
      fi
    done < <(LC_ALL=C find "${sddm_dir}" -maxdepth 1 -type f -name '*.conf' | LC_ALL=C sort)
  fi

  # Include files whose active [Autologin] section was previously disabled by picker mode.
  if [[ -f "${SDDM_MANIFEST}" ]]; then
    while IFS=$'\t' read -r kind rel backup_rel; do
      [[ "${kind}" == "modified" ]] || continue
      abs="$(sys_path "${rel}")"
      backup_file="${SDDM_BACKUP_DIR}/${backup_rel}"
      if sddm_file_has_autologin "${backup_file}" && ! sddm_list_contains "${abs}"; then
        SDDM_AUTOLOGIN_FILES+=("${abs}")
      fi
    done < "${SDDM_MANIFEST}"
  fi

  if [[ "${#SDDM_AUTOLOGIN_FILES[@]}" -eq 0 ]]; then
    SDDM_CREATE_AUTOLOGIN=1
  fi
}

sddm_rel_path() {
  local abs="$1"
  if [[ -n "${ROOT_PREFIX}" && "${abs}" == "${ROOT_PREFIX}"/* ]]; then
    printf '%s\n' "${abs#"${ROOT_PREFIX}"}"
  else
    printf '%s\n' "${abs}"
  fi
}

sddm_manifest_has() {
  local rel="$1"
  [[ -f "${SDDM_MANIFEST}" ]] || return 1
  awk -F'\t' -v target="${rel}" '$2 == target { found = 1; exit } END { exit(found ? 0 : 1) }' "${SDDM_MANIFEST}"
}

sddm_backup_path_for() {
  local rel="$1"
  printf '%s/files%s' "${SDDM_BACKUP_DIR}" "${rel}"
}

backup_sddm_file_once() {
  local abs="$1"
  local rel backup_file
  rel="$(sddm_rel_path "${abs}")"

  if sddm_manifest_has "${rel}"; then
    return 0
  fi

  backup_file="$(sddm_backup_path_for "${rel}")"
  run_priv mkdir -p "${SDDM_BACKUP_DIR}"
  if [[ -f "${abs}" ]]; then
    run_priv mkdir -p "$(dirname "${backup_file}")"
    run_priv cp -a "${abs}" "${backup_file}"
    printf 'modified\t%s\t%s\n' "${rel}" "files${rel}" | run_priv tee -a "${SDDM_MANIFEST}" >/dev/null
  else
    printf 'created\t%s\t-\n' "${rel}" | run_priv tee -a "${SDDM_MANIFEST}" >/dev/null
  fi
}

render_sddm_autologin() {
  local src="$1"
  local user="$2"
  awk -v default_user="${user}" '
    function flush_missing() {
      if (in_auto) {
        if (!saw_user) print "User=" default_user
        if (!saw_session) print "Session=kylver.desktop"
      }
    }
    /^[[:space:]]*\[[^]]+\][[:space:]]*$/ {
      if (in_auto) flush_missing()
      if ($0 ~ /^[[:space:]]*\[Autologin\][[:space:]]*$/) {
        in_auto = 1
        saw_section = 1
        saw_user = 0
        saw_session = 0
      } else {
        in_auto = 0
      }
      print
      next
    }
    in_auto && /^[[:space:]]*Session[[:space:]]*=/ {
      print "Session=kylver.desktop"
      saw_session = 1
      next
    }
    in_auto && /^[[:space:]]*User[[:space:]]*=/ {
      saw_user = 1
      print
      next
    }
    { print }
    END {
      if (in_auto) {
        flush_missing()
      } else if (!saw_section) {
        print ""
        print "[Autologin]"
        print "User=" default_user
        print "Session=kylver.desktop"
      }
    }
  ' "${src}"
}

render_sddm_picker() {
  local src="$1"
  awk '
    /^[[:space:]]*\[Autologin\][[:space:]]*$/ {
      in_auto = 1
      print "# disabled-by-kylver: " $0
      next
    }
    /^[[:space:]]*\[[^]]+\][[:space:]]*$/ {
      in_auto = 0
      print
      next
    }
    in_auto && /^[[:space:]]*[^#[:space:]]/ {
      print "# disabled-by-kylver: " $0
      next
    }
    { print }
  ' "${src}"
}

write_sddm_file() {
  local dst="$1"
  local tmp="$2"
  run_priv mkdir -p "$(dirname "${dst}")"
  run_priv install -m 0644 "${tmp}" "${dst}"
}

apply_sddm_mode() {
  if [[ "${TARGET}" != "omarchy" || "${LOGIN_MANAGER}" != "sddm" ]]; then
    return 0
  fi

  case "${EFFECTIVE_SESSION_MODE}" in
    keep)
      info "Leaving SDDM configuration untouched (--session-mode=keep)."
      info "To switch manually, select 'Kylver' on the SDDM login screen or edit /etc/sddm.conf.d/autologin.conf."
      return 0
      ;;
    autologin)
      section "Configuring Omarchy SDDM autologin for Kylver"
      if [[ "${SDDM_CREATE_AUTOLOGIN}" -eq 1 ]]; then
        local new_conf rendered
        new_conf="$(sys_path /etc/sddm.conf.d/99-kylver-autologin.conf)"
        backup_sddm_file_once "${new_conf}"
        rendered="${WORK_TMP}/99-kylver-autologin.conf"
        printf '[Autologin]\nUser=%s\nSession=kylver.desktop\n' "${TARGET_USER}" > "${rendered}"
        write_sddm_file "${new_conf}" "${rendered}"
        info "Created ${new_conf} (backed up state in ${SDDM_MANIFEST})."
      else
        local file rel backup_file src rendered
        for file in "${SDDM_AUTOLOGIN_FILES[@]}"; do
          backup_sddm_file_once "${file}"
          rel="$(sddm_rel_path "${file}")"
          backup_file="$(sddm_backup_path_for "${rel}")"
          src="${file}"
          [[ -f "${backup_file}" ]] && src="${backup_file}"
          rendered="${WORK_TMP}/sddm-$(basename "${file}").tmp"
          render_sddm_autologin "${src}" "${TARGET_USER}" > "${rendered}"
          write_sddm_file "${file}" "${rendered}"
          info "Updated ${file} to Session=kylver.desktop (original preserved at ${backup_file})."
        done
      fi
      info "Note: omarchy-settings package upgrades may modify /etc/sddm.conf.d/*."
      ;;
    picker)
      section "Configuring Omarchy SDDM session picker"
      if [[ "${SDDM_CREATE_AUTOLOGIN}" -eq 1 ]]; then
        info "No active [Autologin] section found in SDDM configs; picker mode is already active."
        return 0
      fi
      local file rel backup_file src rendered
      for file in "${SDDM_AUTOLOGIN_FILES[@]}"; do
        backup_sddm_file_once "${file}"
        rel="$(sddm_rel_path "${file}")"
        backup_file="$(sddm_backup_path_for "${rel}")"
        src="${file}"
        [[ -f "${backup_file}" ]] && src="${backup_file}"
        rendered="${WORK_TMP}/sddm-$(basename "${file}").tmp"
        render_sddm_picker "${src}" > "${rendered}"
        write_sddm_file "${file}" "${rendered}"
        info "Disabled [Autologin] in ${file} (original preserved at ${backup_file})."
      done
      info "SDDM will now present both Kylver and Omarchy sessions."
      ;;
  esac
}

restore_sddm_backups() {
  if [[ ! -f "${SDDM_MANIFEST}" ]]; then
    info "No Omarchy SDDM backups found at ${SDDM_MANIFEST}."
    return 0
  fi

  section "Restoring backed-up SDDM configuration"
  local kind rel backup_rel abs backup_file
  while IFS=$'\t' read -r kind rel backup_rel; do
    [[ -n "${kind}" ]] || continue
    abs="$(sys_path "${rel}")"
    case "${kind}" in
      modified)
        backup_file="${SDDM_BACKUP_DIR}/${backup_rel}"
        if [[ -f "${backup_file}" ]]; then
          run_priv mkdir -p "$(dirname "${abs}")"
          run_priv cp -a "${backup_file}" "${abs}"
          info "Restored ${abs}"
        else
          warn "backup file missing for ${abs}: ${backup_file}"
        fi
        ;;
      created)
        if [[ -f "${abs}" ]]; then
          run_priv rm -f "${abs}"
          info "Removed installer-created ${abs}"
        fi
        ;;
      *)
        warn "unknown backup manifest entry kind '${kind}' for ${rel}"
        ;;
    esac
  done < "${SDDM_MANIFEST}"

  run_priv rm -rf "${SDDM_BACKUP_DIR}"
  if [[ -d "${STATE_DIR}" ]]; then
    run_priv rmdir "${STATE_DIR}" 2>/dev/null || true
  fi
}

greetd_manifest_has() {
  local rel="$1"
  [[ -f "${GREETD_MANIFEST}" ]] || return 1
  awk -F'\t' -v target="${rel}" '$2 == target { found = 1; exit } END { exit(found ? 0 : 1) }' "${GREETD_MANIFEST}"
}

greetd_backup_path_for() {
  local rel="$1"
  printf '%s/files%s' "${GREETD_BACKUP_DIR}" "${rel}"
}

backup_greetd_file_once() {
  local abs="$1"
  local rel backup_file
  rel="$(sddm_rel_path "${abs}")"

  if greetd_manifest_has "${rel}"; then
    return 0
  fi

  backup_file="$(greetd_backup_path_for "${rel}")"
  run_priv mkdir -p "${GREETD_BACKUP_DIR}"
  if [[ -f "${abs}" ]]; then
    run_priv mkdir -p "$(dirname "${backup_file}")"
    run_priv cp -a "${abs}" "${backup_file}"
    printf 'modified\t%s\t%s\n' "${rel}" "files${rel}" | run_priv tee -a "${GREETD_MANIFEST}" >/dev/null
  else
    printf 'created\t%s\t-\n' "${rel}" | run_priv tee -a "${GREETD_MANIFEST}" >/dev/null
  fi
}

greetd_greeter_command() {
  if pkg_planned_or_installed greetd-tuigreet || [[ -x "$(sys_path /usr/bin/tuigreet)" ]]; then
    printf '%s\n' "tuigreet --time --sessions /usr/share/wayland-sessions --cmd '/usr/bin/kylver --session'"
  else
    printf '%s\n' "agreety --cmd '/usr/bin/kylver --session'"
  fi
}

render_greetd_config() {
  local mode="$1"
  local user="$2"
  local greeter_cmd
  greeter_cmd="$(greetd_greeter_command)"

  cat <<EOF
# Configured by kylver-de installer (${mode}).
# Restore previous configuration with: ./install.sh --uninstall
EOF
  if [[ "${TARGET}" == "omarchy" ]]; then
    cat <<EOF
# Or restore Omarchy's default login with: sudo omarchy-system-login ${user} --autologin
EOF
  fi
  cat <<EOF

[terminal]
vt = 1
EOF
  if [[ "${mode}" == "autologin" ]]; then
    cat <<EOF

[initial_session]
command = "systemd-cat --identifier=kylver-session /usr/bin/kylver --session"
user = "${user}"
EOF
  fi
  cat <<EOF

[default_session]
command = "${greeter_cmd}"
user = "greeter"
EOF
}

apply_greetd_mode() {
  if [[ "${LOGIN_MANAGER}" != "greetd" ]]; then
    return 0
  fi

  local conf rendered backup_file
  conf="$(sys_path /etc/greetd/config.toml)"
  backup_file="$(greetd_backup_path_for /etc/greetd/config.toml)"

  case "${EFFECTIVE_SESSION_MODE}" in
    keep)
      info "Leaving greetd configuration untouched (--session-mode=keep)."
      info "To launch Kylver via greetd, re-run with --session-mode=autologin or --session-mode=picker."
      return 0
      ;;
    autologin)
      section "Configuring greetd autologin for Kylver"
      backup_greetd_file_once "${conf}"
      rendered="${WORK_TMP}/greetd-config.toml"
      render_greetd_config "autologin" "${TARGET_USER}" > "${rendered}"
      write_sddm_file "${conf}" "${rendered}"
      if [[ -f "${backup_file}" ]]; then
        info "Updated ${conf} to autologin Kylver (original preserved at ${backup_file})."
      else
        info "Created ${conf} to autologin Kylver (tracked in ${GREETD_MANIFEST})."
      fi
      ;;
    picker)
      section "Configuring greetd interactive greeter for Kylver"
      backup_greetd_file_once "${conf}"
      rendered="${WORK_TMP}/greetd-config.toml"
      render_greetd_config "picker" "${TARGET_USER}" > "${rendered}"
      write_sddm_file "${conf}" "${rendered}"
      if [[ -f "${backup_file}" ]]; then
        info "Updated ${conf} for interactive greeter (original preserved at ${backup_file})."
      else
        info "Created ${conf} for interactive greeter (tracked in ${GREETD_MANIFEST})."
      fi
      ;;
  esac

  if [[ "${TARGET}" == "omarchy" ]]; then
    info "Note: omarchy-system-login or omarchy updates may overwrite /etc/greetd/config.toml."
  fi
}

restore_greetd_backups() {
  if [[ ! -f "${GREETD_MANIFEST}" ]]; then
    info "No greetd backups found at ${GREETD_MANIFEST}."
    return 0
  fi

  section "Restoring backed-up greetd configuration"
  local kind rel backup_rel abs backup_file
  while IFS=$'\t' read -r kind rel backup_rel; do
    [[ -n "${kind}" ]] || continue
    abs="$(sys_path "${rel}")"
    case "${kind}" in
      modified)
        backup_file="${GREETD_BACKUP_DIR}/${backup_rel}"
        if [[ -f "${backup_file}" ]]; then
          run_priv mkdir -p "$(dirname "${abs}")"
          run_priv cp -a "${backup_file}" "${abs}"
          info "Restored ${abs}"
        else
          warn "backup file missing for ${abs}: ${backup_file}"
        fi
        ;;
      created)
        if [[ -f "${abs}" ]]; then
          run_priv rm -f "${abs}"
          info "Removed installer-created ${abs}"
        fi
        ;;
      *)
        warn "unknown backup manifest entry kind '${kind}' for ${rel}"
        ;;
    esac
  done < "${GREETD_MANIFEST}"

  run_priv rm -rf "${GREETD_BACKUP_DIR}"
  if [[ -d "${STATE_DIR}" ]]; then
    run_priv rmdir "${STATE_DIR}" 2>/dev/null || true
  fi
}

check_omarchy_coexistence() {
  local kylver_portal hypr_portal user_portal daemon
  kylver_portal="$(sys_path /usr/share/xdg-desktop-portal/kylver-portals.conf)"
  hypr_portal="$(sys_path /usr/share/xdg-desktop-portal/hyprland-portals.conf)"
  user_portal="${USER_HOME}/.config/xdg-desktop-portal/portals.conf"

  if [[ -f "${kylver_portal}" ]]; then
    info "Portal config present: ${kylver_portal} (scoped to kylver session)."
  else
    info "Portal config will be provided by kylver-de at /usr/share/xdg-desktop-portal/kylver-portals.conf."
  fi

  if [[ -f "${hypr_portal}" ]]; then
    info "Omarchy Hyprland portal config preserved: ${hypr_portal}."
  fi

  if [[ -n "${USER_HOME}" && -f "${user_portal}" ]]; then
    warn "Found generic ${user_portal}; it may override kylver-portals.conf and hyprland-portals.conf."
  fi

  for daemon in mako swaync dunst; do
    if command -v "${daemon}" >/dev/null 2>&1; then
      info "Existing notification daemon detected (${daemon}); left intact for Omarchy/Hyprland."
    fi
  done
}

compute_arch_packages() {
  PLANNED_PKGS=()
  SKIPPED_PKGS=()

  if [[ "${TARGET}" == "omarchy" ]]; then
    local pkg
    for pkg in "${VULKAN_PKGS[@]}"; do
      if pkg_installed "${pkg}"; then
        SKIPPED_PKGS+=("${pkg}")
      fi
    done
    if [[ "${LOGIN_MANAGER}" == "greetd" && "${EFFECTIVE_SESSION_MODE}" == "picker" ]]; then
      if pkg_installed greetd-tuigreet; then
        SKIPPED_PKGS+=(greetd-tuigreet)
      else
        PLANNED_PKGS+=(greetd-tuigreet)
      fi
    fi
    return 0
  fi

  local pkg
  for pkg in "${VULKAN_PKGS[@]}"; do
    if pkg_installed "${pkg}"; then
      SKIPPED_PKGS+=("${pkg}")
    else
      PLANNED_PKGS+=("${pkg}")
    fi
  done

  if [[ "${MINIMAL}" -eq 0 ]]; then
    for pkg in "${KYLVER_DESKTOP_PACKAGES[@]}"; do
      if pkg_installed "${pkg}"; then
        SKIPPED_PKGS+=("${pkg}")
      else
        PLANNED_PKGS+=("${pkg}")
      fi
    done
    if [[ "${DETECTED_IS_VM}" -eq 0 ]]; then
      if pkg_installed ddcutil; then
        SKIPPED_PKGS+=(ddcutil)
      else
        PLANNED_PKGS+=(ddcutil)
      fi
    fi
  fi

  if [[ "${DM_CHOICE}" == "sddm" || "${DM_CHOICE}" == "greetd" ]]; then
    if ! pkg_installed "${DM_CHOICE}"; then
      PLANNED_PKGS+=("${DM_CHOICE}")
    fi
  fi

  if [[ "${LOGIN_MANAGER}" == "greetd" && "${EFFECTIVE_SESSION_MODE}" == "picker" ]]; then
    if pkg_installed greetd-tuigreet; then
      SKIPPED_PKGS+=(greetd-tuigreet)
    else
      PLANNED_PKGS+=(greetd-tuigreet)
    fi
  fi
}

pkg_planned_or_installed() {
  local needle="$1"
  local pkg
  if pkg_installed "${needle}"; then
    return 0
  fi
  for pkg in "${PLANNED_PKGS[@]:-}"; do
    [[ "${pkg}" == "${needle}" ]] && return 0
  done
  return 1
}

compute_user_groups() {
  PLANNED_GROUPS=()
  local g candidates=(seat video input)
  if [[ "${TARGET}" == "arch" ]] && pkg_planned_or_installed ddcutil; then
    candidates+=(i2c)
  fi

  for g in "${candidates[@]}"; do
    if ! user_in_group "${TARGET_USER}" "${g}"; then
      PLANNED_GROUPS+=("${g}")
    fi
  done
}

compute_services() {
  PLANNED_SERVICES=()
  ENABLE_SEATD_NOTE=0

  if [[ "${TARGET}" == "arch" ]]; then
    if pkg_planned_or_installed networkmanager && ! unit_enabled NetworkManager.service; then
      PLANNED_SERVICES+=(NetworkManager.service)
    fi
    if pkg_planned_or_installed bluez && ! unit_enabled bluetooth.service; then
      PLANNED_SERVICES+=(bluetooth.service)
    fi
    if pkg_planned_or_installed power-profiles-daemon && ! unit_enabled power-profiles-daemon.service; then
      PLANNED_SERVICES+=(power-profiles-daemon.service)
    fi
  fi

  if [[ "${DM_CHOICE}" == "sddm" || "${DM_CHOICE}" == "greetd" ]]; then
    PLANNED_SERVICES+=("${DM_CHOICE}.service")
  fi

  if ! unit_enabled seatd.service; then
    if command -v systemctl >/dev/null 2>&1 && systemctl is-active --quiet systemd-logind.service >/dev/null 2>&1; then
      ENABLE_SEATD_NOTE=1
    elif [[ -z "${ROOT_PREFIX}" ]] && unit_exists seatd.service; then
      ENABLE_SEATD_NOTE=1
    fi
  fi
}

normalize_version_tag() {
  local raw="$1"
  if [[ "${raw}" == v* ]]; then
    printf '%s\n' "${raw}"
  else
    printf 'v%s\n' "${raw}"
  fi
}

fetch_latest_version_tag() {
  command -v curl >/dev/null 2>&1 || die "curl is required to fetch prebuilt releases"
  local tag=""
  local json
  json="$(curl -fsSL "${API_URL}" 2>/dev/null || true)"
  if [[ -n "${json}" ]]; then
    if command -v jq >/dev/null 2>&1; then
      tag="$(printf '%s' "${json}" | jq -r '.tag_name // empty' 2>/dev/null || true)"
    else
      tag="$(printf '%s' "${json}" | grep -oE '"tag_name"[[:space:]]*:[[:space:]]*"[^"]*"' | head -n 1 | sed -nE 's/.*"tag_name"[[:space:]]*:[[:space:]]*"([^"]*)".*/\1/p')"
    fi
  fi
  if [[ -z "${tag}" || "${tag}" == "null" ]] || ! is_valid_version_tag "${tag}"; then
    return 1
  fi
  printf '%s\n' "${tag}"
}

verify_sha256_file() {
  local sums_file="$1"
  local pkg_name="$2"
  local pkg_path="$3"

  local expected actual
  expected="$(awk -v name="${pkg_name}" '$2 == name || $2 == ("*" name) { print $1; exit }' "${sums_file}")"
  if [[ -z "${expected}" || ! "${expected}" =~ ^[0-9a-fA-F]{64}$ ]]; then
    die "missing or invalid SHA-256 entry for ${pkg_name} in SHA256SUMS"
  fi

  actual="$(sha256sum "${pkg_path}" | awk '{ print $1 }')"
  if [[ "${actual,,}" != "${expected,,}" ]]; then
    die "SHA-256 verification failed for ${pkg_name} (expected ${expected}, got ${actual})"
  fi
}

offer_from_source_fallback() {
  local reason="$1"
  warn "${reason}"
  if [[ "${ASSUME_YES}" -eq 1 ]]; then
    die "prebuilt release artifact unavailable; re-run with --from-source to build locally"
  fi

  local reply=""
  if ! read_prompt "Build and install from source instead? [y/N]: " reply; then
    die "prebuilt release artifact unavailable; re-run with --from-source to build locally"
  fi
  case "${reply}" in
    y|Y|yes|YES)
      FROM_SOURCE=1
      return 0
      ;;
    *)
      die "aborted (re-run with --from-source to build locally)"
      ;;
  esac
}

download_prebuilt_pkg() {
  command -v curl >/dev/null 2>&1 || die "curl is required to download prebuilt releases"
  command -v sha256sum >/dev/null 2>&1 || die "sha256sum is required to verify release integrity"

  local tag sums_file pkg_name pkg_path
  if [[ -n "${REQ_VERSION}" ]]; then
    tag="$(normalize_version_tag "${REQ_VERSION}")"
  else
    if ! tag="$(fetch_latest_version_tag)"; then
      offer_from_source_fallback "Could not determine latest prebuilt release from ${API_URL}."
      return 1
    fi
  fi

  sums_file="${WORK_TMP}/SHA256SUMS"
  if ! curl -fsSL "${RELEASE_BASE_URL}/download/${tag}/SHA256SUMS" -o "${sums_file}"; then
    offer_from_source_fallback "No SHA256SUMS release asset found for ${tag} (${HOST_ARCH})."
    return 1
  fi

  pkg_name="$(awk -v arch="${HOST_ARCH}" '
    {
      name = $2
      sub(/^\*/, "", name)
      if (name ~ ("^kylver-de-[A-Za-z0-9._-]+-" arch "\\.pkg\\.tar\\.zst$") && name !~ /debug/) {
        print name
        exit
      }
    }
  ' "${sums_file}")"

  if [[ -z "${pkg_name}" ]]; then
    offer_from_source_fallback "No prebuilt ${HOST_ARCH} Arch package found in SHA256SUMS for ${tag}."
    return 1
  fi

  pkg_path="${WORK_TMP}/${pkg_name}"
  info "Downloading ${pkg_name} (${tag})..."
  if ! curl -fsSL "${RELEASE_BASE_URL}/download/${tag}/${pkg_name}" -o "${pkg_path}"; then
    offer_from_source_fallback "Failed to download ${pkg_name} for ${tag}."
    return 1
  fi

  info "Verifying SHA-256 checksum for ${pkg_name}..."
  verify_sha256_file "${sums_file}" "${pkg_name}" "${pkg_path}"
  info "Checksum verified."
  ACQUIRED_PKG_PATH="${pkg_path}"
}

build_from_source_pkg() {
  local src_root="${LOCAL_REPO_ROOT}"
  if [[ -z "${src_root}" ]]; then
    command -v git >/dev/null 2>&1 || die "git is required for --from-source outside a local checkout"
    src_root="${WORK_TMP}/kylver-de-src"
    local clone_args=(--depth 1)
    if [[ -n "${REQ_VERSION}" ]]; then
      clone_args+=(--branch "$(normalize_version_tag "${REQ_VERSION}")")
    fi
    info "Cloning https://github.com/${REPO}.git for --from-source build..."
    git clone "${clone_args[@]}" "https://github.com/${REPO}.git" "${src_root}"
  fi

  command -v makepkg >/dev/null 2>&1 || die "makepkg is required for --from-source"
  local out_dir="${CARGO_TARGET_DIR:-${src_root}/target}/arch-pkg"
  local xtask_args=(
    cargo run --manifest-path "${src_root}/Cargo.toml" -p xtask --
    pkg-arch --makepkg --out-dir "${out_dir}" --repo-name kylver-local
  )
  if [[ "${KYLVER_CARGO_PROFILE:-release}" == "release-fast" ]]; then
    xtask_args+=(--fast)
  fi

  if command -v cargo >/dev/null 2>&1 && [[ -d "${src_root}/crates/xtask" ]]; then
    info "Building Arch package via xtask pkg-arch (output: ${out_dir})..."
    "${xtask_args[@]}"
  else
    die "cargo and crates/xtask are required to build from checkout ${src_root}"
  fi

  local built_pkg
  built_pkg="$(
    find "${out_dir}" -maxdepth 1 -type f \
      -name "kylver-de-*-${HOST_ARCH}.pkg.tar.*" \
      ! -name '*.sig' \
      ! -name 'kylver-de-debug-*' \
      -printf '%T@ %p\n' \
    | sort -k1,1n -k2,2V \
    | tail -n 1 \
    | cut -d' ' -f2-
  )"
  [[ -n "${built_pkg}" ]] || die "expected built package in ${out_dir} for ${HOST_ARCH}, found none"
  ACQUIRED_PKG_PATH="${built_pkg}"
}

acquire_package() {
  ACQUIRED_PKG_PATH=""
  if [[ -n "${LOCAL_PKG_PATH}" ]]; then
    ACQUIRED_PKG_PATH="${LOCAL_PKG_PATH}"
    return 0
  fi
  if [[ "${FROM_SOURCE}" -eq 0 ]]; then
    if download_prebuilt_pkg; then
      return 0
    fi
    if [[ "${FROM_SOURCE}" -eq 0 ]]; then
      die "failed to acquire prebuilt package"
    fi
  fi

  build_from_source_pkg
}

describe_login_manager_plan() {
  if [[ "${LOGIN_MANAGER}" == "greetd" ]]; then
    local greetd_conf
    greetd_conf="$(sys_path /etc/greetd/config.toml)"
    info "  greetd mode    : ${EFFECTIVE_SESSION_MODE}"
    case "${EFFECTIVE_SESSION_MODE}" in
      keep)
        info "  greetd config  : untouched"
        ;;
      autologin)
        info "  greetd config  : backup + write autologin for ${TARGET_USER} in ${greetd_conf}"
        info "  greetd backup  : ${GREETD_BACKUP_DIR}"
        if [[ "${TARGET}" == "omarchy" ]]; then
          info "  Note           : omarchy-system-login or omarchy updates may overwrite /etc/greetd/config.toml"
        fi
        ;;
      picker)
        info "  greetd config  : backup + write interactive greeter in ${greetd_conf}"
        info "  greetd backup  : ${GREETD_BACKUP_DIR}"
        if [[ "${TARGET}" == "omarchy" ]]; then
          info "  Note           : omarchy-system-login or omarchy updates may overwrite /etc/greetd/config.toml"
        fi
        ;;
    esac
    return 0
  fi

  if [[ "${TARGET}" != "omarchy" || "${LOGIN_MANAGER}" != "sddm" ]]; then
    return 0
  fi

  info "  SDDM mode      : ${EFFECTIVE_SESSION_MODE}"
  case "${EFFECTIVE_SESSION_MODE}" in
    keep)
      info "  SDDM files     : untouched"
      ;;
    autologin)
      if [[ "${SDDM_CREATE_AUTOLOGIN}" -eq 1 ]]; then
        info "  SDDM files     : create $(sys_path /etc/sddm.conf.d/99-kylver-autologin.conf)"
      else
        info "  SDDM files     : backup + set Session=kylver.desktop in: ${SDDM_AUTOLOGIN_FILES[*]}"
      fi
      info "  SDDM backup dir: ${SDDM_BACKUP_DIR}"
      info "  Note           : omarchy-settings upgrades may modify SDDM drop-ins"
      ;;
    picker)
      if [[ "${SDDM_CREATE_AUTOLOGIN}" -eq 1 ]]; then
        info "  SDDM files     : no [Autologin] drop-in found (picker already active)"
      else
        info "  SDDM files     : backup + disable [Autologin] in: ${SDDM_AUTOLOGIN_FILES[*]}"
        info "  SDDM backup dir: ${SDDM_BACKUP_DIR}"
      fi
      ;;
  esac
}

print_install_plan() {
  section "Kylver DE installation plan"
  info "  Target profile : ${TARGET} (${TARGET_REASON})"
  info "  Architecture   : ${HOST_ARCH}"
  info "  Target user    : ${TARGET_USER}"
  info "  GPU / Vulkan   : ${GPU_SUMMARY}"
  if [[ -n "${LOCAL_PKG_PATH}" ]]; then
    info "  Package source : --pkg (${LOCAL_PKG_PATH})"
  elif [[ "${FROM_SOURCE}" -eq 1 ]]; then
    if [[ -n "${LOCAL_REPO_ROOT}" ]]; then
      info "  Package source : --from-source (local checkout: ${LOCAL_REPO_ROOT})"
    else
      info "  Package source : --from-source (clone ${REPO}${REQ_VERSION:+ @ ${REQ_VERSION}})"
    fi
  else
    info "  Package source : prebuilt GitHub Release (${REPO}${REQ_VERSION:+, tag ${REQ_VERSION}})"
  fi

  if [[ "${#PLANNED_PKGS[@]}" -gt 0 ]]; then
    info "  Packages add   : ${PLANNED_PKGS[*]}"
  else
    info "  Packages add   : none (beyond kylver-de)"
  fi
  if [[ "${TARGET}" == "arch" && "${MINIMAL}" -eq 1 ]]; then
    info "  Minimal mode   : skipping recommended desktop stack packages"
  fi
  if [[ "${#SKIPPED_PKGS[@]}" -gt 0 ]]; then
    info "  Already present: ${SKIPPED_PKGS[*]}"
  fi
  if [[ "${#PLANNED_GROUPS[@]}" -gt 0 ]]; then
    info "  User groups    : add ${TARGET_USER} to ${PLANNED_GROUPS[*]} (effective next login)"
  else
    info "  User groups    : ${TARGET_USER} already in required groups"
  fi
  if [[ "${#PLANNED_SERVICES[@]}" -gt 0 ]]; then
    info "  Enable units   : ${PLANNED_SERVICES[*]}"
  else
    info "  Enable units   : none"
  fi
  if [[ -n "${EXISTING_DM}" ]]; then
    if [[ "${LOGIN_MANAGER}" == "greetd" && "${EFFECTIVE_SESSION_MODE}" != "keep" ]]; then
      info "  Display manager: ${EXISTING_DM} (already enabled; configuring ${EFFECTIVE_SESSION_MODE})"
    else
      info "  Display manager: ${EXISTING_DM} (already enabled; left untouched)"
    fi
  else
    info "  Display manager: ${DM_CHOICE:-tty}"
  fi
  describe_login_manager_plan
}

print_uninstall_plan() {
  section "Kylver DE uninstall plan"
  info "  Target profile : ${TARGET} (${TARGET_REASON})"
  info "  Target user    : ${TARGET_USER}"
  if pkg_installed kylver-de; then
    info "  Remove package : kylver-de (via pacman -R)"
  else
    info "  Remove package : kylver-de (not currently installed)"
  fi
  if [[ -f "${SDDM_MANIFEST}" ]]; then
    info "  Restore SDDM   : revert backed-up files from ${SDDM_MANIFEST}"
  else
    info "  Restore SDDM   : no backups to restore"
  fi
  if [[ -f "${GREETD_MANIFEST}" ]]; then
    info "  Restore greetd : revert backed-up files from ${GREETD_MANIFEST}"
  else
    info "  Restore greetd : no backups to restore"
  fi
  if [[ "${PURGE_CONFIG}" -eq 1 ]]; then
    info "  User config    : DELETE ${CONFIG_DIR} (--purge-config)"
  else
    info "  User config    : keep ${CONFIG_DIR}"
  fi
  info "  Reload systemd : systemctl --user daemon-reload (best effort)"
}

confirm_action() {
  local prompt="$1"
  if [[ "${ASSUME_YES}" -eq 1 ]]; then
    return 0
  fi

  local reply=""
  if ! read_prompt "${prompt} [y/N]: " reply; then
    die "confirmation required in non-interactive mode (pass --yes or --dry-run)"
  fi
  case "${reply}" in
    y|Y|yes|YES) return 0 ;;
    *)
      info "Aborted; no changes were made."
      exit 0
      ;;
  esac
}

ensure_user_groups() {
  if [[ "${#PLANNED_GROUPS[@]}" -eq 0 ]]; then
    return 0
  fi

  local g existing_groups=()
  for g in "${PLANNED_GROUPS[@]}"; do
    if group_exists "${g}"; then
      existing_groups+=("${g}")
    else
      warn "group '${g}' does not exist yet; skipping usermod for '${g}'"
    fi
  done

  if [[ "${#existing_groups[@]}" -gt 0 ]]; then
    local joined
    joined="$(IFS=,; printf '%s' "${existing_groups[*]}")"
    info "Adding ${TARGET_USER} to groups: ${joined}"
    run_priv usermod -aG "${joined}" "${TARGET_USER}"
  fi
}

enable_services() {
  if [[ "${#PLANNED_SERVICES[@]}" -eq 0 ]]; then
    return 0
  fi

  local unit
  for unit in "${PLANNED_SERVICES[@]}"; do
    if unit_exists "${unit}"; then
      info "Enabling ${unit}..."
      case "${unit}" in
        sddm.service|greetd.service)
          run_priv systemctl enable "${unit}"
          ;;
        *)
          run_priv systemctl enable --now "${unit}"
          ;;
      esac
    else
      warn "systemd unit ${unit} not found; skipping enable"
    fi
  done
}

install_packages() {
  if [[ "${#PLANNED_PKGS[@]}" -eq 0 ]]; then
    return 0
  fi
  info "Installing packages via pacman: ${PLANNED_PKGS[*]}"
  run_priv pacman -S --needed --noconfirm "${PLANNED_PKGS[@]}"
}

run_health_check() {
  section "Post-install health check"
  if command -v kylverctl >/dev/null 2>&1; then
    if ! kylverctl doctor; then
      warn "kylverctl doctor reported warnings or missing live session state (expected before login)."
    fi
  else
    info "kylverctl not found on PATH; skipping health check."
  fi
}

print_next_steps() {
  section "Next steps"
  if [[ "${#PLANNED_GROUPS[@]}" -gt 0 ]]; then
    info "  * Group changes (${PLANNED_GROUPS[*]}) take effect after you log out and back in (or reboot)."
  fi
  if [[ "${ENABLE_SEATD_NOTE}" -eq 1 ]]; then
    info "  * If not relying on systemd-logind, enable seatd: sudo systemctl enable --now seatd.service"
  fi
  if [[ "${LOGIN_MANAGER}" == "greetd" ]]; then
    if [[ "${EFFECTIVE_SESSION_MODE}" == "keep" ]]; then
      info "  * greetd does not read /usr/share/wayland-sessions directly; re-run with --session-mode=autologin or --session-mode=picker to launch Kylver at login."
    else
      info "  * Reboot or restart greetd.service to start Kylver via /etc/greetd/config.toml."
    fi
  elif [[ -n "${EXISTING_DM}" ]]; then
    info "  * Select 'Kylver' in ${EXISTING_DM} (/usr/share/wayland-sessions/kylver.desktop) to start a session."
  elif [[ "${DM_CHOICE}" == "sddm" ]]; then
    info "  * Reboot or start ${DM_CHOICE}.service and select 'Kylver' to log in."
  else
    info "  * Start a session from a Linux TTY with: kylver --session"
  fi
  if [[ ( "${TARGET}" == "omarchy" || "${LOGIN_MANAGER}" == "greetd" ) && "${EFFECTIVE_SESSION_MODE}" != "keep" ]]; then
    info "  * To revert login manager changes and remove Kylver later, run: ./install.sh --uninstall"
  fi
}

reload_user_systemd() {
  if command -v systemctl >/dev/null 2>&1; then
    if run_as_target_user systemctl --user daemon-reload >/dev/null 2>&1; then
      info "Reloaded systemd --user daemon."
    else
      info "Skipped systemd --user daemon-reload (no active user session bus)."
    fi
  fi
}

purge_user_config() {
  if [[ "${PURGE_CONFIG}" -ne 1 ]]; then
    return 0
  fi

  local norm_config norm_home norm_xdg=""
  norm_config="$(strip_trailing_slashes "${CONFIG_DIR}")"
  norm_home="$(strip_trailing_slashes "${USER_HOME}")"
  if [[ -n "${XDG_CONFIG_HOME:-}" ]]; then
    norm_xdg="$(strip_trailing_slashes "${XDG_CONFIG_HOME}")"
  fi

  if [[ -z "${norm_config}" || "${norm_config}" == "/" || "${norm_config}" == "${norm_home}" || ( -n "${norm_xdg}" && "${norm_config}" == "${norm_xdg}" ) ]]; then
    die "refusing to purge unsafe config path '${CONFIG_DIR}'"
  fi

  if [[ -d "${norm_config}" ]]; then
    rm -rf "${norm_config}"
    info "Removed user config directory ${norm_config}."
  else
    info "User config directory ${norm_config} does not exist."
  fi
}

cmd_install() {
  normalize_arch
  detect_target
  detect_gpu_vulkan
  detect_enabled_dm

  if [[ "${TARGET}" == "arch" ]]; then
    prompt_dm_choice
  fi
  resolve_login_manager
  if [[ "${LOGIN_MANAGER}" == "greetd" || ( "${TARGET}" == "omarchy" && "${LOGIN_MANAGER}" == "sddm" ) ]]; then
    if [[ "${LOGIN_MANAGER}" == "sddm" ]]; then
      find_sddm_autologin_files
    fi
    prompt_session_mode
  fi

  compute_arch_packages
  compute_user_groups
  compute_services
  print_install_plan

  if [[ "${TARGET}" == "omarchy" ]]; then
    section "Omarchy coexistence checks"
    check_omarchy_coexistence
  fi

  if [[ "${DRY_RUN}" -eq 1 ]]; then
    info ""
    info "[dry-run] No changes were made."
    return 0
  fi

  info ""
  confirm_action "Proceed with installation?"

  WORK_TMP="$(mktemp -d)"

  acquire_package
  install_packages

  section "Installing kylver-de package"
  run_priv pacman -U --needed --noconfirm "${ACQUIRED_PKG_PATH}"

  if [[ "${TARGET}" == "arch" && "${MINIMAL}" -eq 1 ]]; then
    local has_icd=0 p
    for p in "${VULKAN_PKGS[@]}"; do
      pkg_installed "${p}" && has_icd=1
    done
    if [[ "${has_icd}" -eq 0 ]]; then
      warn "no recommended Vulkan ICD detected as installed; consider: sudo pacman -S ${VULKAN_PKGS[*]}"
    fi
  fi

  ensure_user_groups
  apply_sddm_mode
  apply_greetd_mode
  enable_services
  reload_user_systemd
  run_health_check
  print_next_steps
}

cmd_uninstall() {
  detect_target
  print_uninstall_plan

  if [[ "${DRY_RUN}" -eq 1 ]]; then
    info ""
    info "[dry-run] No changes were made."
    return 0
  fi

  info ""
  confirm_action "Proceed with uninstall?"

  restore_sddm_backups
  restore_greetd_backups

  if pkg_installed kylver-de; then
    section "Removing kylver-de package"
    run_priv pacman -R --noconfirm kylver-de
  else
    info "kylver-de package is not installed; skipping pacman -R."
  fi

  purge_user_config
  reload_user_systemd
  info "Uninstall complete."
}

main() {
  trap cleanup EXIT
  parse_args "$@"
  validate_args
  init_paths

  if [[ "${DO_UNINSTALL}" -eq 1 ]]; then
    cmd_uninstall
  else
    cmd_install
  fi
}

main "$@"
