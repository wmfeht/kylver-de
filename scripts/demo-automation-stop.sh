#!/usr/bin/env bash
# SPDX-License-Identifier: MIT

set -euo pipefail

if [[ $# != 1 || ( $1 != nested && $1 != drm ) ]]; then
    echo "Usage: mise run demo-automation-stop -- nested|drm" >&2
    exit 2
fi
backend=$1
if [[ $backend == drm ]]; then
    if [[ -n ${DISPLAY:-}${WAYLAND_DISPLAY:-}${WAYLAND_SOCKET:-} ||
          ${XDG_SESSION_TYPE:-tty} != tty || ! $(tty) =~ ^/dev/tty[0-9]+$ ]]; then
        echo "Run the DRM drill from a dedicated Linux virtual console." >&2
        exit 2
    fi
elif [[ -z ${DISPLAY:-}${WAYLAND_DISPLAY:-} ]]; then
    echo "The nested drill needs a parent Wayland or X11 display." >&2
    exit 2
fi

CARGO_PROFILE_DEV_DEBUG_ASSERTIONS=true cargo build -p kylver -p kylver-broker --bin kylver --bin kylver-broker
bin_dir="${CARGO_TARGET_DIR:-$PWD/target}/debug"
tmp=$(mktemp -d /tmp/kylver-stop.XXXXXXXX)
trap 'rm -rf -- "$tmp"' EXIT
mkdir -m700 "$tmp/run"
unset KYLVER_TEST_NESTED_STOP_ESCAPE
drill_env=(KYLVER_TEST_AUTOMATION_STOP=1)
stop_key=Super+Escape
if [[ $backend == nested ]]; then
    drill_env+=(KYLVER_TEST_NESTED_STOP_ESCAPE=1)
    stop_key=Escape
    if [[ -n ${WAYLAND_DISPLAY:-} && $WAYLAND_DISPLAY != /* ]]; then
        export WAYLAND_DISPLAY="${XDG_RUNTIME_DIR:?Missing parent runtime directory}/$WAYLAND_DISPLAY"
    fi
    export XAUTHORITY="${XAUTHORITY:-$HOME/.Xauthority}"
    export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$tmp/absent"
fi
unset WAYLAND_SOCKET KYLVER_SOCKET DBUS_SESSION_BUS_ADDRESS
export HOME="$tmp" XDG_RUNTIME_DIR="$tmp/run" XDG_CONFIG_HOME="$tmp/config"
export XDG_STATE_HOME="$tmp/state" XDG_CACHE_HOME="$tmp/cache" XDG_DATA_HOME="$tmp/data"

echo "When the badge appears, press $stop_key or click STOP. The demo exits after 35 seconds."
status=0
dbus-run-session -- timeout --foreground --kill-after=5s 35s env "${drill_env[@]}" \
    "$bin_dir/kylver" --backend "$backend" --no-shell --no-systemd --no-keyring --no-autostart \
    --broker-bin "$bin_dir/kylver-broker" --ready-file "$tmp/ready" || status=$?
if [[ $status != 124 || ! -s $tmp/ready ]]; then
    exit "$status"
fi
