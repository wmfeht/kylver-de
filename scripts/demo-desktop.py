#!/usr/bin/env python3
# SPDX-License-Identifier: MIT

import argparse
import importlib.util
import shutil
import tempfile
import time
from pathlib import Path


spec = importlib.util.spec_from_file_location("strata", Path(__file__).with_name("demo-strata.py"))
strata = importlib.util.module_from_spec(spec)
spec.loader.exec_module(strata)
check = strata.check
APPS = ("io.github.lgse.Strata", "firefox", "org.kylver.Settings")


def bindings(scene):
    apps = scene["applications"]
    windows = {w["ref"]: w["app_id"] for w in scene["windows"]}
    refs = tuple(app["window"] for app in apps)
    check(len(scene["windows"]) == len(set(refs)) == len(APPS)
          and scene["application"] == apps[0]
          and all(app["status"] == "running" for app in apps)
          and tuple(windows.get(ref) for ref in refs) == APPS, "Unexpected application bindings")
    return refs


def check_focus(scene, window):
    check(scene["focused_window"] == window and scene["keyboard_owner"]
          and scene["keyboard_owner"]["ref"] == window and not scene["blocking_modal"],
          f"Expected keyboard focus on {window}")


class Desktop(strata.Demo):
    checkpoint = 0

    def capture(self, filename, **options):
        self.checkpoint += 1
        label = filename.split("-", 1)[-1]
        return super().capture(f"{self.checkpoint:02d}-{label}", **options)

    def start(self):
        super().start()
        scene = self.send("desktop.snapshot")
        self.refs = bindings(scene)
        self.focused(scene)

    def focused(self, scene):
        check(bindings(scene) == self.refs, "Application binding changed")
        check_focus(scene, self.window)
        return scene["structural_revision"]

    def manage(self, action, window):
        result = self.send("window.manage", action=action, window=window,
                           request_id=f"{action}-{self.sequence}")
        check(result["status"] == "accepted" and result["delivered"], f"Failed to {action} {window}")

    def focus(self, window):
        self.manage("focus", window)
        self.window = window
        self.focused(self.send("ui.wait", until={"settled": True}, timeout_ms=5000))

    def refuse(self, codes, **args):
        result = self.send("input.perform", request_id=f"refuse-{self.sequence}", dry_run=True,
                           retry=codes, **args)
        check(not result["ok"] and not result.get("delivered"),
              f"Unsafe input passed preflight for {args}")

    def preview(self):
        self.wait("Projects", "list item", "Launch.txt")
        self.capture("01-projects.png", annotate=strata.RAW_OVERLAY)
        self.press("Space")
        self.wait("Projects", "label", strata.PREVIEW)
        return self.capture("02-preview.png")["capture"]

    def browser_title(self, expected):
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            scene = self.send("desktop.snapshot")
            self.focused(scene)
            title = scene["applications"][1].get("title", "")
            if title.partition(" — ")[0] != expected:
                time.sleep(0.05)
                continue
            state = self.send("ui.wait", until={"surface": self.window, "stable_ms": 150},
                              timeout_ms=5000)
            revision = self.focused(state)
            if state["applications"][1].get("title") == title:
                return revision
        raise TimeoutError(f"Expected Firefox page {expected!r}, got {title!r}")

    def submit(self, capture):
        revision = self.browser_title("Ready to save")
        self.capture("03-form.png")
        self.refuse(("stale_capture",), capture=capture, events=[{"click_px": [20, 20]}])
        result = self.send("input.perform", request_id="save", ref=self.window,
                           expect_focus=self.window, expected_revision=revision,
                           events=[{"text": "Wayland 42!"}, {"key": "Enter"}])
        check(result["status"] == "accepted" and result["delivered"]
              and result["ref"] == self.window, "Firefox input failed")
        self.browser_title("Saved Wayland 42!")
        self.capture("04-saved.png")

    def settings_page(self, *labels):
        deadline = time.monotonic() + 6
        while time.monotonic() < deadline:
            state = self.send("ui.wait", until={"surface": self.window, "stable_ms": 150},
                              timeout_ms=5000)
            self.revision = self.focused(state)
            if all(self.find("label", name) for name in labels):
                return
            time.sleep(0.05)
        raise TimeoutError(f"Expected Settings labels {labels}")

    def open_bar_settings(self):
        check(self.window == self.refs[2], "Expected Settings")
        self.settings_page("Appearance")
        overlay = dict(strata.RAW_OVERLAY, role="button", name_suffix="Bar")
        shot = self.capture("05-settings.png", annotate=overlay)
        bar = strata.unique_mark(shot, "button", "Bar")
        self.click(shot, {"click": True}, mark=bar["mark"])
        self.settings_page("Bar", "Edge position")
        destination = self.capture("06-bar.png", annotate=overlay)
        check(destination["frame_id"] != shot["frame_id"], "Settings did not present a new frame")

    def close_browser(self, browser):
        self.manage("close", browser)
        deadline = time.monotonic() + 6
        while time.monotonic() < deadline:
            scene = self.send("desktop.snapshot")
            if all(w["ref"] != browser for w in scene["windows"]):
                check_focus(scene, self.window)
                check({w["ref"] for w in scene["windows"]} == set(self.refs) - {browser},
                      "Closing Firefox changed another window binding")
                result = self.send("window.manage", action="focus", window=browser, dry_run=True,
                                   request_id="closed-browser", retry=("stale_target",))
                check(not result["ok"], "Closed browser could still receive focus")
                self.refuse(("stale_target", "blocked", "denied"), ref=browser, events=[{"key": "Tab"}])
                return
            time.sleep(0.05)
        raise TimeoutError("Firefox did not close")

    def visit_companions(self, capture):
        files, browser, settings = self.refs
        self.focus(browser)
        self.refuse(("blocked",), ref=files, events=[{"key": "Tab"}])
        self.refuse(("blocked",), ref=browser, expect_focus=files, events=[{"key": "Tab"}])
        self.refuse(("blocked", "stale_frame", "stale_capture"), capture=capture,
                    events=[{"click_px": [20, 20]}])
        self.submit(capture)
        self.focus(settings)
        self.refuse(("blocked",), ref=browser, events=[{"key": "Tab"}])
        self.open_bar_settings()
        self.focus(files)

    def dismiss_preview(self):
        self.wait("Projects", "label", strata.PREVIEW)
        self.press("Escape")
        self.wait("Projects", "label", strata.PREVIEW, present=False)

    def run_files(self, operation):
        action, name = {"rename": (self.rename, "Brief.txt"), "create": (self.create, "Report.txt")}[operation]
        capture = action()
        self.focused(self.send("desktop.snapshot"))
        self.visit_companions(capture)
        if operation == "rename":
            self.dismiss_preview()
        self.wait("Projects", "list item", name)
        self.capture("07-restored.png", annotate=strata.RAW_OVERLAY)
        self.focused(self.send("desktop.snapshot"))
        self.verify_workspace()

    def run(self):
        self.start()
        files, browser, _ = self.refs
        self.focus(browser)
        self.browser_title("Ready to save")
        self.focus(files)
        self.visit_companions(self.preview())
        self.dismiss_preview()
        self.capture("07-projects.png")
        self.close_browser(browser)


def main():
    parser = argparse.ArgumentParser(description="Check three applications on a private desktop.")
    parser.add_argument("--record", action="store_true", help="Save continuous focused window video as session.mp4")
    parser.add_argument("--strata", default="strata", help="Strata executable name or path")
    parser.add_argument("--output-dir", type=Path, default=strata.TARGET, help="Parent of the run folder")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--rename", action="store_const", const="rename", dest="verify",
                      help="Rename Launch.txt to Brief.txt in a disposable workspace and verify it after switching apps")
    mode.add_argument("--create", action="store_const", const="create", dest="verify",
                      help="Create Report.txt in a disposable workspace and verify it after switching apps")
    options = parser.parse_args()
    binary = shutil.which(options.strata)
    if not binary:
        parser.error("Install Strata or supply its executable with --strata")
    options.output_dir.mkdir(parents=True, exist_ok=True)
    output = Path(tempfile.mkdtemp(prefix="desktop-demo-", dir=options.output_dir)).resolve()
    trace = output / "trace.jsonl"
    print(trace, flush=True)
    companions = ["--with-firefox", "--with-settings", (strata.TARGET / "debug/kylver-settings").resolve()]
    folder = "/tmp/Workspace/Projects" if options.verify else "/tmp/Demo/Projects"
    with (
        trace.open("x") as log,
        strata.driver(Path(binary).resolve(), folder, options.verify, companions=companions,
                      record_dir=output if options.record else None) as stream,
    ):
        demo = Desktop(stream, log, output, None)
        if options.verify:
            demo.run_files(options.verify)
        else:
            demo.run()
    if options.verify:
        print(f"Verified Strata {options.verify} after Firefox submission and Settings navigation. "
              "Independent workspace check passed.")
    else:
        print("Verified Strata preview, Firefox form submission, Settings navigation and input refusals.")


if __name__ == "__main__":
    main()
