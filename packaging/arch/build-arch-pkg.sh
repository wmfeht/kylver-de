#!/usr/bin/env bash
# SPDX-License-Identifier: MIT

set -euo pipefail

# Build and verify an Arch Linux `kylver-de` package and local pacman repository
# inside an `archlinux:base-devel` container on any Linux host (Docker or Podman).

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
DOCKERFILE="${SCRIPT_DIR}/Dockerfile.arch-builder"
IMAGE_NAME="${KYLVER_ARCH_BUILDER_IMAGE:-kylver-arch-builder:latest}"
CARGO_CACHE_VOLUME="${KYLVER_ARCH_CARGO_CACHE_VOLUME:-kylver-arch-cargo-cache}"

OUT_DIR="${CARGO_TARGET_DIR:-${REPO_ROOT}/target}/arch-pkg"
SOURCE_MODE="worktree"
PKGVER=""
PKGREL="1"
REPO_NAME="kylver-local"
ENGINE=""
NOCHECK=0
REBUILD_IMAGE=0
NO_VERIFY=0
DRY_RUN=0

usage() {
  cat <<'EOF'
Usage: build-arch-pkg.sh [OPTIONS]

Stage a deterministic Arch Linux source tarball via `xtask pkg-arch`, build the
`kylver-de` `.pkg.tar.zst` archive inside an `archlinux:base-devel` container
using `makepkg`, index it into a local pacman repo with `repo-add`, and verify
the resulting archive with `xtask verify-arch-pkg`.

Options:
  --out-dir <DIR>              Output directory (default: target/arch-pkg or
                               $CARGO_TARGET_DIR/arch-pkg)
  --source-mode <MODE>         Source mode: worktree | git-archive (default: worktree)
  --pkgver <VER>               Explicit Arch pkgver override (no hyphens)
  --pkgrel <N>                 Arch pkgrel positive integer (default: 1)
  --repo-name <NAME>           Local pacman repository name (default: kylver-local)
  --engine <docker|podman>     Container engine override (default: auto-detect)
  --nocheck                    Pass --nocheck to makepkg (skip PKGBUILD check())
  --rebuild-image              Force rebuilding kylver-arch-builder:latest (--no-cache)
  --no-verify                  Skip `xtask verify-arch-pkg` after building
  --dry-run                    Print planned commands without mutating disk or
                               invoking cargo/docker/podman
  -h, --help                   Show this help message and exit

Environment variables:
  KYLVER_ARCH_BUILDER_IMAGE       Container image tag (default: kylver-arch-builder:latest)
  KYLVER_ARCH_CARGO_CACHE_VOLUME  Named volume for /cache/cargo (default: kylver-arch-cargo-cache)
  USE_RUSTUP                      Set to 1 to install rustup in the builder image
  RUST_TOOLCHAIN                  Rust toolchain version when USE_RUSTUP=1 (default: 1.100.1)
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

detect_engine() {
  if [[ -n "${ENGINE}" ]]; then
    case "${ENGINE}" in
      docker|podman) ;;
      *) die "unsupported --engine '${ENGINE}' (expected 'docker' or 'podman')" ;;
    esac
    if [[ "${DRY_RUN}" -eq 0 ]] && ! command -v "${ENGINE}" >/dev/null 2>&1; then
      die "requested container engine '${ENGINE}' not found on PATH"
    fi
    return 0
  fi

  if command -v docker >/dev/null 2>&1; then
    ENGINE="docker"
  elif command -v podman >/dev/null 2>&1; then
    ENGINE="podman"
  elif [[ "${DRY_RUN}" -eq 1 ]]; then
    ENGINE="docker"
  else
    die "neither 'docker' nor 'podman' was found on PATH; install one or pass --engine"
  fi
}

selinux_enforcing() {
  if command -v selinuxenabled >/dev/null 2>&1 && selinuxenabled; then
    return 0
  fi
  if [[ -r /sys/fs/selinux/enforce ]] && [[ "$(cat /sys/fs/selinux/enforce 2>/dev/null || true)" == "1" ]]; then
    return 0
  fi
  return 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --out-dir)
      require_value "$1" "$#"
      OUT_DIR="$(resolve_path "$2")"
      shift 2
      ;;
    --source-mode)
      require_value "$1" "$#"
      SOURCE_MODE="$2"
      shift 2
      ;;
    --pkgver)
      require_value "$1" "$#"
      PKGVER="$2"
      shift 2
      ;;
    --pkgrel)
      require_value "$1" "$#"
      PKGREL="$2"
      shift 2
      ;;
    --repo-name)
      require_value "$1" "$#"
      REPO_NAME="$2"
      shift 2
      ;;
    --engine)
      require_value "$1" "$#"
      ENGINE="$2"
      shift 2
      ;;
    --nocheck)
      NOCHECK=1
      shift
      ;;
    --rebuild-image)
      REBUILD_IMAGE=1
      shift
      ;;
    --no-verify)
      NO_VERIFY=1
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

case "${SOURCE_MODE}" in
  worktree|git-archive) ;;
  *) die "invalid --source-mode '${SOURCE_MODE}' (expected 'worktree' or 'git-archive')" ;;
esac

if [[ -n "${PKGVER}" ]] && ! [[ "${PKGVER}" =~ ^[A-Za-z0-9][A-Za-z0-9._+]*$ ]]; then
  die "invalid --pkgver '${PKGVER}' (must match [A-Za-z0-9][A-Za-z0-9._+]* with no hyphens)"
fi

if ! [[ "${PKGREL}" =~ ^[1-9][0-9]*$ ]]; then
  die "invalid --pkgrel '${PKGREL}' (must be a positive integer >= 1)"
fi

if ! [[ "${REPO_NAME}" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]]; then
  die "invalid --repo-name '${REPO_NAME}' (must match [A-Za-z0-9][A-Za-z0-9._-]*)"
fi

OUT_DIR="$(resolve_path "${OUT_DIR}")"

if [[ ! -f "${DOCKERFILE}" ]]; then
  die "missing Arch builder Dockerfile at ${DOCKERFILE}"
fi

detect_engine

HOST_UID="$(id -u)"
HOST_GID="$(id -g)"
BUILDER_UID="${HOST_UID}"
BUILDER_GID="${HOST_GID}"
if [[ "${BUILDER_UID}" -eq 0 ]]; then
  BUILDER_UID=1000
fi
if [[ "${BUILDER_GID}" -eq 0 ]]; then
  BUILDER_GID=1000
fi

STAGE_CMD=(
  cargo run --manifest-path "${REPO_ROOT}/Cargo.toml" -p xtask --
  pkg-arch
  --stage-only
  --out-dir "${OUT_DIR}"
  --source-mode "${SOURCE_MODE}"
  --pkgrel "${PKGREL}"
)
if [[ -n "${PKGVER}" ]]; then
  STAGE_CMD+=(--pkgver "${PKGVER}")
fi

BUILD_CMD=(
  "${ENGINE}" build
  -f "${DOCKERFILE}"
  -t "${IMAGE_NAME}"
  --build-arg "BUILDER_UID=${BUILDER_UID}"
  --build-arg "BUILDER_GID=${BUILDER_GID}"
)
if [[ -n "${USE_RUSTUP:-}" ]]; then
  BUILD_CMD+=(--build-arg "USE_RUSTUP=${USE_RUSTUP}")
fi
if [[ -n "${RUST_TOOLCHAIN:-}" ]]; then
  BUILD_CMD+=(--build-arg "RUST_TOOLCHAIN=${RUST_TOOLCHAIN}")
fi
if [[ "${REBUILD_IMAGE}" -eq 1 ]]; then
  BUILD_CMD+=(--no-cache)
fi
BUILD_CMD+=("${SCRIPT_DIR}")

MOUNT_OPTS="rw"
if selinux_enforcing; then
  MOUNT_OPTS="rw,Z"
fi

CONTAINER_RUN_ARGS=(
  "${ENGINE}" run --rm
  -v "${OUT_DIR}:/work:${MOUNT_OPTS}"
  -v "${CARGO_CACHE_VOLUME}:/cache/cargo"
  -e "REPO_NAME=${REPO_NAME}"
  -e "NOCHECK=${NOCHECK}"
)
if [[ "${ENGINE}" == "podman" && "${HOST_UID}" -ne 0 ]]; then
  CONTAINER_RUN_ARGS+=(--userns=keep-id)
fi

HOST_HAS_ZSTD=0
if command -v zstd >/dev/null 2>&1; then
  HOST_HAS_ZSTD=1
fi

# Always verify inside the container before `repo-add` when verification is
# enabled so a defective package can never be published into the local repo DB.
VERIFY_IN_CONTAINER=0
if [[ "${NO_VERIFY}" -eq 0 ]]; then
  VERIFY_IN_CONTAINER=1
fi

if [[ "${DRY_RUN}" -eq 1 ]]; then
  printf '[dry-run] Container engine : %s\n' "${ENGINE}"
  printf '[dry-run] Output directory : %s\n' "${OUT_DIR}"
  printf '[dry-run] Builder image    : %s\n' "${IMAGE_NAME}"
  printf '[dry-run] Cargo cache vol  : %s\n' "${CARGO_CACHE_VOLUME}"
  printf '[dry-run] Step 1 (stage)   :'
  printf ' %q' "${STAGE_CMD[@]}"
  printf '\n'
  printf '[dry-run] Step 2 (image)   :'
  printf ' %q' "${BUILD_CMD[@]}"
  printf '\n'
  if [[ "${VERIFY_IN_CONTAINER}" -eq 1 ]]; then
    step3_desc="<makepkg + verify-arch-pkg + repo-add ${REPO_NAME}.db.tar.gz>"
  else
    step3_desc="<makepkg + repo-add ${REPO_NAME}.db.tar.gz>"
  fi
  printf '[dry-run] Step 3 (makepkg) :'
  printf ' %q' "${CONTAINER_RUN_ARGS[@]}" "${IMAGE_NAME}" bash -euo pipefail -c "${step3_desc}"
  printf '\n'
  if [[ "${NO_VERIFY}" -eq 1 ]]; then
    printf '[dry-run] Step 4 (verify)  : skipped (--no-verify)\n'
  elif [[ "${HOST_HAS_ZSTD}" -eq 1 ]]; then
    printf '[dry-run] Step 4 (verify)  : in-container verify before repo-add + host cargo run --manifest-path %q -p xtask -- verify-arch-pkg --repo-root %q %q\n' \
      "${REPO_ROOT}/Cargo.toml" "${REPO_ROOT}" "${OUT_DIR}/kylver-de-<pkgver>-${PKGREL}-<arch>.pkg.tar.zst"
  else
    printf '[dry-run] Step 4 (verify)  : in-container xtask verify-arch-pkg before repo-add (host lacks zstd)\n'
  fi
  printf '[dry-run] Dry run complete; no changes were made.\n'
  exit 0
fi

printf '==> [1/4] Staging Arch package sources in %s\n' "${OUT_DIR}"
"${STAGE_CMD[@]}"

if [[ ! -f "${OUT_DIR}/.SRCINFO" || ! -f "${OUT_DIR}/PKGBUILD" ]]; then
  die "staging did not produce ${OUT_DIR}/PKGBUILD and ${OUT_DIR}/.SRCINFO"
fi

STAGED_PKGVER="$(awk -F' = ' '$1 ~ /^[[:space:]]*pkgver$/ { print $2; exit }' "${OUT_DIR}/.SRCINFO")"
STAGED_PKGREL="$(awk -F' = ' '$1 ~ /^[[:space:]]*pkgrel$/ { print $2; exit }' "${OUT_DIR}/.SRCINFO")"
if [[ -z "${STAGED_PKGVER}" || -z "${STAGED_PKGREL}" ]]; then
  die "failed to parse pkgver/pkgrel from ${OUT_DIR}/.SRCINFO"
fi

if [[ "${REBUILD_IMAGE}" -eq 1 ]] || ! "${ENGINE}" image inspect "${IMAGE_NAME}" >/dev/null 2>&1; then
  printf '==> [2/4] Building Arch container image %s (%s)\n' "${IMAGE_NAME}" "${ENGINE}"
  "${BUILD_CMD[@]}"
else
  printf '==> [2/4] Reusing existing Arch container image %s (pass --rebuild-image to refresh)\n' "${IMAGE_NAME}"
fi

# Remove stale matching kylver-de package archives before running makepkg so
# repo-add only indexes the freshly built package.
shopt -s nullglob
for stale in \
  "${OUT_DIR}/kylver-de-${STAGED_PKGVER}-${STAGED_PKGREL}-"*.pkg.tar.* \
  "${OUT_DIR}/kylver-de-debug-${STAGED_PKGVER}-${STAGED_PKGREL}-"*.pkg.tar.*; do
  printf '    Removing stale archive %s\n' "${stale}"
  rm -f "${stale}"
done
shopt -u nullglob

# When invoked as root on the host (e.g. CI container), ensure the unprivileged
# `builder` user inside the container can write SRCDEST/PKGDEST and repo-add
# outputs into the mounted `/work` directory.
if [[ "${HOST_UID}" -eq 0 ]]; then
  chown -R "${BUILDER_UID}:${BUILDER_GID}" "${OUT_DIR}"
fi

CONTAINER_SCRIPT="$(cat <<'EOS'
set -euo pipefail
shopt -s nullglob

rm -rf /build/pkgbuild-work
mkdir -p /build/pkgbuild-work
cp /work/PKGBUILD /work/kylver-de.install /build/pkgbuild-work/
cd /build/pkgbuild-work

export SRCDEST=/work
export PKGDEST=/work
export CARGO_HOME=/cache/cargo

makepkg_args=(-f --noconfirm)
if [[ "${NOCHECK:-0}" == "1" ]]; then
  makepkg_args+=(--nocheck)
fi

makepkg "${makepkg_args[@]}"

built_pkgs=()
for candidate in "/work/kylver-de-${STAGED_PKGVER}-${STAGED_PKGREL}-"*.pkg.tar.*; do
  case "${candidate}" in
    *.sig) continue ;;
    *) built_pkgs+=("${candidate}") ;;
  esac
done

if [[ "${#built_pkgs[@]}" -ne 1 ]]; then
  printf 'error: expected exactly 1 built archive matching kylver-de-%s-%s-*.pkg.tar.* in /work, found %d\n' \
    "${STAGED_PKGVER}" "${STAGED_PKGREL}" "${#built_pkgs[@]}" >&2
  exit 1
fi

built_pkg="${built_pkgs[0]}"

if [[ "${VERIFY_IN_CONTAINER:-0}" == "1" ]]; then
  src_dir="/build/pkgbuild-work/src/kylver-de-${STAGED_PKGVER}"
  xtask_bin="${src_dir}/target/release/xtask"
  if [[ ! -x "${xtask_bin}" ]]; then
    printf 'error: in-container verification requested but %s was not found\n' "${xtask_bin}" >&2
    exit 1
  fi
  "${xtask_bin}" verify-arch-pkg --repo-root "${src_dir}" "${built_pkg}"
fi

repo-add "/work/${REPO_NAME}.db.tar.gz" "${built_pkg}"
EOS
)"

printf '==> [3/4] Running makepkg and repo-add inside %s (%s)\n' "${IMAGE_NAME}" "${ENGINE}"
"${CONTAINER_RUN_ARGS[@]}" \
  -e "STAGED_PKGVER=${STAGED_PKGVER}" \
  -e "STAGED_PKGREL=${STAGED_PKGREL}" \
  -e "VERIFY_IN_CONTAINER=${VERIFY_IN_CONTAINER}" \
  "${IMAGE_NAME}" \
  bash -euo pipefail -c "${CONTAINER_SCRIPT}"

shopt -s nullglob
BUILT_PKGS=()
for candidate in "${OUT_DIR}/kylver-de-${STAGED_PKGVER}-${STAGED_PKGREL}-"*.pkg.tar.*; do
  case "${candidate}" in
    *.sig) continue ;;
    *) BUILT_PKGS+=("${candidate}") ;;
  esac
done
shopt -u nullglob

if [[ "${#BUILT_PKGS[@]}" -ne 1 ]]; then
  die "expected exactly 1 built archive in ${OUT_DIR}, found ${#BUILT_PKGS[@]}"
fi

BUILT_PKG="${BUILT_PKGS[0]}"
REPO_DB="${OUT_DIR}/${REPO_NAME}.db.tar.gz"

if [[ "${NO_VERIFY}" -eq 1 ]]; then
  printf '==> [4/4] Skipping package verification (--no-verify)\n'
elif [[ "${HOST_HAS_ZSTD}" -eq 1 ]]; then
  printf '==> [4/4] Verifying built package on host with xtask verify-arch-pkg\n'
  cargo run --manifest-path "${REPO_ROOT}/Cargo.toml" -p xtask -- \
    verify-arch-pkg --repo-root "${REPO_ROOT}" "${BUILT_PKG}"
else
  printf '==> [4/4] Package verified inside container before repo-add (host lacks zstd)\n'
fi

printf '\nArch package build complete:\n'
printf '  package : %s\n' "${BUILT_PKG}"
printf '  repo db : %s\n' "${REPO_DB}"
