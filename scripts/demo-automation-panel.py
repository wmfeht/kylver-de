#!/usr/bin/env python3
# SPDX-License-Identifier: MIT

import json
import re
import select
import socket
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent
CLI = ROOT / "bin/kylverctl"
BROKER = ROOT / "run/kylver-broker.sock"
PROMPT = {"id": 2, "op": "ui.inspect", "scope": "status_bar"}
PRESENTED = "STOP badge presented on all enabled outputs"


def check(condition, message):
    if not condition:
        raise SystemExit(message)


def host_log():
    return (ROOT / "host.log").read_text(errors="replace")


def ready():
    report = subprocess.check_output(
        [CLI, "doctor", "--automation", "--socket", BROKER, "--json"], timeout=3
    )
    data = json.loads(report)["automation"]
    check(data["granted"] == [], "Unexpected grants on a fresh connection.")
    return data["compositor_ready"]


def mounted_bar():
    panels = subprocess.check_output(
        [CLI, "--socket", ROOT / "run/control.sock", "--json", "shell", "list"], timeout=3
    )
    bars = [p for p in json.loads(panels)["data"]
            if p["role"] == "bar" and p["visible"] and p["width"] and p["height"]]
    return bars[0] if len(bars) == 1 else None


def await_ready(*, stable=False):
    deadline = time.monotonic() + 10
    previous = None
    while time.monotonic() < deadline:
        bar = None
        if BROKER.is_socket() and (ROOT / "run/control.sock.broker.scene").is_socket() and ready():
            bar = mounted_bar()
        if bar and (not stable or bar == previous):
            return bar
        previous = bar
        time.sleep(0.1)
    raise SystemExit("Private broker and shell did not become ready.")


def send(stream, request):
    stream.write(json.dumps(request).encode() + b"\n")
    stream.flush()


def receive(stream, expected_id):
    frame = stream.readline(262145)
    check(frame.endswith(b"\n"), f"Missing or oversized reply for request {expected_id}.")
    reply = json.loads(frame)
    check(reply["id"] == expected_id, "Mismatched reply ID.")
    return reply


def exchange(stream, request):
    send(stream, request)
    return receive(stream, request["id"])


def denied(reply, mutation=False):
    keys = {"id", "ok", "error"}
    if mutation:
        keys.add("delivered")
        check(reply.get("delivered") is False, "Missing proof that the action was refused.")
    check(set(reply) == keys and reply["ok"] is False and reply["error"]["code"] == "denied"
          and set(reply["error"]) <= {"code", "message"},
          f"Expected a refusal without data for request {reply['id']}.")


def prompt(client, stream, mode):
    instructions = {
        "allow": "Click Allow for 10 seconds and keep the nested window focused.",
        "deny": "Press Escape to deny the request.",
        "expire": "Leave the prompt untouched for 15 seconds.",
        "stop": "Click Allow for 10 seconds. Keep the nested window focused until told to stop.",
    }
    started = time.monotonic()
    send(stream, PROMPT)
    while not select.select([client], [], [], 0.05)[0]:
        if not ready() and "Protected status bar prompt committed" in host_log():
            break
        check(time.monotonic() - started < 5, "The protected prompt did not appear.")
    else:
        raise SystemExit("Readiness never dropped. Wait for the prompt instructions before responding.")
    blocked = time.monotonic()
    print("Readiness blocked.", instructions[mode])
    if mode == "expire":
        while time.monotonic() - blocked < 14:
            check(not select.select([client], [], [], 0.25)[0], "Early decision on an idle prompt.")
            check(not ready(), "Readiness returned before expiry.")
    reply = receive(stream, PROMPT["id"])
    if mode == "deny":
        check(time.monotonic() - started < 15, "The prompt expired before manual denial.")
    await_ready()
    return reply


def approved(stream, first, mode):
    check(first["ok"] and PRESENTED in host_log(), "Expected a read after STOP presentation.")
    surface = first["surface"]
    check(surface and surface != PROMPT["scope"], "Missing opaque surface.")
    check(not any(control["actions"] for control in first["controls"]), "Unexpected actions.")
    frame = json.dumps(first)
    check(not any(value in frame for value in ("private-", "fixture-plain", "fixture-secret")),
          "A private field was disclosed.")
    button, = [c for c in first["controls"] if c.get("name") == "Check panel" and c["role"] == "button"]
    snapshot = {"id": 3, "op": "desktop.snapshot", "scope": surface}
    scene = exchange(stream, snapshot)
    found = exchange(stream, {"id": 4, "op": "ui.find", "within": {"surface": surface},
                              "name": "Check panel", "role": "button"})
    for reply in [scene, found]:
        check(reply["ok"] and all(reply[key] == first[key]
                                  for key in ("frame_id", "semantic_revision", "surface")),
              "Expected the same committed bar frame.")
    check(found["ref"] == button["ref"], "Control reference changed.")
    denied(exchange(stream, {"id": 5, "op": "ui.inspect", "scope": "other"}))
    denied(exchange(stream, {"id": 6, "op": "ui.screenshot", "surface": surface, "delivery": "handle"}))
    denied(exchange(stream, {"id": 7, "op": "ui.act", "ref": button["ref"], "action": "activate",
                             "request_id": "demo", "expected_revision": button["revision"]}), mutation=True)
    print("Verified the approved frame and refusal of another surface, a screenshot and an action.")
    wait = {"id": 8, "op": "ui.wait", "until": {"surface": surface, "stable_ms": 5000}}
    if mode == "stop":
        check("STOP badge stopped by user" not in host_log(), "STOP preceded the wait.")
        send(stream, wait)
        print("Press Escape or click STOP now, within five seconds.")
        reply = receive(stream, wait["id"])
        trigger = re.search(r'STOP badge stopped by user trigger="(click|Escape|Super\+Escape)"', host_log())
        check(trigger, "The wait ended without an explicit STOP. Keep focus and stop within five seconds.")
        denied(reply)
        denied(exchange(stream, snapshot))
        denied(exchange(stream, {"id": 9, "op": "ui.inspect", "ref": button["ref"]}))
        denied(exchange(stream, {"id": 10, "op": "ui.inspect", "scope": surface}))
        print(f"STOP via {trigger[1]} interrupted the wait. Snapshot replay, stale reference and fresh read were refused.")
    else:
        wait["until"]["stable_ms"] = 1500
        stable = exchange(stream, wait)
        check(stable["ok"] and stable["stable_ms"] == 1500 and stable["surface"] == surface
              and stable["frame_id"] == first["frame_id"],
              "The approved frame changed during the wait.")
        print("The approved frame remained stable for 1.5 seconds.")


def rehearse(client, stream, mode):
    hello = exchange(stream, {"id": 1, "op": "hello", "version": 1, "request": ["inspect"]})
    check(hello["ok"] and hello["granted"] == [], "Expected zero initial grants.")
    reply = prompt(client, stream, mode)
    if mode in ("deny", "expire"):
        denied(reply)
        check(PRESENTED not in host_log(), "Unexpected STOP presentation without consent.")
        denied(exchange(stream, {"id": 3, "op": "ui.inspect", "scope": "status_bar"}))
        print("Readiness recovered. No data was returned on the request or retry.")
    else:
        approved(stream, reply, mode)
    denied(exchange(stream, PROMPT))
    print("The original request could not be replayed.")


def main(mode):
    bar = await_ready(stable=True)
    print(f"Test bar on {bar['output_name']} at {bar['width']}×{bar['height']} logical pixels.")
    command = [CLI, "drive", "--socket", BROKER, "--stdio"]
    client, peer = socket.socketpair()
    with client, peer, subprocess.Popen(command, stdin=peer, stdout=peer) as child:
        peer.close()
        client.settimeout(21)
        try:
            with client.makefile("rwb") as stream:
                rehearse(client, stream, mode)
        finally:
            client.close()
            try:
                status = child.wait(3)
            except subprocess.TimeoutExpired:
                child.kill()
                raise
        check(status == 0, "The CLI exited unexpectedly.")


if __name__ == "__main__":
    main(sys.argv[1])
