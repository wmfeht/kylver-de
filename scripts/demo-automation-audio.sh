#!/usr/bin/env bash
# SPDX-License-Identifier: MIT

set -euo pipefail

mode=${1-}
backend=${2-nested}
if [[ $# -gt 2 || ! $mode =~ ^(allow|deny|stop|expire)$ || ! $backend =~ ^(nested|drm)$ ]]; then
    echo "Usage: mise run demo-automation-audio -- allow|deny|stop|expire [nested|drm]" >&2
    exit 2
fi

require_active_console() {
    if [[ ! -r /sys/class/tty/tty0/active || $(</sys/class/tty/tty0/active) != "tty$1" ]]; then
        echo "The Linux virtual console must be active." >&2
        exit 2
    fi
}

stop_key=Escape
if [[ $backend == drm ]]; then
    if [[ -n ${DISPLAY:-}${WAYLAND_DISPLAY:-}${WAYLAND_SOCKET:-} ||
          ${XDG_SESSION_TYPE:-tty} != tty || ! -t 0 || ! -t 1 ||
          ! $(tty) =~ ^/dev/tty([1-9][0-9]?)$ ]]; then
        echo "Run the DRM Audio demo from a dedicated Linux virtual console." >&2
        exit 2
    fi
    vt=${BASH_REMATCH[1]}
    require_active_console "$vt"
    stop_key=Super+Escape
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
    echo "Start this nested demo from a graphical session." >&2
    exit 2
fi
for tool in busctl dbus-run-session jq python3 timeout; do
    [[ -x /usr/bin/$tool ]] || { echo "Missing /usr/bin/$tool" >&2; exit 2; }
done

CARGO_PROFILE_DEV_DEBUG_ASSERTIONS=true cargo build -p kylver -p kylver-shell -p kylver-broker -p kylverctl
umask 077
tmp=$(mktemp -d /tmp/kylver-audio.XXXXXXXX)
trap 'rm -rf -- "$tmp"' EXIT
mkdir -m700 "$tmp/run" "$tmp/bin"
# The protected prompt accepts only short, printable executable paths.
cp --reflink=auto "${CARGO_TARGET_DIR:-$PWD/target}/debug/"{kylver,kylver-shell,kylver-broker,kylverctl} "$tmp/bin/"
cp scripts/demo-automation-audio.py "$tmp/verify.py"
cp scripts/demo-automation-panel.py "$tmp/panel.py"
cat >"$tmp/bin/pw-dump" <<'FIXTURE'
#!/bin/sh
# SPDX-License-Identifier: MIT
cat <<'JSON'
[
  {"id":1,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},
   "metadata":[{"subject":0,"key":"default.audio.sink","value":{"name":"demo"}}]},
  {"id":2,"type":"PipeWire:Interface:Node","info":{
   "props":{"node.name":"demo","media.class":"Audio/Sink","node.description":"Demo output"},
   "params":{"Props":[{"mute":true,"channelVolumes":[0.125,0.125]}]}}}
]
JSON
FIXTURE

cat >"$tmp/bin/demo-shell" <<'WRAPPER'
#!/bin/sh
# SPDX-License-Identifier: MIT
set -eu
: "${WAYLAND_SOCKET:?Missing private Wayland socket}"
unset KYLVER_TEST_NESTED_STOP_ESCAPE XAUTHORITY
# Only the DRM compositor needs logind access.
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$HOME/no-system-bus"
exec "$HOME/bin/kylver-shell" "$@"
WRAPPER
chmod 700 "$tmp/bin/pw-dump" "$tmp/bin/demo-shell"

run_session() {
    env -i HOME="$tmp" PATH="$tmp/bin:/usr/bin" LANG=C.UTF-8 USER="$(id -un)" \
        XDG_RUNTIME_DIR="$tmp/run" DBUS_SYSTEM_BUS_ADDRESS="unix:path=$tmp/no-system-bus" \
        PIPEWIRE_RUNTIME_DIR="$tmp/run" PULSE_SERVER="unix:$tmp/no-pulse" \
        KYLVER_EXTENSIONS_DIR="$PWD/extensions" KYLVER_SHELL_BIN="$tmp/bin/demo-shell" \
        KYLVER_TEST_AUDIO_INSPECTION=1 KYLVER_SOCKET="$tmp/run/control.sock" RUST_LOG=info NO_COLOR=1 \
        dbus-run-session -- timeout --kill-after=4s 45s bash -s -- "$mode" "$backend" "${host_env[@]}" <<'SESSION'
# SPDX-License-Identifier: MIT
set -euo pipefail
mode=$1
backend=$2
shift 2
cd "$HOME"

env "$@" kylver --backend "$backend" --no-systemd --no-keyring --no-autostart \
    --control-socket "$KYLVER_SOCKET" --broker-bin "$HOME/bin/kylver-broker" >host.log 2>&1 &
host=$!
kylver-broker --demo-audio-inspection >broker.log 2>&1 &
broker=$!
cleanup() {
    # Keep the monitored shell alive until all children exit or timeout kills the group.
    trap '' TERM
    kill "$broker" "$host" 2>/dev/null || true
    wait || true
}
trap cleanup EXIT
trap 'exit 143' TERM
socket="$XDG_RUNTIME_DIR/kylver-broker.sock"

ready() {
    [[ -S $socket && -S $KYLVER_SOCKET.broker.scene ]] &&
        busctl --user --timeout=1s introspect org.kylver.Shell.AgentConsent /org/kylver/Shell/AgentConsent |
            grep -F BeginAudioInspection >/dev/null &&
        kylverctl doctor --automation --socket "$socket" --json |
            jq -e '.automation | .compositor_ready and .granted == []' >/dev/null
}
for i in {1..100}; do
    if ready 2>/dev/null; then break; fi
    if ((i == 100)) || ! kill -0 "$host" "$broker" 2>/dev/null; then
        echo "Private Audio demo did not become ready." >verification-error
        exit 1
    fi
    sleep .1
done

python3 -I -u verify.py "$mode" "$backend" >evidence 2>verification-error
SESSION
}

revision=unknown
dirty=unknown
if head=$(git rev-parse --verify HEAD 2>/dev/null) && [[ $head =~ ^[0-9a-f]{40}([0-9a-f]{24})?$ ]]; then
    revision=$head
    if changes=$(git status --porcelain 2>/dev/null); then
        dirty=false
        if [[ -n $changes ]]; then dirty=true; fi
    fi
fi

echo "Opening a private $backend desktop with a synthetic muted output at 50%."
case $mode in
    allow) echo "Click Allow once and wait for the red STOP badge to disappear." ;;
    deny) echo "Press Escape at the prompt within 15 seconds to deny the request." ;;
    stop) echo "Click Allow once. When the red STOP badge appears, press $stop_key or click STOP within five seconds." ;;
    expire) echo "Leave the prompt untouched for 15 seconds." ;;
esac
if [[ $backend == drm ]]; then
    require_active_console "$vt"
    echo "Check each display for STOP appearing and clearing. The demo takes over the displays for up to 45 seconds plus four seconds for cleanup."
    echo "Starting in five seconds."
    sleep 5
    require_active_console "$vt"
fi

mkdir -p target/automation-audio
log=$(mktemp "$PWD/target/automation-audio/$backend-audio-$mode.XXXXXXXX.log")
printf 'revision=%s dirty=%s target=audio mode=%s backend=%s\n' \
    "$revision" "$dirty" "$mode" "$backend" >"$log"
result=0
run_session >"$tmp/session.log" 2>&1 || result=$?
if ((result == 0)) && [[ -s $tmp/evidence ]]; then
    cat "$tmp/evidence" >>"$log"
else
    if ((result == 0)); then result=1; fi
    if [[ -s $tmp/verification-error ]]; then
        tail -n 1 "$tmp/verification-error" >&2
    else
        echo "Private Audio verification did not finish." >&2
    fi
fi
printf 'exit_status=%s\n' "$result" >>"$log"
cat "$log"
echo "Verification receipt at $log"
exit "$result"
