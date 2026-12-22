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
PREVIEW = "Launch Strata on Wayland."
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", "target"))


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


@contextmanager
def driver(strata):
    command = [
        TARGET / "debug/kylver-dev-driver", "--isolated", "--clients", "0",
        "--app-exec", strata, "--demo-files", "--app-arg=/tmp/Demo", "--stdio",
    ]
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
                status = child.wait(6)
            except subprocess.TimeoutExpired:
                child.kill()
                raise
        check(status == 0, f"Driver exited with {status}")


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

    def capture(self, filename):
        reply = self.send("ui.screenshot", window=self.window, delivery="handle")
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


def main():
    parser = argparse.ArgumentParser(description="Run Strata with a private demo directory.")
    parser.add_argument("--strata", default="strata", help="Strata executable name or path")
    parser.add_argument("--output-dir", type=Path, default=TARGET, help="Parent of the run folder")
    parser.add_argument("--show", action="store_true", help="Show each captured frame in FFplay")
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
    with (
        trace.open("x") as log,
        preview(options.show) as display,
        driver(Path(strata).resolve()) as stream,
    ):
        Demo(stream, log, output, display).run()
    print("Strata opened Projects, previewed Launch.txt and returned to Demo.")


if __name__ == "__main__":
    main()
