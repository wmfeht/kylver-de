#!/usr/bin/env python3
# SPDX-License-Identifier: MIT

import json
import os
import re
import select
import socket
import subprocess
import sys
import time
from contextlib import contextmanager
from pathlib import Path

ROOT = Path(__file__).resolve().parent
CLI = ROOT / "bin/kylverctl"
BROKER = ROOT / "run/kylver-broker.sock"
PROMPT = {"id": 2, "op": "ui.inspect", "scope": "status_bar"}
LAUNCHER_PROMPT = {"id": 2, "op": "ui.inspect", "scope": "launcher"}
LAUNCHER_COMMITTED = "Protected launcher prompt committed"
WINDOW_PROMPT = {"id": 2, "op": "desktop.snapshot", "scope": "focused_window"}
WINDOW_COMMITTED = "Protected window prompt committed"
WINDOW_UPDATES = dict(WINDOW_PROMPT, scope="focused_window_updates")
UPDATES_COMMITTED = "Protected window updates prompt committed"
XWAYLAND_COMMITTED = "Protected XWayland window prompt committed"
XWAYLAND_UPDATES_COMMITTED = "Protected XWayland window updates prompt committed"
XWAYLAND_TITLE = "XWayland test"
COMMITTED = "Protected status bar prompt committed"
STOPPED = "STOP badge stopped by user"
DRM_MARKER = "PANEL_DRM "
DISPLAY_FIELDS = {"name", "x", "y", "width", "height", "scale_120", "transform"}
PRESENTED = "STOP badge presented on all enabled outputs"


def check(condition, message):
    if not condition:
        raise SystemExit(message)


def host_log():
    return (ROOT / "host.log").read_text(errors="replace")


def drm_layout(bar_output):
    monitors = subprocess.check_output(
        [CLI, "--socket", ROOT / "run/control.sock", "--json", "monitor", "list"], timeout=3
    )
    layout = {}
    for output in json.loads(monitors)["data"]:
        if not output["enabled"]:
            continue
        name = output["name"]
        check(isinstance(name, str) and re.fullmatch(r"[\w.:-]+", name, re.ASCII)
              and not output.get("mirror_of") and name not in layout,
              "DRM requires independent outputs with distinct names.")
        layout[name] = {k: output[k] for k in DISPLAY_FIELDS}
    check(bar_output in layout, "Test bar is missing from the DRM layout.")
    return layout


def drm_event(line, number):
    def unique_fields(pairs):
        fields = dict(pairs)
        check(len(fields) == len(pairs), f"Duplicate field in DRM receipt at line {number}.")
        return fields

    # Smithay enters a device span while dispatching the VBlank that confirms clearance.
    message = re.fullmatch(
        r"\S+ +INFO (?:drm_(?:atomic|legacy): )?kylver_compositor(?:::\w+)*: PANEL_DRM (.+)\n", line
    )
    check(message, f"Malformed DRM receipt line {number}.")
    try:
        event = json.loads(message[1], object_pairs_hook=unique_fields)
    except ValueError:
        raise SystemExit(f"Invalid DRM receipt JSON at line {number}.") from None
    check(isinstance(event, dict) and type(event.get("epoch")) is int
          and 0 < event["epoch"] < 2**64, f"Invalid DRM receipt epoch at line {number}.")
    return event


def drm_events(log):
    return [drm_event(line, number) for number, line in enumerate(log.splitlines(keepends=True), 1)
            if DRM_MARKER in line]


def drm_outputs(records, layout):
    check(isinstance(records, list) and len(records) == len(layout), "Incomplete DRM output list.")
    outputs = {}
    for record in records:
        check(isinstance(record, dict) and record.keys() == DISPLAY_FIELDS | {"id"}
              and isinstance(record["name"], str)
              and all(type(v) is int for k, v in record.items() if k != "name")
              and 0 < record["id"] < 2**32 and record["id"] not in outputs,
              "Invalid or duplicate DRM output record.")
        check(layout.get(record["name"]) == {k: record[k] for k in DISPLAY_FIELDS},
              "DRM receipt disagrees with the active display configuration.")
        outputs[record["id"]] = record
    check({o["name"] for o in outputs.values()} == layout.keys(), "Missing or duplicate DRM display.")
    return outputs


def presentation(log, layout):
    events = drm_events(log)
    check(log.count(COMMITTED) == 1 and len(events) == 1
          and events[0].keys() == {"event", "epoch", "outputs"}
          and events[0]["event"] == "presented" and 0 <= log.find(COMMITTED) < log.find(DRM_MARKER)
          and STOPPED not in log, "Expected one DRM presentation after the protected prompt.")
    event = events[0]
    drm_outputs(event["outputs"], layout)
    return event


def stop_trigger(log, backend):
    triggers = re.findall(r'STOP badge stopped by user trigger="(click|Escape|Super\+Escape)"$', log, re.M)
    check(len(triggers) == log.count(STOPPED) == 1, "Expected one explicit STOP during the wait.")
    check(backend != "drm" or triggers[0] != "Escape", "DRM requires Super+Escape or a primary click.")
    return triggers[0]


def verify_clear(log, shown, trigger, layout):
    events = drm_events(log)
    clicked = trigger == "click"
    check(len(events) == (3 if clicked else 2) and events[0] == shown,
          "Unexpected DRM receipt sequence.")
    if trigger:
        check(stop_trigger(log, "drm") == trigger
              and log.find(DRM_MARKER) < log.find(STOPPED) < log.rfind(DRM_MARKER),
              "STOP trigger outside the verified DRM presentation.")
    else:
        check(STOPPED not in log, "Unexpected STOP during an approved read.")
    outputs = drm_outputs(shown["outputs"], layout)
    clear = events[-1]
    check(clear.keys() == shown.keys() and clear["event"] == "cleared"
          and clear["epoch"] == shown["epoch"] and drm_outputs(clear["outputs"], layout) == outputs,
          "Missing or stale DRM clearance.")
    if clicked:
        click = events[1]
        check(click.keys() == {"event", "epoch", "id"} and click["event"] == "click"
              and click["epoch"] == shown["epoch"] and type(click["id"]) is int
              and click["id"] in outputs, "Missing or invalid DRM click target.")
        print("STOP clicked on", outputs[click["id"]]["name"])
    print("DRM badge cleared on all presented displays for epoch", shown["epoch"])


def await_clear(shown, trigger, layout):
    deadline = time.monotonic() + 3
    while time.monotonic() < deadline:
        log = host_log()
        if log.count(DRM_MARKER) >= (3 if trigger == "click" else 2):
            time.sleep(1)
            verify_clear(host_log(), shown, trigger, layout)
            return
        time.sleep(0.05)
    raise SystemExit("Timed out waiting for DRM STOP clearance.")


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


def private_display():
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        displays = [p for p in (ROOT / "run").glob("wayland-*") if p.is_socket() and not p.is_symlink()]
        if len(displays) == 1 and (ROOT / "run/control.sock").is_socket() and mounted_bar():
            return str(displays[0])
        time.sleep(0.1)
    raise SystemExit("The private display and status bar did not appear.")


def fixture_window(child, expected_id, xwayland):
    check(child.poll() is None, "The disposable window closed early.")
    report = subprocess.check_output(
        [CLI, "--socket", ROOT / "run/control.sock", "--json", "window", "list"], timeout=3
    )
    windows = json.loads(report)["data"]
    if expected_id is None and (not windows or not windows[0].get("app_id")):
        return None
    check(len(windows) == 1, "Expected only one disposable window.")
    window = windows[0]
    if xwayland:
        if expected_id is None and not window.get("title"):
            return None
        check(window["app_id"] == "zenity" and window["title"] == XWAYLAND_TITLE,
              "Expected the disposable XWayland window.")
    else:
        check(window["app_id"] == "private.fixture", "Expected the disposable Foot window.")
    check(type(window["id"]) is int and window["id"] >= 0
          and (expected_id is None or window["id"] == expected_id), "The fixture window changed.")
    return window


def settled_window(child, xwayland, expected_id=None, original_bounds=None):
    deadline = time.monotonic() + (10 if expected_id is None else 3)
    previous = None
    while time.monotonic() < deadline:
        window = fixture_window(child, expected_id, xwayland)
        if window and window == previous and window["focused"] and not window["settling"]:
            bounds = window["visual_bounds_logical"]
            check(isinstance(bounds, list) and len(bounds) == 4 and all(type(v) is int for v in bounds)
                  and min(bounds[2:]) > 0, "Invalid fixture window geometry.")
            if original_bounds is None or (window["floating"] is True and bounds != original_bounds):
                return window
        previous = window
        time.sleep(0.1)
    raise SystemExit("Expected one settled, focused fixture window.")


class FixtureWindow:
    def __init__(self, child, xdisplay=None):
        self.child = child
        self.xdisplay = xdisplay
        window = settled_window(child, xdisplay is not None)
        self.identifier = window["id"]
        self.bounds = window["visual_bounds_logical"]

    def float_window(self):
        window = fixture_window(self.child, self.identifier, self.xdisplay is not None)
        check(window["focused"] and not window["settling"] and window["floating"] is False
              and window["visual_bounds_logical"] == self.bounds, "Expected the original tiled window.")
        # The isolated fixture changes the layout independently of the read-only broker session.
        result = subprocess.check_output(
            [CLI, "--socket", ROOT / "run/control.sock", "--json", "window", "float", str(self.identifier)],
            timeout=3,
        )
        check(json.loads(result)["status"] == "ok", "Could not float the fixture window.")
        changed = settled_window(self.child, self.xdisplay is not None, self.identifier, self.bounds)
        return changed["visual_bounds_logical"]


@contextmanager
def disposable_client(command, env):
    with subprocess.Popen(command, env=env,
                          stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as child:
        try:
            yield child
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(2)
                except subprocess.TimeoutExpired:
                    child.kill()


def foot_client(display, suffix=""):
    command = ["/usr/bin/foot", "-o", "cursor.blink=no", f"--app-id=private.fixture{suffix}",
               f"--title=Window fixture{suffix}", "/usr/bin/sleep", "35"]
    return disposable_client(command, dict(os.environ, WAYLAND_DISPLAY=display))


@contextmanager
def window_fixture():
    with foot_client(private_display()) as child:
        yield FixtureWindow(child)


def fixture_query(*args):
    result = subprocess.check_output([CLI, "--socket", ROOT / "run/control.sock", "--json", *args], timeout=3)
    report = json.loads(result)
    check(report["status"] == "ok", "Private fixture command failed.")
    return report.get("data")


def private_xdisplay():
    private_display()
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        display = fixture_query("status").get("xwayland_display")
        if display is not None:
            check(isinstance(display, str) and re.fullmatch(r":[0-9]+", display),
                  "Invalid private XWayland display.")
            return display
        time.sleep(0.1)
    raise SystemExit("The private XWayland display did not appear.")


@contextmanager
def xwayland_fixture(expected_display=None):
    display = private_xdisplay()
    check(expected_display is None or display == expected_display, "The XWayland display changed.")
    env = dict(os.environ, DISPLAY=display, GDK_BACKEND="x11", GSK_RENDERER="cairo", GTK_A11Y="none",
               DBUS_SESSION_BUS_ADDRESS=f"unix:path={ROOT}/no-fixture-bus")
    for key in ("WAYLAND_SOCKET", "WAYLAND_DISPLAY", "XAUTHORITY"):
        env.pop(key, None)
    command = ["/usr/bin/zenity", "--info", f"--title={XWAYLAND_TITLE}",
               "--text=Disposable XWayland window", "--timeout=35"]
    with disposable_client(command, env) as child:
        yield FixtureWindow(child, display)


def settled_results(children):
    deadline = time.monotonic() + 4
    previous = None
    while time.monotonic() < deadline:
        check(all(child.poll() is None for child in children.values()), "A launcher fixture closed early.")
        windows = fixture_query("window", "list")
        ids = {w.get("app_id"): w["id"] for w in windows}
        if (len(windows) == len(children) and ids.keys() == children.keys()
                and len(set(ids.values())) == len(children) and windows == previous
                and all(not w["settling"] for w in windows)
                and (len(children) == 1 or sum(w["focused"] for w in windows) == 1)):
            return ids
        previous = windows
        time.sleep(0.1)
    raise SystemExit("The disposable launcher windows did not settle.")


def show_windows():
    fixture_query("launcher", "show", "windows")
    deadline = time.monotonic() + 4
    while time.monotonic() < deadline:
        launchers = [p for p in fixture_query("shell", "list") if p["role"] == "launcher" and p["visible"]]
        if (len(launchers) == 1 and launchers[0]["panel_id"] == "launcher"
                and launchers[0]["width"] and launchers[0]["height"]):
            return
        time.sleep(0.1)
    raise SystemExit("The private launcher did not open.")


class LauncherWindows:
    def __init__(self, first, second):
        self.first = first
        self.remaining = {"private.fixture2": second}
        ids = settled_results({"private.fixture1": first, **self.remaining})
        self.survivor = ids["private.fixture2"]
        show_windows()

    def remove_result(self):
        check(self.first.poll() is None, "The first window closed before the selection check.")
        self.first.terminate()
        self.first.wait(timeout=2)
        check(settled_results(self.remaining)["private.fixture2"] == self.survivor,
              "The remaining launcher window was replaced.")


@contextmanager
def launcher_fixture():
    display = private_display()
    with foot_client(display, "1") as first, foot_client(display, "2") as second:
        yield LauncherWindows(first, second)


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


def prompt(client, stream, mode, backend, request=PROMPT, committed=COMMITTED):
    instructions = {
        "allow": "Click Allow for 10 seconds and keep the nested window focused.",
        "updates": "Click Allow for 10 seconds and watch the counter change.",
        "deny": "Press Escape to deny the request.",
        "expire": "Leave the prompt untouched for 15 seconds.",
        "stop": "Click Allow for 10 seconds. Keep the nested window focused until told to stop.",
    }
    if request == LAUNCHER_PROMPT:
        instructions["allow"] = ("Click Allow for 10 seconds. Keep the mouse still and watch the launcher "
                                 "change from two windows to one.")
    if request == WINDOW_PROMPT and mode in ("allow", "stop"):
        instructions[mode] = "Click Allow for 10 seconds, then keep the mouse still and the desktop focused."
    if committed == XWAYLAND_COMMITTED:
        instructions["allow"] = ("Click Allow for 10 seconds. Keep the mouse still and watch the "
                                 "XWayland window close and reopen with the same title.")
    if request == WINDOW_UPDATES:
        instructions["updates"] = ("Click Allow for 10 seconds. Watch the test window switch to floating. "
                                   "Keep the mouse still and the desktop focused.")
    started = time.monotonic()
    send(stream, request)
    while not select.select([client], [], [], 0.05)[0]:
        if not ready() and committed in host_log():
            break
        check(time.monotonic() - started < 5, "The protected prompt did not appear.")
    else:
        raise SystemExit("The check missed the protected prompt. Pause before responding and retry.")
    blocked = time.monotonic()
    print("Readiness blocked.", instructions[mode] if backend == "nested" else "Protected prompt on DRM.")
    if mode == "expire":
        while time.monotonic() - blocked < 14:
            check(not select.select([client], [], [], 0.25)[0], "Early decision on an idle prompt.")
            check(not ready(), "Readiness returned before expiry.")
    reply = receive(stream, request["id"])
    received = time.monotonic()
    if mode == "deny":
        check(time.monotonic() - started < 15, "The prompt expired before manual denial.")
    await_ready()
    if committed == XWAYLAND_COMMITTED and mode == "allow":
        check(time.monotonic() - received < 1.5, "Readiness took too long for a replacement check.")
    return reply


def inspect_controls(view):
    controls = view["controls"]
    check(all(c["actions"] == [] and "test_key" not in c and "value" not in c for c in controls),
          "Unexpected actions or private metadata.")
    frame = json.dumps(view)
    check(not any(value in frame for value in ("private-", "fixture-plain", "fixture-secret")),
          "A private field was disclosed.")
    buttons = [c for c in controls if c["role"] == "button" and c.get("name") == "Check panel"]
    check(len(buttons) == 1, "Missing or ambiguous privacy fixture button.")
    return buttons[0]


def counter(view):
    ticks = [c for c in view["controls"] if c["role"] == "button"
             and re.fullmatch(r"Tick [0-9]+", c.get("name") or "")]
    check(len(ticks) == 1 and ticks[0].get("ref"), "Expected one named counter button.")
    return int(ticks[0]["name"][5:]), ticks[0]["ref"]


class UpdateReads:
    def __init__(self, stream):
        self.stream = stream
        self.last_id = PROMPT["id"]
        self.retries = 2

    def retry_stale(self, reply):
        error = reply.get("error") or {}
        if error.get("code") != "stale_frame":
            return False
        check(reply.keys() == {"id", "ok", "error"} and reply["ok"] is False
              and set(error) <= {"code", "message"}
              and error.get("message", "") in ("", "panel frame changed", "panel query failed"),
              "Expected a stale frame refusal without data.")
        check(self.retries > 0, "No retries left for a superseded panel frame.")
        self.retries -= 1
        return True

    def send(self, **request):
        check(self.last_id < 9, "The panel read limit was reached.")
        self.last_id += 1
        return exchange(self.stream, dict(request, id=self.last_id))

    def read(self, **request):
        while True:
            reply = self.send(**request)
            if not self.retry_stale(reply):
                return reply

    def wait(self, surface, stable_ms, timeout_ms):
        started = time.monotonic_ns()
        deadline = started + timeout_ms * 1_000_000
        until = {"surface": surface, "stable_ms": stable_ms}
        while True:
            remaining = (deadline - started) // 1_000_000
            check(remaining >= stable_ms, "A fresh wait would exceed the original deadline.")
            reply = self.send(op="ui.wait", until=until, timeout_ms=remaining)
            if not self.retry_stale(reply):
                minimum = stable_ms if reply["ok"] else remaining
                check(time.monotonic_ns() - started >= minimum * 1_000_000,
                      "The wait ended before its deadline.")
                return reply
            started = time.monotonic_ns()


def verify_updates(reads, first):
    surface = first["surface"]
    initial, old_ref = counter(first)
    snapshot = {"op": "desktop.snapshot", "scope": surface}
    before = reads.read(**snapshot)
    check(before["ok"] and before["surface"] == surface and type(before.get("cursor")) is int,
          "Expected a snapshot cursor for the approved bar.")
    busy = reads.wait(surface, 1300, 1600)
    check(busy.keys() == {"id", "ok", "error"} and busy["ok"] is False
          and busy["error"]["code"] == "timeout" and set(busy["error"]) <= {"code", "message"},
          "Expected the one-second counter to interrupt the longer stability wait.")
    stable = reads.wait(surface, 150, 1500)
    check(stable["ok"] and stable["stable_ms"] == 150, "The updated bar did not settle.")
    changed = reads.read(**snapshot, changes_since=before["cursor"])
    check(changed["ok"] and not changed.get("unchanged") and changed["cursor"] > before["cursor"]
          and changed["bounds_logical"] == before["bounds_logical"]
          and changed["scale_120"] == before["scale_120"], "Missing updated snapshot.")
    view = reads.read(op="ui.inspect", scope=surface, include_non_actionable=True)
    for reply in [stable, changed, view]:
        check(reply["ok"] and reply["surface"] == surface and reply["frame_id"] != before["frame_id"]
              and reply["semantic_revision"] > before["semantic_revision"],
              "Expected a newer observation of the same bar.")
    inspect_controls(view)
    fields = [c for c in view["controls"] if c["role"] == "textinput"]
    check(len(fields) == 2 and all(c["name"] is None and c["name_status"] == "redacted" for c in fields),
          "Both text fields must remain redacted after an update.")
    latest, new_ref = counter(view)
    check(latest > initial and new_ref != old_ref, "Counter or control reference did not advance.")
    print(f"Tick {initial} advanced to Tick {latest}. Verified timeout, stability and a fresh snapshot.")


def approved(stream, first, mode, backend, updates=None):
    check(PRESENTED in host_log(), "Expected STOP presentation.")
    if mode == "updates":
        updates = updates or UpdateReads(stream)
        if updates.retry_stale(first):
            first = updates.read(op="ui.inspect", scope=PROMPT["scope"])
    check(first["ok"], "Expected a read after STOP presentation.")
    surface = first["surface"]
    check(surface and surface != PROMPT["scope"], "Missing opaque surface.")
    button = inspect_controls(first)
    if mode == "updates":
        return verify_updates(updates, first)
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
        check(STOPPED not in host_log(), "STOP preceded the wait.")
        send(stream, wait)
        key = "Super+Escape" if backend == "drm" else "Escape"
        print(f"Press {key} or click STOP now, within five seconds.")
        reply = receive(stream, wait["id"])
        trigger = stop_trigger(host_log(), backend)
        denied(reply)
        denied(exchange(stream, snapshot))
        denied(exchange(stream, {"id": 9, "op": "ui.inspect", "ref": button["ref"]}))
        denied(exchange(stream, {"id": 10, "op": "ui.inspect", "scope": surface}))
        print(f"STOP via {trigger} interrupted the wait. Snapshot replay, stale reference and fresh read were refused.")
        return trigger
    wait["until"]["stable_ms"] = 1500
    stable = exchange(stream, wait)
    check(stable["ok"] and stable["stable_ms"] == 1500 and stable["surface"] == surface
          and stable["frame_id"] == first["frame_id"],
          "The approved frame changed during the wait.")
    print("The approved frame remained stable for 1.5 seconds.")


def verify_window(first, bounds):
    fields = {"id", "ok", "surface", "cursor", "structural_revision", "bounds_logical", "scale_120",
              "window", "focused_window", "keyboard_owner", "pointer_target", "blocking_modal", "selected_item"}
    check(first.keys() == fields and first["ok"] is True, "Expected only scoped window metadata.")
    surface, window = first["surface"], first["window"]
    check(isinstance(surface, str) and re.fullmatch(r"s[0-9a-f]{16}", surface)
          and isinstance(window, str) and re.fullmatch(r"w[0-9a-f]{16}-[0-9]+", window)
          and first["focused_window"] == window, "Expected opaque references to the focused window.")
    check(first["bounds_logical"] == bounds and type(first["cursor"]) is int
          and all(type(first[k]) is int and first[k] > 0 for k in ("scale_120", "structural_revision")),
          "Missing cursor or incorrect window geometry.")
    target = {"kind": "window", "ref": window, "surface": surface}
    check(first["keyboard_owner"] in (None, target) and first["pointer_target"] in (None, target)
          and first["blocking_modal"] is None and first["selected_item"] is None,
          "Unexpected input routing or selection.")


def verify_window_stop(stream, snapshot):
    check(STOPPED not in host_log(), "STOP preceded the scoped read.")
    print("Press Escape now within five seconds. Keep the mouse still.")
    deadline = time.monotonic() + 5
    while STOPPED not in host_log():
        check(time.monotonic() < deadline, "No explicit STOP observed.")
        time.sleep(0.05)
    check(stop_trigger(host_log(), "nested") == "Escape", "Expected nested Escape.")
    denied(exchange(stream, dict(snapshot, id=7)))
    print("Escape stopped inspection. A fresh scoped snapshot was refused.")


def fixture_presentation(marker):
    log = host_log()
    markers = (COMMITTED, WINDOW_COMMITTED, UPDATES_COMMITTED, LAUNCHER_COMMITTED,
               XWAYLAND_COMMITTED, XWAYLAND_UPDATES_COMMITTED)
    prompts = sum(log.count(name) for name in markers)
    check(prompts == log.count(marker) == log.count(PRESENTED) == 1 and STOPPED not in log
          and log.index(marker) < log.index(PRESENTED), "Expected STOP after the protected prompt.")


def check_launcher_frame(reply, surface, fields):
    revisions = {"frame_id", "semantic_revision", "structural_revision"}
    check(reply.keys() == {"id", "ok", "surface"} | revisions | fields
          and reply["ok"] is True and reply["surface"] == surface
          and all(type(reply[k]) is int and reply[k] >= 0 for k in revisions),
          "Unexpected launcher metadata or surface.")


def valid_rect(rect):
    return (isinstance(rect, list) and len(rect) == 4
            and all(type(v) in (int, float) for v in rect) and min(rect[2:]) > 0)


def launcher_selection(view, surface, count):
    check_launcher_frame(view, surface, {"controls"})
    rows = view["controls"]
    check(len(rows) == count, f"Expected {count} launcher results.")
    fields = {"role", "revision", "ref", "name", "name_status", "states", "actions",
              "scroll_parent", "bounds_logical", "bounds_px"}
    for row in rows:
        check(row.keys() == fields and row["role"] == "option" and row["name"] is None
              and row["name_status"] == "missing" and row["scroll_parent"] is None and row["actions"] == []
              and row["states"] in ([], ["selected"]) and row["revision"] == view["semantic_revision"]
              and isinstance(row["ref"], str) and re.fullmatch(r"b[0-9a-f]{16}-[0-9]+", row["ref"])
              and valid_rect(row["bounds_logical"]) and valid_rect(row["bounds_px"]),
              "Expected anonymous, read-only launcher rows.")
    selected = [row["ref"] for row in rows if row["states"]]
    check(len(selected) == 1 and len({r["ref"] for r in rows}) == count, "Ambiguous launcher selection.")
    return selected[0]


def launcher_snapshot(reads, view, surface, count):
    selected = launcher_selection(view, surface, count)
    scene = reads.read(op="desktop.snapshot", scope=surface)
    check_launcher_frame(scene, surface, {"cursor", "bounds_logical", "scale_120", "focused_window",
                                         "keyboard_owner", "pointer_target", "blocking_modal", "selected_item"})
    target = dict(kind="panel", surface=surface, ref=surface)
    check(scene["keyboard_owner"] == target and scene["pointer_target"] in (None, target)
          and scene["focused_window"] is None and scene["blocking_modal"] is None
          and type(scene["cursor"]) is int and type(scene["scale_120"]) is int and valid_rect(scene["bounds_logical"]),
          "Expected only launcher routing with keyboard ownership.")
    if scene["frame_id"] > view["frame_id"]:
        view = reads.read(op="ui.inspect", scope=surface)
        selected = launcher_selection(view, surface, count)
    check(all(view[k] == scene[k] for k in ("frame_id", "semantic_revision", "structural_revision"))
          and scene["selected_item"] == selected, "Expected the selected reference from the same launcher frame.")
    return scene


def stop_launcher(reads, surface):
    check(STOPPED not in host_log(), "STOP preceded the launcher wait.")
    number = reads.last_id + 1
    send(reads.stream, dict(id=number, op="ui.wait", until=dict(surface=surface, stable_ms=5000)))
    print("Press Escape now within five seconds. Keep the mouse still.")
    denied(receive(reads.stream, number))
    check(stop_trigger(host_log(), "nested") == "Escape", "Expected nested Escape.")
    denied(exchange(reads.stream, dict(id=number + 1, op="desktop.snapshot", scope=surface)))
    print("Escape interrupted the launcher wait. A fresh scoped snapshot was refused.")


def approved_launcher(stream, first, mode, fixture):
    fixture_presentation(LAUNCHER_COMMITTED)
    reads = UpdateReads(stream)
    if reads.retry_stale(first):
        first = reads.read(op="ui.inspect", scope="launcher")
    surface = first.get("surface")
    check(isinstance(surface, str) and re.fullmatch(r"s[0-9a-f]{16}", surface), "Expected an opaque launcher.")
    before = launcher_snapshot(reads, first, surface, 2)
    if mode == "stop":
        return stop_launcher(reads, surface)
    print("Verified two anonymous launcher results and one selection. Closing one test window.")
    time.sleep(1)
    fixture.remove_result()
    stable = reads.wait(surface, 150, 1500)
    check_launcher_frame(stable, surface, {"stable_ms"})
    check(stable["stable_ms"] == 150, "The launcher did not settle after removal.")
    view = reads.read(op="ui.inspect", scope=surface)
    after = launcher_snapshot(reads, view, surface, 1)
    check(all(after[k] > before[k] for k in ("frame_id", "semantic_revision", "cursor"))
          and after["selected_item"] != before["selected_item"]
          and after["selected_item"] not in {row["ref"] for row in first["controls"]},
          "Expected a fresh launcher selection after removal.")
    time.sleep(1)
    print("Verified a fresh selected reference for the remaining result and no names or actions.")


def approved_window_updates(stream, first, fixture, marker=UPDATES_COMMITTED):
    fixture_presentation(marker)
    verify_window(first, fixture.bounds)
    bounds = fixture.float_window()
    snapshot = dict(op="desktop.snapshot", scope=first["surface"])
    previous = first
    # Allow trailing surface commits but reserve the eighth read for a stale cursor.
    for number in range(3, 9):
        reply = exchange(stream, dict(snapshot, id=number, changes_since=previous["cursor"]))
        if reply.get("unchanged") is True:
            expected = {k: previous[k] for k in ("surface", "cursor", "structural_revision")}
            check(previous is not first and reply == dict(expected, id=number, ok=True, unchanged=True),
                  "Expected a compact read only after the window changed.")
            break
        verify_window(reply, bounds)
        check(reply["surface"] == first["surface"] and reply["cursor"] > previous["cursor"]
              and reply["window"] != previous["window"], "Expected a fresh snapshot of the same surface.")
        previous = reply
        time.sleep(1 if number == 3 else 0.15)
    else:
        raise SystemExit("The updated window did not settle within the read limit.")
    stale = exchange(stream, dict(snapshot, id=number + 1, changes_since=first["cursor"]))
    check(stale.keys() == {"id", "ok", "error"} and stale["ok"] is False
          and stale["error"].get("code") == "cursor_expired"
          and stale["error"].keys() <= {"code", "message"}
          and stale["error"].get("message", "") in ("", "window cursor expired"),
          "Expected the old cursor to expire without returning data.")
    denied(exchange(stream, dict(WINDOW_UPDATES, id=10)))
    denied(exchange(stream, dict(WINDOW_PROMPT, id=11)))
    print(f"Window changed to {bounds[2]}×{bounds[3]}. Verified a fresh reference, compact read and cursor expiry.")


def check_replacement(stream, snapshot, fixture, deadline):
    check(fixture.child.poll() is None, "The fixture closed before replacement.")
    fixture.child.terminate()
    fixture.child.wait(2)
    while fixture_query("window", "list"):
        check(time.monotonic() < deadline, "The original XWayland window did not close.")
        time.sleep(0.05)
    with xwayland_fixture(fixture.xdisplay) as replacement:
        check(replacement.identifier != fixture.identifier, "The window identifier did not change.")
        denied(exchange(stream, dict(snapshot, id=8)))
        check(time.monotonic() < deadline and replacement.child.poll() is None and STOPPED not in host_log(),
              "Could not verify replacement before STOP or expiry.")
        print("A fresh scoped read was refused while the same-title XWayland replacement was active.")
        time.sleep(1)


def approved_window(stream, first, mode, fixture, marker):
    deadline = time.monotonic() + 6
    fixture_presentation(marker)
    verify_window(first, fixture.bounds)
    snapshot = dict(id=3, op="desktop.snapshot", scope=first["surface"])
    compact = exchange(stream, dict(snapshot, changes_since=first["cursor"]))
    expected = {k: first[k] for k in ("surface", "cursor", "structural_revision")}
    check(compact == dict(expected, id=3, ok=True, unchanged=True), "Expected an unchanged scoped snapshot.")
    denied(exchange(stream, dict(PROMPT, id=4)))
    denied(exchange(stream, dict(id=5, op="desktop.snapshot")))
    denied(exchange(stream, dict(snapshot, id=2)))
    denied(exchange(stream, dict(WINDOW_PROMPT, id=6)))
    print("Verified opaque focus, bounds, routing, compact snapshot and scope refusals.")
    if mode == "stop":
        verify_window_stop(stream, snapshot)
    else:
        time.sleep(1.5)
        check(exchange(stream, dict(snapshot, id=7, changes_since=first["cursor"])) == dict(compact, id=7),
              "The window snapshot did not remain stable.")
        if marker == XWAYLAND_COMMITTED:
            check_replacement(stream, snapshot, fixture, deadline)


def rehearse(client, stream, mode, backend, layout, fixture=None):
    hello = exchange(stream, {"id": 1, "op": "hello", "version": 1, "request": ["inspect"]})
    check(hello["ok"] and hello["granted"] == [], "Expected zero initial grants.")
    request, marker = PROMPT, COMMITTED
    if isinstance(fixture, LauncherWindows):
        request, marker = LAUNCHER_PROMPT, LAUNCHER_COMMITTED
    elif fixture is not None:
        xwayland = isinstance(fixture, FixtureWindow) and fixture.xdisplay is not None
        request, marker = WINDOW_PROMPT, XWAYLAND_COMMITTED if xwayland else WINDOW_COMMITTED
        if mode in ("updates", "updates-expire"):
            request, marker = WINDOW_UPDATES, XWAYLAND_UPDATES_COMMITTED if xwayland else UPDATES_COMMITTED
            mode = "expire" if mode == "updates-expire" else "updates"
    reply = prompt(client, stream, mode, backend, request, marker)
    shown = trigger = None
    updates = UpdateReads(stream) if mode == "updates" and fixture is None else None
    if mode in ("deny", "expire"):
        denied(reply)
        denied(exchange(stream, dict(request, id=3)))
        print("Readiness recovered. No data was returned on the request or retry.")
    elif request == LAUNCHER_PROMPT:
        approved_launcher(stream, reply, mode, fixture)
    elif request == WINDOW_UPDATES:
        approved_window_updates(stream, reply, fixture, marker)
    elif fixture is not None:
        approved_window(stream, reply, mode, fixture, marker)
    else:
        if backend == "drm":
            shown = presentation(host_log(), layout)
            print("DRM receipt", json.dumps(shown, sort_keys=True))
        trigger = approved(stream, reply, mode, backend, updates)
    denied(exchange(stream, request))
    print("The original request could not be replayed.")
    # The broker can clear STOP immediately after the eighth read.
    if shown and (mode == "allow" or (updates and updates.retries)):
        check(presentation(host_log(), layout) == shown, "STOP changed before the CLI disconnected.")
    return shown, trigger


def run(mode, backend, fixture=None):
    bar = await_ready(stable=True)
    layout = drm_layout(bar["output_name"]) if backend == "drm" else None
    if layout and mode in ("deny", "expire"):
        print("DRM displays", json.dumps(list(layout.values()), sort_keys=True))
    if fixture is None:
        print(f"Test bar on {bar['output_name']} at {bar['width']}×{bar['height']} logical pixels.")
    elif isinstance(fixture, LauncherWindows):
        print(f"Launcher with two disposable windows on {bar['output_name']}.")
    else:
        bounds = fixture.bounds
        kind = "XWayland" if fixture.xdisplay is not None else "Foot"
        print(f"Disposable {kind} window on {bar['output_name']} at {bounds[2]}×{bounds[3]} logical pixels.")
    command = [CLI, "drive", "--socket", BROKER, "--stdio"]
    client, peer = socket.socketpair()
    with client, peer, subprocess.Popen(command, stdin=peer, stdout=peer) as child:
        peer.close()
        client.settimeout(21)
        try:
            with client.makefile("rwb") as stream:
                shown, trigger = rehearse(client, stream, mode, backend, layout, fixture)
        finally:
            client.close()
            try:
                status = child.wait(3)
            except subprocess.TimeoutExpired:
                child.kill()
                raise
        check(status == 0, "The CLI exited unexpectedly.")
    if shown:
        await_clear(shown, trigger, layout)
    elif mode in ("deny", "expire", "updates-expire"):
        log = host_log()
        check(PRESENTED not in log and DRM_MARKER not in log and STOPPED not in log,
              "Unexpected STOP activity without consent.")


def main(mode, backend="nested", target="panel"):
    check((mode in ("allow", "updates", "stop", "deny", "expire")
           or (mode == "updates-expire" and target in ("window", "xwayland"))) and backend in ("nested", "drm"),
          "Invalid demo mode or backend.")
    if target == "launcher":
        check(backend == "nested" and mode in ("allow", "stop", "deny", "expire"),
              "Invalid launcher rehearsal.")
        with launcher_fixture() as fixture:
            run(mode, backend, fixture)
    elif target in ("window", "xwayland"):
        check(backend == "nested", "Invalid window rehearsal.")
        create = xwayland_fixture if target == "xwayland" else window_fixture
        with create() as fixture:
            run(mode, backend, fixture)
    else:
        check(target == "panel", "Invalid inspection target.")
        run(mode, backend)


if __name__ == "__main__":
    try:
        main(*sys.argv[1:])
    except SystemExit as error:
        if sys.argv[2:3] != ["drm"] or not isinstance(error.code, str):
            raise
        print("Verification failed.", error.code)
        raise SystemExit(1) from None
