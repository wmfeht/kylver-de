#!/usr/bin/env python3
# SPDX-License-Identifier: MIT

import json
import re
import runpy
import select
import socket
import subprocess
import sys
import time
from pathlib import Path
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parent
PANEL = "panel.py" if Path(__file__).name == "verify.py" else "demo-automation-panel.py"
panel = SimpleNamespace(**runpy.run_path(str(ROOT / PANEL)))
check = panel.check
PROMPT = "Audio demo prompt requested"
APPROVED = "Audio demo approved"
DENIED = "Audio demo denied by user"
REFUSED = "Audio inspection not approved"
INSPECT = dict(id=2, op="ui.inspect", scope="audio.default_output")
MUTE = dict(id=7, op="ui.act", request_id="test", ref="device",
            expected_revision=1, action="set_muted", value=True)
REQUESTS = (
    dict(id=1, op="hello", version=1, request=["audio.inspect"]),
    INSPECT, INSPECT, dict(INSPECT, id=3), dict(id=4, op="ui.inspect", ref="device"),
    dict(id=5, op="desktop.snapshot"),
    dict(id=6, op="ui.screenshot", surface="bar", delivery="handle"),
    MUTE, dict(MUTE, id=8),
)


def unique_fields(pairs):
    fields = dict(pairs)
    check(len(fields) == len(pairs), "Duplicate Audio reply field.")
    return fields


def expected_reply(index, mode, reply):
    if index == 0:
        session, expiry = reply.get("session"), reply.get("expires_in_s")
        check(isinstance(session, str) and re.fullmatch(r"s[0-9]+-[0-9]+", session)
              and type(expiry) is int and 0 < expiry <= 120, "Invalid Audio session.")
        return dict(id=1, ok=True, version=1, session=session, expires_in_s=expiry,
                    environment="live", timing="realtime", isolation="local-unconfined",
                    max_outcome_strength="accepted", granted=[], delivery_modes=[],
                    limits=dict(max_request_bytes=65536, max_reply_bytes=262144, max_inline_png_bytes=49152,
                                max_sequence_steps=16, max_sequence_ms=5000, max_wait_ms=15000))
    if index == 1 and mode == "allow":
        return dict(id=2, ok=True, muted=True, volume_pct=50)
    request = REQUESTS[index]
    denied = dict(id=request["id"], ok=False, error=dict(code="denied", message="no active grant"))
    if request["op"] == "ui.act":
        denied["delivered"] = False
    return denied


def verify_reply(frame, index, mode):
    check(frame.endswith(b"\n") and len(frame) <= 262144, "Missing or oversized Audio reply.")
    try:
        reply = json.loads(frame, object_pairs_hook=unique_fields)
    except ValueError:
        raise SystemExit("Malformed Audio reply.") from None
    check(isinstance(reply, dict), "Invalid Audio reply.")
    expected = expected_reply(index, mode, reply)
    # JSON equality keeps false distinct from 0, and true from 1.
    check(json.dumps(reply, sort_keys=True) == json.dumps(expected, sort_keys=True),
          f"Unexpected Audio reply at step {index + 1}.")


def verify_expiry(client):
    start = time.monotonic()
    blocked = False
    while not select.select([client], [], [], 0.2)[0]:
        elapsed = time.monotonic() - start
        check(elapsed < 20, "Audio expiry timed out.")
        if elapsed < 14:
            if panel.ready():
                check(not blocked and elapsed < 2, "Expected a protected Audio prompt until expiry.")
            else:
                blocked = True
    check(blocked and time.monotonic() - start >= 14.9, "Audio decision arrived before expiry.")


def drive(mode):
    command = [panel.CLI, "drive", "--socket", panel.BROKER, "--stdio"]
    client, peer = socket.socketpair()
    with client, peer, subprocess.Popen(command, stdin=peer, stdout=peer, stderr=subprocess.DEVNULL) as child:
        peer.close()
        client.settimeout(27)
        try:
            with client.makefile("rwb") as stream:
                for index, request in enumerate(REQUESTS):
                    panel.send(stream, request)
                    if index == 1 and mode == "expire":
                        verify_expiry(client)
                    verify_reply(stream.readline(262145), index, mode)
                client.shutdown(socket.SHUT_WR)
                check(stream.read(1) == b"", "Unexpected trailing Audio reply.")
            check(child.wait(3) == 0, "Audio CLI failed.")
        finally:
            if child.poll() is None:
                child.kill()


def layout():
    displays = {}
    for output in panel.fixture_query("monitor", "list"):
        if not output["enabled"]:
            continue
        name = output["name"]
        check(isinstance(name, str) and re.fullmatch(r"[\w.:-]+", name, re.ASCII)
              and name not in displays and not output.get("mirror_of"),
              "Expected distinct independent DRM outputs.")
        displays[name] = {k: output[k] for k in panel.DISPLAY_FIELDS}
        check(all(type(v) is int for k, v in displays[name].items() if k != "name"),
              "Invalid DRM display geometry.")
    check(displays, "No enabled DRM display.")
    return displays


def marker(log, text, count):
    check(log.splitlines().count(text) == log.count(text) == count, "Unexpected Audio decision evidence.")


def verify_decision(mode, backend, host, broker):
    approved = mode in ("allow", "stop")
    marker(broker, PROMPT, 1)
    marker(broker, APPROVED, int(approved))
    marker(host, DENIED, int(mode == "deny"))
    if mode != "expire":
        marker(broker, REFUSED, int(mode == "deny"))
    if approved:
        check(broker.index(PROMPT) < broker.index(APPROVED), "Audio approval preceded the request.")
    check(host.count(panel.PRESENTED) == int(approved), "Unexpected STOP presentation count.")
    if backend == "nested" or not approved:
        check(panel.DRM_MARKER not in host, "Unexpected DRM receipt.")
    if mode == "stop":
        trigger = panel.stop_trigger(host, backend)
        check(host.index(panel.PRESENTED) < host.index(panel.STOPPED)
              and (backend == "drm" or trigger in ("Escape", "click")), "Unexpected STOP trigger.")
        return trigger
    check(panel.STOPPED not in host, "Unexpected user STOP.")
    return None


def verify_drm(host, displays, trigger):
    events = panel.drm_events(host)
    check(events and events[0].keys() == {"event", "epoch", "outputs"}
          and events[0]["event"] == "presented" and host.index(panel.PRESENTED) < host.index(panel.DRM_MARKER),
          "Expected a DRM presentation for the approved Audio read.")
    shown = events[0]
    if trigger == "click":
        check(host.index(panel.STOPPED) < host.find(panel.DRM_MARKER, host.index(panel.DRM_MARKER) + 1),
              "Audio click receipt preceded STOP.")
    panel.verify_clear(host, shown, trigger, displays)
    print("DRM receipt", json.dumps(shown, sort_keys=True))


def await_clearance(mode):
    deadline = time.monotonic() + 3
    while time.monotonic() < deadline:
        host = panel.host_log()
        count = 3 if mode == "stop" and 'trigger="click"' in host else 2
        if host.count(panel.DRM_MARKER) >= count:
            time.sleep(1)
            return
        time.sleep(0.05)
    raise SystemExit("Timed out waiting for Audio DRM clearance.")


def run(mode, backend):
    check(mode in ("allow", "stop", "deny", "expire") and backend in ("nested", "drm"),
          "Invalid Audio mode or backend.")
    displays = layout() if backend == "drm" else None
    drive(mode)
    if displays and mode in ("allow", "stop"):
        await_clearance(mode)
    deadline = time.monotonic() + 3
    while not panel.ready():
        check(time.monotonic() < deadline, "Readiness did not recover after the Audio prompt.")
        time.sleep(0.1)
    host = panel.host_log()
    broker = (ROOT / "broker.log").read_text(errors="replace")
    trigger = verify_decision(mode, backend, host, broker)
    if displays:
        check(displays == layout(), "The enabled DRM displays changed.")
        if mode in ("allow", "stop"):
            verify_drm(host, displays, trigger)
        else:
            print("DRM displays", json.dumps(list(displays.values()), sort_keys=True))
    if mode == "allow":
        print("Verified one approved read of the synthetic muted output at 50%.")
    elif mode == "stop":
        print(f"Emergency stop confirmed via {trigger} on {backend}. No Audio data returned.")
    else:
        print("Verified explicit denial." if mode == "deny" else "Verified unattended expiry.")
        print("No STOP presentation or Audio data.")
    print("The exact replay, fresh read, unissued device reference, snapshot, screenshot and both mute attempts were refused.")


if __name__ == "__main__":
    try:
        run(*sys.argv[1:])
    except Exception:
        raise SystemExit("Audio rehearsal failed during private verification.") from None
