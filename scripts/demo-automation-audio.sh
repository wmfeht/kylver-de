#!/usr/bin/env bash
# SPDX-License-Identifier: MIT

set -euo pipefail

mode=${1-}
backend=${2-nested}
if [[ $# -gt 2 || ! $mode =~ ^(allow|deny|stop)$ || ! $backend =~ ^(nested|drm)$ ]]; then
    echo "Usage: mise run demo-automation-audio -- allow|deny|stop [nested|drm]" >&2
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
          ${XDG_SESSION_TYPE:-tty} != tty || ! -t 0 || ! $(tty) =~ ^/dev/tty([1-9][0-9]?)$ ]]; then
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
for tool in busctl dbus-run-session jq sed timeout; do
    command -v "$tool" >/dev/null || { echo "Missing $tool" >&2; exit 2; }
done

CARGO_PROFILE_DEV_DEBUG_ASSERTIONS=true cargo build -p kylver -p kylver-shell -p kylver-broker -p kylverctl
tmp=$(mktemp -d /tmp/kylver-audio.XXXXXXXX)
trap 'rm -rf -- "$tmp"' EXIT
mkdir -m700 "$tmp/run" "$tmp/bin"
# The protected prompt accepts only short, printable executable paths.
cp --reflink=auto "${CARGO_TARGET_DIR:-$PWD/target}/debug/"{kylver,kylver-shell,kylver-broker,kylverctl} "$tmp/bin/"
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
chmod 700 "$tmp/bin/pw-dump"

if [[ $backend == drm ]]; then
    # Only the compositor needs the system bus for logind. Preserve the shell PID across exec.
    cat >"$tmp/bin/demo-shell" <<'WRAPPER'
#!/bin/sh
# SPDX-License-Identifier: MIT
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$HOME/no-system-bus"
exec "$HOME/bin/kylver-shell" "$@"
WRAPPER
    chmod 700 "$tmp/bin/demo-shell"
    host_env+=("KYLVER_SHELL_BIN=$tmp/bin/demo-shell")
fi

echo "Opening a private $backend desktop with a synthetic muted output at 50%."
case $mode in
    allow) echo "Click Allow once and wait for the red STOP badge to disappear." ;;
    deny) echo "Press Escape at the prompt within 15 seconds to deny the request." ;;
    stop) echo "Click Allow once. When the red STOP badge appears, press $stop_key or click STOP within one second." ;;
esac
if [[ $backend == drm ]]; then
    require_active_console "$vt"
    echo "Check every output. The demo exits within 40 seconds plus up to four seconds for cleanup."
fi
env -i HOME="$tmp" PATH="$tmp/bin:/usr/bin" LANG=C.UTF-8 USER="$(id -un)" \
    XDG_RUNTIME_DIR="$tmp/run" DBUS_SYSTEM_BUS_ADDRESS="unix:path=$tmp/no-system-bus" \
    PIPEWIRE_RUNTIME_DIR="$tmp/run" PULSE_SERVER="unix:$tmp/no-pulse" \
    KYLVER_EXTENSIONS_DIR="$PWD/extensions" KYLVER_SHELL_BIN="$tmp/bin/kylver-shell" \
    KYLVER_SOCKET="$tmp/run/control.sock" RUST_LOG=info NO_COLOR=1 \
    timeout --kill-after=4s 40s dbus-run-session -- bash -s -- "$backend" "${host_env[@]}" <<'SESSION'
# SPDX-License-Identifier: MIT
set -euo pipefail
backend=$1
shift
cd "$HOME"

env "$@" kylver --backend "$backend" --no-systemd --no-keyring --no-autostart \
    --control-socket "$KYLVER_SOCKET" --broker-bin "$HOME/bin/kylver-broker" >host.log 2>&1 &
host=$!
kylver-broker --demo-audio-inspection >broker.log 2>&1 &
broker=$!
trap 'kill "$broker" "$host" 2>/dev/null || true; wait || true' EXIT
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
        echo "Private Audio demo did not become ready." >&2
        exit 1
    fi
    sleep .1
done

kylverctl drive --socket "$socket" --stdio >replies.jsonl <<'REQUESTS'
{"id":1,"op":"hello","version":1,"request":["audio.inspect"]}
{"id":2,"op":"ui.inspect","scope":"audio.default_output"}
{"id":2,"op":"ui.inspect","scope":"audio.default_output"}
{"id":3,"op":"ui.inspect","scope":"audio.default_output"}
{"id":4,"op":"ui.inspect","ref":"device"}
{"id":5,"op":"desktop.snapshot"}
{"id":6,"op":"ui.screenshot","surface":"bar","delivery":"handle"}
{"id":7,"op":"ui.act","request_id":"test","ref":"device","expected_revision":1,"action":"set_muted","value":true}
{"id":8,"op":"ui.act","request_id":"test","ref":"device","expected_revision":1,"action":"set_muted","value":true}
REQUESTS
SESSION

cd "$tmp"
jq -ecs --arg mode "$mode" '
    def denied($id): {id:$id, ok:false, error:{code:"denied", message:"no active grant"}};
    def refused_action($id): denied($id) + {delivered:false};
    def decision:
        if $mode == "allow" then {id:2,ok:true,muted:true,volume_pct:50}
        else denied(2) end;
    select(.[0].id == 1 and .[0].ok == true and .[0].granted == [] and
           .[1:] == [decision, denied(2), denied(3), denied(4), denied(5), denied(6),
                     refused_action(7), refused_action(8)]) |
    (.[0] | {id,ok,granted}), .[1:][]
' replies.jsonl 2>/dev/null || { echo "Unexpected Audio demo replies." >&2; exit 1; }

if [[ $mode == deny ]]; then
    if ! grep -Fq "Audio inspection not approved" broker.log ||
        grep -Fq "STOP badge presented on all enabled outputs" host.log; then
        echo "Could not verify a refusal before badge presentation." >&2
        exit 1
    fi
    echo "No Audio data returned. Count this as a denial only if you dismissed the visible prompt before expiry."
else
    grep -Fq "STOP badge presented on all enabled outputs" host.log ||
        { echo "Missing STOP badge presentation." >&2; exit 1; }
    if [[ $mode == stop ]]; then
        trigger=$(sed -n 's/.*STOP badge stopped by user trigger="\([^"]*\)"$/\1/p' host.log)
        if [[ $trigger != click && $trigger != Super+Escape && $trigger != "$stop_key" ]]; then
            echo "Missing explicit emergency stop." >&2
            exit 1
        fi
        echo "Emergency stop confirmed via $trigger on $backend. No Audio data returned."
    else
        echo "Verified one approved read of the synthetic output."
    fi
fi
echo "The exact replay, fresh read, unissued device reference, snapshot, screenshot and both mute attempts were refused."
