#!/usr/bin/env bash
# SPDX-License-Identifier: MIT

set -euo pipefail

# Parameterized QEMU launcher for booting and testing an Arch Linux `kylver-de`
# VM image with VirtIO-GPU (virgl/Venus), software Vulkan (lavapipe), or
# headless CI mode plus optional 9p host-to-guest repository sharing.

IMAGE=""
REPO_DIR=""
MEMORY="4096"
CPUS="4"
GPU_MODE="virgl"
DISPLAY_BACKEND="sdl"
FIRMWARE_MODE="auto" # auto | uefi | bios
OVMF_CODE_OVERRIDE=""
OVMF_VARS_OVERRIDE=""
SSH_PORT="2222"
SERIAL_LOG=""
QEMU_BIN=""
DRY_RUN=0
EXTRA_QEMU_ARGS=()

usage() {
  cat <<'EOF'
Usage: run-qemu.sh --image <QCOW2> [OPTIONS] [-- <EXTRA_QEMU_ARGS...>]

Boot an Arch Linux QEMU virtual machine configured for testing `kylver-de`.

Required:
  --image <QCOW2>            Path to the guest disk image (.qcow2, .img, .raw)

Options:
  --repo-dir <DIR>           Host directory (e.g. target/arch-pkg) shared read-only
                             into the guest via 9p (mount_tag=kylver-repo)
  --memory <MB>              Guest RAM in MiB (default: 4096)
  --cpus <N>                 Number of virtual CPUs (default: 4)
  --gpu <MODE>               GPU mode: virgl | swrast | headless (default: virgl)
                               virgl    : virtio-vga-gl + accelerated host GL/Vulkan
                               swrast   : virtio-vga + guest software Vulkan (lavapipe)
                               headless : virtio-vga + -display none (serial/SSH CI)
  --display <sdl|gtk>        Display backend for virgl/swrast modes (default: sdl)
  --uefi                     Require UEFI boot via OVMF firmware
  --bios                     Force legacy SeaBIOS boot
  --ovmf-code <FILE>         Explicit OVMF_CODE firmware image path
  --ovmf-vars <FILE>         Explicit OVMF_VARS template path
  --ssh-port <PORT>          Host TCP port forwarded to guest port 22 (default: 2222)
  --serial-log <FILE>        Write guest serial console output to FILE
  --qemu-bin <BIN>           Override QEMU binary (default: qemu-system-x86_64)
  --dry-run                  Print the assembled QEMU command without booting
  -h, --help                 Show this help message and exit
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

resolve_path() {
  local raw="$1"
  if [[ "${raw}" == /* ]]; then
    printf '%s\n' "${raw}"
  else
    printf '%s/%s\n' "${PWD}" "${raw}"
  fi
}

discover_ovmf() {
  local guest_arch="$1"
  if [[ -n "${OVMF_CODE_OVERRIDE}" ]]; then
    FOUND_OVMF_CODE="${OVMF_CODE_OVERRIDE}"
    FOUND_OVMF_VARS="${OVMF_VARS_OVERRIDE}"
    return 0
  fi

  local candidates=()
  if [[ "${guest_arch}" == "aarch64" ]]; then
    candidates=(
      # Arch Linux (edk2-armvirt)
      "/usr/share/edk2/aarch64/QEMU_EFI.fd:/usr/share/edk2/aarch64/QEMU_VARS.fd"
      "/usr/share/edk2-armvirt/aarch64/QEMU_EFI.fd:/usr/share/edk2-armvirt/aarch64/QEMU_VARS.fd"
      # Ubuntu / Debian (qemu-efi-aarch64)
      "/usr/share/AAVMF/AAVMF_CODE.fd:/usr/share/AAVMF/AAVMF_VARS.fd"
      "/usr/share/qemu-efi-aarch64/QEMU_EFI.fd:"
      # Fedora / RHEL (edk2-aarch64)
      "/usr/share/edk2/aarch64/QEMU_EFI-pflash.raw:/usr/share/edk2/aarch64/vars-template-pflash.raw"
    )
  else
    candidates=(
      # Arch Linux (edk2-ovmf)
      "/usr/share/edk2/x64/OVMF_CODE.4m.fd:/usr/share/edk2/x64/OVMF_VARS.4m.fd"
      "/usr/share/edk2/x64/OVMF_CODE.fd:/usr/share/edk2/x64/OVMF_VARS.fd"
      "/usr/share/edk2-ovmf/x64/OVMF_CODE.4m.fd:/usr/share/edk2-ovmf/x64/OVMF_VARS.4m.fd"
      "/usr/share/edk2-ovmf/x64/OVMF_CODE.fd:/usr/share/edk2-ovmf/x64/OVMF_VARS.fd"
      # Ubuntu / Debian (ovmf)
      "/usr/share/OVMF/OVMF_CODE_4M.fd:/usr/share/OVMF/OVMF_VARS_4M.fd"
      "/usr/share/OVMF/OVMF_CODE.fd:/usr/share/OVMF/OVMF_VARS.fd"
      # Fedora / RHEL (edk2-ovmf)
      "/usr/share/edk2/ovmf/OVMF_CODE.fd:/usr/share/edk2/ovmf/OVMF_VARS.fd"
    )
  fi

  local entry code vars
  for entry in "${candidates[@]}"; do
    code="${entry%%:*}"
    vars="${entry#*:}"
    if [[ -r "${code}" ]] && [[ -z "${vars}" || -r "${vars}" ]]; then
      FOUND_OVMF_CODE="${code}"
      FOUND_OVMF_VARS="${vars}"
      return 0
    fi
  done
  return 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --image)
      require_value "$1" "$#"
      IMAGE="$(resolve_path "$2")"
      shift 2
      ;;
    --repo-dir)
      require_value "$1" "$#"
      REPO_DIR="$(resolve_path "$2")"
      shift 2
      ;;
    --memory)
      require_value "$1" "$#"
      MEMORY="$2"
      shift 2
      ;;
    --cpus)
      require_value "$1" "$#"
      CPUS="$2"
      shift 2
      ;;
    --gpu)
      require_value "$1" "$#"
      GPU_MODE="$2"
      shift 2
      ;;
    --display)
      require_value "$1" "$#"
      DISPLAY_BACKEND="$2"
      shift 2
      ;;
    --uefi)
      FIRMWARE_MODE="uefi"
      shift
      ;;
    --bios)
      FIRMWARE_MODE="bios"
      shift
      ;;
    --ovmf-code)
      require_value "$1" "$#"
      OVMF_CODE_OVERRIDE="$(resolve_path "$2")"
      shift 2
      ;;
    --ovmf-vars)
      require_value "$1" "$#"
      OVMF_VARS_OVERRIDE="$(resolve_path "$2")"
      shift 2
      ;;
    --ssh-port)
      require_value "$1" "$#"
      SSH_PORT="$2"
      shift 2
      ;;
    --serial-log)
      require_value "$1" "$#"
      SERIAL_LOG="$(resolve_path "$2")"
      shift 2
      ;;
    --qemu-bin)
      require_value "$1" "$#"
      QEMU_BIN="$2"
      shift 2
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --)
      shift
      EXTRA_QEMU_ARGS+=("$@")
      break
      ;;
    *)
      die "unknown option '$1' (run with --help for usage)"
      ;;
  esac
done

if [[ -z "${IMAGE}" ]]; then
  die "--image <QCOW2> is required (run with --help for usage)"
fi

if ! [[ "${MEMORY}" =~ ^[1-9][0-9]*$ ]]; then
  die "invalid --memory '${MEMORY}' (expected positive integer MiB)"
fi

if ! [[ "${CPUS}" =~ ^[1-9][0-9]*$ ]]; then
  die "invalid --cpus '${CPUS}' (expected positive integer)"
fi

if ! [[ "${SSH_PORT}" =~ ^[1-9][0-9]*$ ]] || [[ "${SSH_PORT}" -gt 65535 ]]; then
  die "invalid --ssh-port '${SSH_PORT}' (expected TCP port 1..65535)"
fi

case "${GPU_MODE}" in
  virgl|swrast|headless) ;;
  *) die "invalid --gpu '${GPU_MODE}' (expected 'virgl', 'swrast', or 'headless')" ;;
esac

case "${DISPLAY_BACKEND}" in
  sdl|gtk) ;;
  *) die "invalid --display '${DISPLAY_BACKEND}' (expected 'sdl' or 'gtk')" ;;
esac

if [[ "${IMAGE}" == *,* ]]; then
  die "--image path must not contain commas (QEMU -drive delimiter): ${IMAGE}"
fi

if [[ -n "${REPO_DIR}" && "${REPO_DIR}" == *,* ]]; then
  die "--repo-dir path must not contain commas (QEMU -virtfs delimiter): ${REPO_DIR}"
fi

if [[ -n "${SERIAL_LOG}" && "${SERIAL_LOG}" == *,* ]]; then
  die "--serial-log path must not contain commas (QEMU -chardev delimiter): ${SERIAL_LOG}"
fi

if [[ -n "${OVMF_CODE_OVERRIDE}" && "${OVMF_CODE_OVERRIDE}" == *,* ]]; then
  die "--ovmf-code path must not contain commas (QEMU -drive delimiter): ${OVMF_CODE_OVERRIDE}"
fi

if [[ -n "${OVMF_VARS_OVERRIDE}" && "${OVMF_VARS_OVERRIDE}" == *,* ]]; then
  die "--ovmf-vars path must not contain commas (QEMU -drive delimiter): ${OVMF_VARS_OVERRIDE}"
fi

if [[ -n "${OVMF_VARS_OVERRIDE}" && -z "${OVMF_CODE_OVERRIDE}" ]]; then
  die "--ovmf-vars requires --ovmf-code"
fi

HOST_ARCH="$(uname -m)"
if [[ "${HOST_ARCH}" == "arm64" ]]; then
  HOST_ARCH="aarch64"
fi

if [[ -z "${QEMU_BIN}" ]]; then
  case "${HOST_ARCH}" in
    aarch64) QEMU_BIN="qemu-system-aarch64" ;;
    *) QEMU_BIN="qemu-system-x86_64" ;;
  esac
fi

GUEST_ARCH="${HOST_ARCH}"
case "${QEMU_BIN}" in
  *aarch64*|*arm64*) GUEST_ARCH="aarch64" ;;
  *x86_64*) GUEST_ARCH="x86_64" ;;
esac

if [[ "${DRY_RUN}" -eq 0 ]]; then
  if ! command -v "${QEMU_BIN}" >/dev/null 2>&1; then
    die "QEMU binary '${QEMU_BIN}' not found on PATH"
  fi
  if [[ ! -f "${IMAGE}" ]]; then
    die "guest disk image not found: ${IMAGE}"
  fi
  if [[ -n "${REPO_DIR}" && ! -d "${REPO_DIR}" ]]; then
    die "--repo-dir does not exist or is not a directory: ${REPO_DIR}"
  fi
  if [[ -n "${OVMF_CODE_OVERRIDE}" && ! -r "${OVMF_CODE_OVERRIDE}" ]]; then
    die "--ovmf-code firmware image is not readable: ${OVMF_CODE_OVERRIDE}"
  fi
  if [[ -n "${OVMF_VARS_OVERRIDE}" && ! -r "${OVMF_VARS_OVERRIDE}" ]]; then
    die "--ovmf-vars template is not readable: ${OVMF_VARS_OVERRIDE}"
  fi
fi

IMAGE_FORMAT="qcow2"
case "${IMAGE}" in
  *.raw|*.img) IMAGE_FORMAT="raw" ;;
esac

MACHINE_TYPE="q35"
GPU_VIRGL_DEV="virtio-vga-gl"
GPU_SWRAST_DEV="virtio-vga"
if [[ "${GUEST_ARCH}" == "aarch64" ]]; then
  MACHINE_TYPE="virt"
  GPU_VIRGL_DEV="virtio-gpu-gl-pci"
  GPU_SWRAST_DEV="virtio-gpu-pci"
fi

QEMU_CMD=(
  "${QEMU_BIN}"
  -name "kylver-arch-vm"
  -machine "${MACHINE_TYPE}"
  -m "${MEMORY}"
  -smp "${CPUS}"
)

# KVM hardware acceleration auto-detection (only when guest arch matches host)
# with clean TCG fallback.
if [[ -r /dev/kvm && -w /dev/kvm && "${GUEST_ARCH}" == "${HOST_ARCH}" ]]; then
  QEMU_CMD+=(-enable-kvm -cpu host)
else
  if [[ "${GUEST_ARCH}" != "${HOST_ARCH}" ]]; then
    printf 'note: guest arch (%s) differs from host arch (%s); using TCG emulation\n' \
      "${GUEST_ARCH}" "${HOST_ARCH}" >&2
  else
    printf 'note: /dev/kvm is not accessible; falling back to TCG software emulation\n' >&2
  fi
  QEMU_CMD+=(-accel tcg -cpu max)
fi

# Firmware selection (UEFI OVMF/AAVMF auto-discovery vs legacy BIOS).
FOUND_OVMF_CODE=""
FOUND_OVMF_VARS=""
if [[ "${FIRMWARE_MODE}" != "bios" ]]; then
  if discover_ovmf "${GUEST_ARCH}"; then
    QEMU_CMD+=(-drive "if=pflash,format=raw,readonly=on,file=${FOUND_OVMF_CODE}")
    if [[ -n "${FOUND_OVMF_VARS}" ]]; then
      VM_OVMF_VARS="${IMAGE}.ovmf_vars.fd"
      if [[ "${DRY_RUN}" -eq 0 && ! -f "${VM_OVMF_VARS}" ]]; then
        install -m 0644 "${FOUND_OVMF_VARS}" "${VM_OVMF_VARS}"
      fi
      QEMU_CMD+=(-drive "if=pflash,format=raw,file=${VM_OVMF_VARS}")
    fi
  elif [[ "${FIRMWARE_MODE}" == "uefi" ]]; then
    die "UEFI requested (--uefi), but no UEFI firmware was found for ${GUEST_ARCH}; install edk2-ovmf/edk2-armvirt/ovmf or pass --ovmf-code"
  elif [[ "${GUEST_ARCH}" == "aarch64" ]]; then
    printf 'note: AAVMF/UEFI firmware not found for aarch64; booting without pflash firmware (install edk2-armvirt/qemu-efi-aarch64 or pass --ovmf-code)\n' >&2
  else
    printf 'note: OVMF firmware not found; booting with legacy SeaBIOS\n' >&2
  fi
fi

# Root disk, entropy, input, and user-mode networking with SSH forwarding.
QEMU_CMD+=(
  -drive "file=${IMAGE},if=virtio,format=${IMAGE_FORMAT}"
  -device virtio-rng-pci
  -device virtio-keyboard-pci
  -device virtio-tablet-pci
  -netdev "user,id=net0,hostfwd=tcp:127.0.0.1:${SSH_PORT}-:22"
  -device virtio-net-pci,netdev=net0
)

# GPU and display backend selection.
case "${GPU_MODE}" in
  virgl)
    QEMU_CMD+=(-device "${GPU_VIRGL_DEV}" -display "${DISPLAY_BACKEND},gl=on")
    ;;
  swrast)
    QEMU_CMD+=(-device "${GPU_SWRAST_DEV}" -display "${DISPLAY_BACKEND}")
    ;;
  headless)
    QEMU_CMD+=(-device "${GPU_SWRAST_DEV}" -display none)
    ;;
esac

# Serial console and optional log capture.
if [[ -n "${SERIAL_LOG}" ]]; then
  if [[ "${GPU_MODE}" == "headless" ]]; then
    QEMU_CMD+=(
      -chardev "stdio,id=char0,logfile=${SERIAL_LOG},signal=off"
      -serial chardev:char0
    )
  else
    QEMU_CMD+=(-serial "file:${SERIAL_LOG}")
  fi
elif [[ "${GPU_MODE}" == "headless" ]]; then
  QEMU_CMD+=(-serial mon:stdio)
fi

# Optional read-only 9p share of host `target/arch-pkg` for zero-rebuild package updates.
if [[ -n "${REPO_DIR}" ]]; then
  QEMU_CMD+=(
    -virtfs "local,path=${REPO_DIR},mount_tag=kylver-repo,security_model=none,readonly=on"
  )
fi

if [[ "${#EXTRA_QEMU_ARGS[@]}" -gt 0 ]]; then
  QEMU_CMD+=("${EXTRA_QEMU_ARGS[@]}")
fi

if [[ "${DRY_RUN}" -eq 1 ]]; then
  printf '[dry-run] Would execute:\n  '
  printf '%q ' "${QEMU_CMD[@]}"
  printf '\n'
  printf '[dry-run] Guest SSH        : ssh -p %s kylver@127.0.0.1\n' "${SSH_PORT}"
  if [[ -n "${REPO_DIR}" ]]; then
    printf '[dry-run] Guest 9p mount   : sudo mount -t 9p -o trans=virtio,version=9p2000.L,ro kylver-repo /mnt/kylver-repo\n'
  fi
  printf '[dry-run] Dry run complete; VM was not launched.\n'
  exit 0
fi

printf '==> Booting Arch QEMU VM (%s, gpu=%s, mem=%sMiB, cpus=%s)\n' \
  "${IMAGE}" "${GPU_MODE}" "${MEMORY}" "${CPUS}"
printf '    SSH access : ssh -p %s kylver@127.0.0.1\n' "${SSH_PORT}"
if [[ -n "${REPO_DIR}" ]]; then
  printf '    9p repo    : %s -> mount_tag=kylver-repo\n' "${REPO_DIR}"
  printf '    In guest   : sudo mkdir -p /mnt/kylver-repo && sudo mount -t 9p -o trans=virtio,version=9p2000.L,ro kylver-repo /mnt/kylver-repo\n'
fi

exec "${QEMU_CMD[@]}"
