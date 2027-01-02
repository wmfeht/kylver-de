#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
set -euo pipefail

manifest="$(dirname "$0")/Cargo.toml"

# Cargo unifies features per selection, so every caller must use the same groups to avoid rebuilds.
build_core() {
  cargo build --manifest-path "$manifest" -p kylver-tear-models
}

build_heavy_group() {
  cargo build --manifest-path "$manifest" --workspace --exclude kylver-tear-models
}

case "${1:?usage: build.sh <suite>|all}" in
  models) build_core ;;
  all)
    build_core
    build_heavy_group
    ;;
  *) build_heavy_group ;;
esac
