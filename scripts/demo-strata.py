#!/usr/bin/env python3
# SPDX-License-Identifier: MIT

import argparse
import base64
import json
import os
import shutil
import socket
import subprocess
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path


GRANTS = ["inspect", "capture", "window_manage", "foreground_input"]
RAW_OVERLAY = dict(mode="accessibility", strategy="raw", max_marks=128)
PREVIEW = "Launch Strata on Wayland."
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", "target"))


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


@contextmanager
def driver(strata, folder, verify=None, *, companions=(), record_dir=None):
    command = [
        TARGET / "debug/kylver-dev-driver", "--isolated", "--clients", "0",
        "--app-exec", strata, "--demo-files", f"--app-arg={folder}", "--stdio", *companions,
    ]
    if verify:
        command.extend(["--writable-demo", "--verify-demo", verify])
    if record_dir:
        recording = record_dir / "session.mp4"
        command.extend(["--record", recording])
    client, peer = socket.socketpair()
    with client, peer, subprocess.Popen(command, stdin=peer, stdout=peer) as child:
        peer.close()
        client.settimeout(15)
        try:
            with client.makefile("rwb") as stream:
                yield stream
        finally:
            client.close()
            try:
                status = child.wait(12 if record_dir else 6)
            except subprocess.TimeoutExpired:
                child.kill()
                raise
        check(status == 0, f"Driver exited with {status}")
        if record_dir:
            check(recording.is_file() and recording.stat().st_size, "Missing or empty session recording")
            print(recording, flush=True)


@contextmanager
def preview(show):
    if not show:
        yield None
        return
    command = [
        "ffplay", "-loglevel", "error", "-autoexit", "-window_title", "Kylver · Strata",
        "-probesize", "32", "-analyzeduration", "1", "-f", "image2pipe",
        "-framerate", "8", "-vcodec", "png", "-i", "pipe:0",
    ]
    with subprocess.Popen(command, stdin=subprocess.PIPE) as player:
        yield player.stdin
        player.stdin.close()
        check(player.wait() == 0, "FFplay stopped unexpectedly")


class Demo:
    def __init__(self, stream, trace, directory, display):
        self.stream = stream
        self.trace = trace
        self.directory = directory
        self.display = display
        self.last_png = None
        self.sequence = 0
        self.started = time.monotonic()

    def send(self, op, retry=(), **args):
        self.sequence += 1
        request = dict(id=self.sequence, op=op, **args)
        self.stream.write(json.dumps(request).encode() + b"\n")
        self.stream.flush()
        reply = json.loads(self.stream.readline(262145))
        elapsed = round(time.monotonic() - self.started, 4)
        event = dict(seconds=elapsed, request=request, reply=reply)
        print(json.dumps(event), file=self.trace, flush=True)
        check(reply["id"] == self.sequence, "Mismatched driver response")
        if not reply["ok"] and reply["error"]["code"] not in retry:
            raise RuntimeError(f"{op} failed with {reply['error']}")
        return reply

    def start(self):
        hello = self.send("hello", version=1, timing="hybrid", request=GRANTS)
        check(hello["environment"] == "isolated" and hello["timing"] == "hybrid",
              "Expected an isolated hybrid session")
        check(set(GRANTS) == set(hello["granted"]), "Missing demo permissions")
        scene = self.send("desktop.snapshot")
        self.window = scene["application"]["window"]
        check(any(w["ref"] == self.window and w["app_id"] == "io.github.lgse.Strata"
                  for w in scene["windows"]), "Expected a Strata window")
        self.send("window.manage", action="focus", window=self.window, request_id="focus")
        self.send("ui.wait", until={"settled": True}, timeout_ms=5000)

    def find(self, role, name, present=True):
        reply = self.send("ui.find", within={"window": self.window}, role=role, name=name,
                          retry=("unavailable", "not_found", "stale_target"))
        if not reply["ok"]:
            return not present and reply["error"]["code"] == "not_found"
        check(reply["source"] == "atspi" and reply["surface"] == self.window
              and (reply["role"], reply["name"]) == (role, name), "Unexpected AT-SPI match")
        return present

    def wait_for_brief(self):
        # A preview can exceed the tree limit. Only assert presence, never uniqueness.
        deadline = time.monotonic() + 6
        while time.monotonic() < deadline:
            state = self.send("ui.wait", until={"surface": self.window, "stable_ms": 150},
                              timeout_ms=5000)
            check(state["focused_window"] == state["keyboard_owner"]["ref"] == self.window
                  and not state["blocking_modal"], "Strata lost focus after the click")
            if state["application"].get("title") == "Aurora — Strata":
                tree = self.send("ui.inspect", ref=self.window, retry=("unavailable", "stale_target"))
                labels = {c["name"] for c in tree.get("controls", []) if c["role"] == "label"}
                if {"Project brief.md", "A field guide to the northern lights."} <= labels:
                    return
        raise TimeoutError("The project brief did not appear after the click")

    def wait(self, folder, role, name, present=True):
        deadline = time.monotonic() + 6
        title = f"{folder} — Strata"
        while time.monotonic() < deadline:
            app = self.send("desktop.snapshot")["application"]
            check(app["window"] == self.window and app["status"] == "running", "Strata exited")
            if app.get("title") == title and self.find(role, name, present):
                break
            time.sleep(0.05)
        else:
            raise TimeoutError(f"Expected {title} with {name!r} present={present}")
        state = self.send("ui.wait", until={"surface": self.window, "stable_ms": 150},
                          timeout_ms=5000)
        check(state["focused_window"] == state["keyboard_owner"]["ref"] == self.window
              and state["application"].get("title") == title and not state["blocking_modal"],
              "Strata lost focus or changed during the wait")
        self.revision = state["structural_revision"]

    def press(self, key):
        event = {"text": " "} if key == "Space" else {"key": key}
        reply = self.send("input.perform", request_id=f"key-{self.sequence}", ref=self.window,
                          expect_focus=self.window, expected_revision=self.revision, events=[event])
        check(reply["status"] == "accepted" and reply["delivered"], f"Failed to send {key}")

    def capture(self, filename, **options):
        reply = self.send("ui.screenshot", window=self.window, delivery="handle", **options)
        image = reply["image"]
        check(reply["surface"] == self.window and image["type"] == "image/png",
              "Unexpected capture source")
        pixels = bytearray()
        while len(pixels) < image["bytes"]:
            chunk = self.send("image.read", handle=image["handle"], offset=len(pixels))
            data = base64.b64decode(chunk["data"], validate=True)
            check(data and chunk["offset"] == len(pixels), "Invalid screenshot chunk")
            pixels.extend(data)
        check(len(pixels) == image["bytes"] and pixels.startswith(b"\x89PNG\r\n\x1a\n"),
              "Invalid screenshot")
        check(self.last_png != pixels, f"Screenshot did not change for {filename}")
        self.last_png = pixels
        path = self.directory / filename
        path.write_bytes(pixels)
        print(path, flush=True)
        if self.display:
            for _ in range(10):
                self.display.write(pixels)
                self.display.flush()
                time.sleep(0.125)
        return reply

    def overlays(self):
        self.start()
        self.wait("Studio", "list item", "Design")
        self.press("Home")
        self.press("ArrowDown")
        self.press("ArrowDown")
        self.press("ArrowRight")
        self.wait("Design", "list item", "Aurora")
        self.press("ArrowDown")
        self.wait("Design", "list item", "Project brief.md")
        self.capture("01-aurora.png")
        full = self.capture("02-full.png", annotate=RAW_OVERLAY)
        filtered = self.capture("03-markdown.png", annotate=dict(RAW_OVERLAY, name_suffix=".md"))
        check_overlays(full, filtered)
        marks = filtered["control_map"]["marks"]
        brief = next(m for m in marks if m["name"] == "Project brief.md")
        click = dict(expect_focus=self.window, expected_revision=self.revision, events=[{"click": True}])
        hidden = next(m for m in full["control_map"]["marks"] if m["name"] == "Budget.csv")
        for source, mark, reason in [(full, brief, "stale_capture"), (filtered, hidden, "not_found")]:
            refusal = self.send("input.perform", request_id=f"reject-{reason}", dry_run=True,
                                capture=source["capture"], mark=mark["mark"], retry=(reason,), **click)
            check(not refusal["ok"], f"Expected {reason} for mark {mark['mark']}")
        reply = self.send("input.perform", request_id="select-brief", capture=filtered["capture"],
                          mark=brief["mark"], **click)
        check(reply["status"] == "accepted" and reply["delivered"], "Click was not delivered")
        self.wait_for_brief()
        self.capture("04-brief.png")

    def edit_name(self, old, new, screenshot):
        self.press("F2")
        self.wait("Projects", "entry", "Rename")
        self.capture(screenshot)
        reply = self.send("input.perform", request_id="rename-file", ref=self.window,
                          expect_focus=self.window, expected_revision=self.revision,
                          events=[{"key": "a", "mods": ["ctrl"]}, {"text": new},
                                  {"key": "Enter"}])
        check(reply["status"] == "accepted" and reply["delivered"], "Rename input failed")
        self.wait("Projects", "list item", new)
        self.wait("Projects", "list item", old, present=False)

    def rename(self):
        self.start()
        self.wait("Projects", "list item", "Launch.txt")
        self.wait("Projects", "list item", "Brief.txt", present=False)
        self.capture("01-original.png")
        self.edit_name("Launch.txt", "Brief.txt", "02-editor.png")
        self.capture("03-renamed.png")
        self.press("Home")
        self.press("Space")
        self.wait("Projects", "label", PREVIEW)
        return self.capture("04-preview.png")["capture"]

    def click(self, shot, event, **target):
        reply = self.send("input.perform", request_id=f"click-{self.sequence}", capture=shot["capture"],
                          expect_focus=self.window, expected_revision=self.revision, events=[event],
                          **target)
        check(reply["status"] == "accepted" and reply["delivered"], "Click was not delivered")

    def click_row(self, filename, name, event):
        self.wait("Projects", "list item", name)
        shot = self.capture(filename, annotate=RAW_OVERLAY)
        row = unique_mark(shot, "list item", name)
        self.click(shot, event, mark=row["mark"])

    def create(self):
        self.start()
        self.wait("Projects", "list item", "Report.txt", present=False)
        self.click_row("01-original.png", "Launch.txt", {"secondary_click": True})
        self.wait("Projects", "menu item", "New File")
        menu = self.capture("02-menu.png", annotate=RAW_OVERLAY)
        self.click(menu, {"click_px": new_file_point(menu)})
        self.click_row("03-created.png", "new file", {"click": True})
        self.wait("Projects", "label", "new file")
        self.edit_name("new file", "Report.txt", "04-editor.png")
        return self.capture("05-report.png")["capture"]

    def verify_workspace(self):
        reply = self.send("window.manage", action="close", window=self.window, request_id="close")
        check(reply["status"] == "accepted" and reply["delivered"], "Could not close Strata")
        deadline = time.monotonic() + 6
        while time.monotonic() < deadline:
            app = self.send("desktop.snapshot")["application"]
            check(app["window"] == self.window, "Application changed during verification")
            if app["status"] == "exited":
                check(app.get("workspace_verified") is True, "Workspace verification failed")
                return
            check(app["status"] == "running", "Unexpected Strata status")
            time.sleep(0.05)
        raise TimeoutError("The workspace check did not finish")

    def run(self):
        self.start()
        self.wait("Demo", "list item", "Projects")
        self.capture("01-demo.png")
        self.press("Enter")
        self.wait("Projects", "list item", "Launch.txt")
        self.capture("02-projects.png")
        self.press("Space")
        self.wait("Projects", "label", PREVIEW)
        self.capture("03-preview.png")
        self.press("Escape")
        self.wait("Projects", "label", PREVIEW, present=False)
        self.capture("04-closed.png")
        self.press("Backspace")
        self.wait("Demo", "list item", "Projects")
        self.capture("05-return.png")


def overlaps(a, b):
    x, y, w, h = a
    u, v, width, height = b
    return x < u + width and u < x + w and y < v + height and v < y + h


def unique_mark(shot, role, name):
    controls = shot["control_map"]
    check(controls["source"] == "atspi" and controls["capture"] == shot["capture"]
          and not controls["truncated"] and controls["next_offset"] is None,
          "Expected a complete AT-SPI overlay for the current capture")
    matches = [m for m in controls["marks"] if (m["role"], m["name"]) == (role, name)]
    check(len(matches) == 1, f"Expected one {role} named {name}")
    return matches[0]


def new_file_point(shot):
    # The parent menu covers every menu item, so the driver refuses a mark click.
    menu = unique_mark(shot, "menu", "Launch.txt")
    item = unique_mark(shot, "menu item", "New File")
    check(all(mark["bounds_logical"] == mark["bounds_px"] for mark in (menu, item)),
          "Expected the full menu and New File item at native size")
    box = item["bounds_px"]
    x, y, w, h = box
    u, v, width, height = menu["bounds_px"]
    sx, sy = shot["size_px"]
    check(0 <= u <= x < x + w <= u + width <= sx and 0 <= v <= y < y + h <= v + height <= sy,
          "New File is outside the menu or capture")
    check(not any(overlaps(m["bounds_px"], box) for m in shot["control_map"]["marks"]
                  if m is not menu and m is not item), "Another control overlaps New File")
    return [x + w // 2, y + h // 2]


def check_tags(reply, controls):
    control_map = reply["control_map"]
    check(control_map["capture"] == reply["capture"], "Wrong capture for overlay")
    occupied = [m["bounds_px"] for m in controls]
    width, height = reply["size_px"]
    for mark in control_map["marks"]:
        tag = mark["tag_bounds_px"]
        if tag is None:
            continue
        x, y, w, h = tag
        check(0 <= x < x + w <= width and 0 <= y < y + h <= height, "Tag outside screenshot")
        check(not any(overlaps(tag, box) for box in occupied), f"Tag {mark['mark']} overlaps")
        occupied.append(tag)
    check(len(occupied) > len(controls), "No visible tags")


def check_overlays(full, filtered):
    check(full["frame_id"] == filtered["frame_id"], "Strata changed frame between overlays")
    marks = full["control_map"]["marks"]
    check_tags(full, marks)
    check_tags(filtered, marks)
    rows = [m for m in marks if m["role"] == "list item"]
    check(len(rows) == 57, f"Expected 57 files and folders, got {len(rows)}")
    expected = [(m["mark"], m["name"], m["bounds_px"]) for m in rows if m["name"].endswith(".md")]
    matches = filtered["control_map"]["marks"]
    check(sorted(m["name"] for m in matches) == ["Brand notes.md", "Launch plan.md", "Project brief.md"],
          "Expected exactly three Markdown files")
    check([(m["mark"], m["name"], m["bounds_px"]) for m in matches] == expected,
          "Filtering changed the mark numbers or geometry")
    print(f"Frame {full['frame_id']} · {len(marks)} controls · {len(matches)} Markdown files")


def main():
    parser = argparse.ArgumentParser(description="Run Strata with a private demo directory.")
    parser.add_argument("--record", action="store_true", help="Save continuous focused window video as session.mp4")
    parser.add_argument("--strata", default="strata", help="Strata executable name or path")
    parser.add_argument("--output-dir", type=Path, default=TARGET, help="Parent of the run folder")
    parser.add_argument("--show", action="store_true", help="Show each captured frame in FFplay")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--rename", dest="verify", action="store_const", const="rename",
                      help="Rename a file in a disposable workspace")
    mode.add_argument("--create", dest="verify", action="store_const", const="create",
                      help="Create a file using the Strata context menu")
    mode.add_argument("--overlays", action="store_true", help="Compare full and filtered Strata overlays")
    options = parser.parse_args()
    strata = shutil.which(options.strata)
    if not strata:
        parser.error("Install Strata or supply its executable with --strata")
    if options.show and not shutil.which("ffplay"):
        parser.error("--show requires ffplay")
    options.output_dir.mkdir(parents=True, exist_ok=True)
    output = Path(tempfile.mkdtemp(prefix="strata-demo-", dir=options.output_dir)).resolve()
    trace = output / "trace.jsonl"
    print(trace, flush=True)
    folder = "/tmp/Demo/Studio" if options.overlays else "/tmp/Demo"
    if options.verify:
        folder = "/tmp/Workspace/Projects"
    with (
        trace.open("x") as log,
        preview(options.show) as display,
        driver(Path(strata).resolve(), folder, options.verify, record_dir=output if options.record else None) as stream,
    ):
        demo = Demo(stream, log, output, display)
        if options.verify:
            if options.verify == "create":
                demo.create()
                outcome = "created Report.txt from the context menu"
            else:
                demo.rename()
                outcome = "renamed Launch.txt to Brief.txt and previewed the original text"
            demo.verify_workspace()
            print(f"Strata {outcome}. Independent workspace check passed.")
            return
        if options.overlays:
            demo.overlays()
            return
        demo.run()
    print("Strata opened Projects, previewed Launch.txt and returned to Demo.")


if __name__ == "__main__":
    main()
