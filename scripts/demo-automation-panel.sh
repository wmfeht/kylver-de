#!/usr/bin/env bash
# SPDX-License-Identifier: MIT

set -euo pipefail

target=panel
if [[ ${1-} == --launcher ]]; then
    shift
    if [[ $# != 1 || ! $1 =~ ^(allow|deny|stop|expire)$ ]]; then
        echo "Usage: mise run demo-automation-launcher -- allow|deny|stop|expire" >&2
        exit 2
    fi
    target=launcher
elif [[ ${1-} == --window || ${1-} == --xwayland ]]; then
    target=${1#--}
    shift
    if [[ $# != 1 || ! $1 =~ ^(allow|updates|updates-expire|deny|stop|expire)$ ]]; then
        echo "Usage: mise run demo-automation-$target -- allow|updates|updates-expire|deny|stop|expire" >&2
        exit 2
    fi
fi
if [[ $target == xwayland ]]; then
    for tool in Xwayland zenity; do
        [[ -x /usr/bin/$tool ]] || { echo "Missing /usr/bin/$tool" >&2; exit 2; }
    done
elif [[ $target != panel && ! -x /usr/bin/foot ]]; then
    echo "Missing /usr/bin/foot" >&2
    exit 2
fi

mode=${1-}
backend=${2-nested}
if [[ $target == panel && ( $# -gt 2 || ! $mode =~ ^(allow|updates|deny|stop|expire)$ || ! $backend =~ ^(nested|drm)$ ) ]]; then
    echo "Usage: mise run demo-automation-panel -- allow|updates|deny|stop|expire [nested|drm]" >&2
    exit 2
fi

require_active_console() {
    if [[ ! -r /sys/class/tty/tty0/active || $(</sys/class/tty/tty0/active) != "tty$vt" ]]; then
        echo "The Linux virtual console must be active." >&2
        exit 2
    fi
}

if [[ $backend == drm ]]; then
    if [[ -n ${DISPLAY:-}${WAYLAND_DISPLAY:-}${WAYLAND_SOCKET:-} ||
          ${XDG_SESSION_TYPE:-tty} != tty || ! -t 0 || ! -t 1 ||
          ! $(tty) =~ ^/dev/tty([1-9][0-9]?)$ ]]; then
        echo "Run the DRM panel rehearsal from a dedicated Linux virtual console." >&2
        exit 2
    fi
    vt=${BASH_REMATCH[1]}
    require_active_console
    host_env=(DBUS_SYSTEM_BUS_ADDRESS=unix:path=/run/dbus/system_bus_socket "XDG_VTNR=$vt")
    for key in XDG_SEAT XDG_SESSION_ID; do
        if [[ -n ${!key:-} ]]; then host_env+=("$key=${!key}"); fi
    done
elif [[ -n ${WAYLAND_DISPLAY:-} ]]; then
    parent=$WAYLAND_DISPLAY
    if [[ $parent != /* ]]; then
        parent="${XDG_RUNTIME_DIR:?Missing parent runtime directory}/$parent"
    fi
    host_env=("WAYLAND_DISPLAY=$parent" KYLVER_TEST_NESTED_STOP_ESCAPE=1)
elif [[ -n ${DISPLAY:-} ]]; then
    host_env=("DISPLAY=$DISPLAY" "XAUTHORITY=${XAUTHORITY:-$HOME/.Xauthority}" KYLVER_TEST_NESTED_STOP_ESCAPE=1)
else
    echo "Start the nested rehearsal from a graphical session." >&2
    exit 2
fi
for tool in dbus-run-session python3 timeout; do
    [[ -x /usr/bin/$tool ]] || { echo "Missing /usr/bin/$tool" >&2; exit 2; }
done

CARGO_PROFILE_DEV_DEBUG_ASSERTIONS=true cargo build -p kylver -p kylver-shell -p kylver-broker -p kylverctl
umask 077
tmp=$(mktemp -d /tmp/kylver-panel.XXXXXXXX)
trap 'rm -rf -- "$tmp"' EXIT
mkdir -m700 -p "$tmp/run" "$tmp/bin" "$tmp/.config/kylver"
# Keep unrelated performance updates out of both the static and ticking fixtures.
printf '%s\n' '[extensions]' 'disabled = ["kylver.perf"]' >"$tmp/.config/kylver/shell.toml"
cp --reflink=auto "${CARGO_TARGET_DIR:-$PWD/target}/debug/"{kylver,kylver-shell,kylver-broker,kylverctl} "$tmp/bin/"
cp -r tests/fixtures/panel-inspection "$tmp/extensions"
if [[ $target == panel && $mode == updates ]]; then
    cp -r tests/fixtures/panel-updates/fixture.updates "$tmp/extensions/"
fi
cp scripts/demo-automation-panel.py "$tmp/verify.py"
cat >"$tmp/bin/demo-shell" <<'WRAPPER'
#!/bin/sh
# SPDX-License-Identifier: MIT
set -eu
: "${WAYLAND_SOCKET:?Missing private Wayland socket}"
unset KYLVER_TEST_LAUNCHER_INSPECTION KYLVER_TEST_PANEL_INSPECTION KYLVER_TEST_WINDOW_INSPECTION KYLVER_TEST_NESTED_STOP_ESCAPE XAUTHORITY
# Only the DRM compositor needs logind access.
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$HOME/no-system-bus"
exec "$HOME/bin/kylver-shell" --no-watchers --offline-primary-bar --extensions-dir "$HOME/extensions" "$@"
WRAPPER
chmod 700 "$tmp/bin/demo-shell"

run_session() {
    env -i HOME="$tmp" PATH="$tmp/bin:/usr/bin" LANG=C.UTF-8 USER="$(id -un)" \
        XDG_RUNTIME_DIR="$tmp/run" DBUS_SYSTEM_BUS_ADDRESS="unix:path=$tmp/no-system-bus" \
        PIPEWIRE_RUNTIME_DIR="$tmp/run" PULSE_SERVER="unix:$tmp/no-pulse" \
        KYLVER_SOCKET="$tmp/run/control.sock" RUST_LOG=info NO_COLOR=1 \
        dbus-run-session -- timeout --kill-after=4s 45s bash -s -- "$mode" "$backend" "$target" "${host_env[@]}" <<'SESSION'
# SPDX-License-Identifier: MIT
set -euo pipefail
mode=$1
backend=$2
target=$3
shift 3
cd "$HOME"
inspection=$target
value=1
if [[ $target == xwayland ]]; then
    inspection=window
    value=xwayland
fi
env "$@" "KYLVER_TEST_${inspection^^}_INSPECTION=$value" KYLVER_SHELL_BIN="$HOME/bin/demo-shell" \
    kylver --backend "$backend" --no-systemd --no-keyring --no-autostart \
    --control-socket "$KYLVER_SOCKET" --broker-bin "$HOME/bin/kylver-broker" >host.log 2>&1 &
host=$!
kylver-broker "--demo-$inspection-inspection" >broker.log 2>&1 &
broker=$!
cleanup() {
    # Keep timeout's monitored shell alive until all children exit or the group is killed.
    trap '' TERM
    kill "$broker" "$host" 2>/dev/null || true
    wait || true
}
trap cleanup EXIT
trap 'exit 143' TERM
python3 -I -u verify.py "$mode" "$backend" "$target"
SESSION
}

if [[ $backend == nested ]]; then
    if ! revision=$(git rev-parse --verify HEAD 2>/dev/null) ||
            [[ ! $revision =~ ^[0-9a-f]{40}([0-9a-f]{24})?$ ]]; then
        revision=unknown
    fi
    dirty=unknown
    if changes=$(git status --porcelain 2>/dev/null); then
        dirty=false
        if [[ -n $changes ]]; then dirty=true; fi
    fi
    mkdir -p target/automation-panel
    log=$(mktemp "$PWD/target/automation-panel/nested-$target-$mode.XXXXXXXX.log")
    printf 'revision=%s dirty=%s target=%s mode=%s backend=%s\n' \
        "$revision" "$dirty" "$target" "$mode" "$backend" >"$log"
    echo "Verification receipt at $log"
    echo "Opening a private nested desktop. Wait for the prompt instructions in this terminal."
    result=0
    run_session || result=$?
    printf 'exit_status=%s\n' "$result" >>"$log"
    exit "$result"
fi

require_active_console
revision=$(git rev-parse HEAD)
changes=$(git status --porcelain)
dirty=false
if [[ -n $changes ]]; then dirty=true; fi
mkdir -p target/automation-panel
log=$(mktemp "$PWD/target/automation-panel/$mode.XXXXXXXX.log")
printf 'revision=%s dirty=%s mode=%s backend=%s\n' "$revision" "$dirty" "$mode" "$backend" >"$log"

echo "The private DRM desktop will take over the displays for up to 45 seconds plus four seconds for cleanup."
echo "Check every display for STOP appearing and clearing. Record what you see."
case $mode in
    expire) echo "Leave the prompt untouched for 15 seconds." ;;
    deny) echo "Wait one second after the prompt appears, then press Escape to deny." ;;
    allow|updates) echo "Wait one second after the prompt appears, then click Allow for 10 seconds." ;;
    stop)
        echo "Wait one second after the prompt appears, then click Allow for 10 seconds."
        echo "One second after STOP appears, press Super+Escape or click STOP within five seconds."
        ;;
esac
echo "Verification log at $log"
echo "Starting in five seconds."
sleep 5
require_active_console
result=0
run_session >>"$log" || result=$?
printf 'exit_status=%s\n' "$result" >>"$log"
cat "$log"
echo "Verification log at $log"
exit "$result"
