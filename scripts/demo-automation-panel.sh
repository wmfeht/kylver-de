#!/usr/bin/env bash
# SPDX-License-Identifier: MIT

set -euo pipefail

if [[ $# != 1 || ! $1 =~ ^(allow|deny|stop|expire)$ ]]; then
    echo "Usage: mise run demo-automation-panel -- allow|deny|stop|expire" >&2
    exit 2
fi
if [[ -n ${WAYLAND_DISPLAY:-} ]]; then
    parent=$WAYLAND_DISPLAY
    if [[ $parent != /* ]]; then
        parent="${XDG_RUNTIME_DIR:?Missing parent runtime directory}/$parent"
    fi
    host_env=("WAYLAND_DISPLAY=$parent")
elif [[ -n ${DISPLAY:-} ]]; then
    host_env=("DISPLAY=$DISPLAY" "XAUTHORITY=${XAUTHORITY:-$HOME/.Xauthority}")
else
    echo "Start the nested rehearsal from a graphical session." >&2
    exit 2
fi
for tool in dbus-run-session python3 timeout; do
    [[ -x /usr/bin/$tool ]] || { echo "Missing /usr/bin/$tool" >&2; exit 2; }
done

CARGO_PROFILE_DEV_DEBUG_ASSERTIONS=true cargo build -p kylver -p kylver-shell -p kylver-broker -p kylverctl
tmp=$(mktemp -d /tmp/kylver-panel.XXXXXXXX)
trap 'rm -rf -- "$tmp"' EXIT
mkdir -m700 -p "$tmp/run" "$tmp/bin" "$tmp/.config/kylver"
# Periodic performance snapshots redraw the static bar and revoke the inspected frame.
printf '%s\n' '[extensions]' 'disabled = ["kylver.perf"]' >"$tmp/.config/kylver/shell.toml"
cp --reflink=auto "${CARGO_TARGET_DIR:-$PWD/target}/debug/"{kylver,kylver-shell,kylver-broker,kylverctl} "$tmp/bin/"
cp -r tests/fixtures/panel-inspection "$tmp/extensions"
cp scripts/demo-automation-panel.py "$tmp/verify.py"
cat >"$tmp/bin/demo-shell" <<'WRAPPER'
#!/bin/sh
# SPDX-License-Identifier: MIT
set -eu
: "${WAYLAND_SOCKET:?Missing private Wayland socket}"
unset KYLVER_TEST_PANEL_INSPECTION KYLVER_TEST_NESTED_STOP_ESCAPE XAUTHORITY
exec "$HOME/bin/kylver-shell" --no-watchers --extensions-dir "$HOME/extensions" "$@"
WRAPPER
chmod 700 "$tmp/bin/demo-shell"

echo "Opening a private nested desktop. Wait for the prompt instructions in this terminal."
env -i HOME="$tmp" PATH="$tmp/bin:/usr/bin" LANG=C.UTF-8 USER="$(id -un)" \
    XDG_RUNTIME_DIR="$tmp/run" DBUS_SYSTEM_BUS_ADDRESS="unix:path=$tmp/no-system-bus" \
    PIPEWIRE_RUNTIME_DIR="$tmp/run" PULSE_SERVER="unix:$tmp/no-pulse" \
    KYLVER_SOCKET="$tmp/run/control.sock" RUST_LOG=info NO_COLOR=1 \
    timeout --kill-after=4s 45s dbus-run-session -- bash -s -- "$1" "${host_env[@]}" <<'SESSION'
# SPDX-License-Identifier: MIT
set -euo pipefail
mode=$1
shift
cd "$HOME"
env "$@" KYLVER_TEST_PANEL_INSPECTION=1 KYLVER_TEST_NESTED_STOP_ESCAPE=1 \
    KYLVER_SHELL_BIN="$HOME/bin/demo-shell" \
    kylver --backend nested --no-systemd --no-keyring --no-autostart \
    --control-socket "$KYLVER_SOCKET" --broker-bin "$HOME/bin/kylver-broker" >host.log 2>&1 &
host=$!
kylver-broker --demo-panel-inspection >broker.log 2>&1 &
broker=$!
trap 'kill "$broker" "$host" 2>/dev/null || true; wait || true' EXIT
python3 -I -u verify.py "$mode"
SESSION
