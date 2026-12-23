#!/usr/bin/env python3
# SPDX-License-Identifier: MIT

import importlib.util
import json
import unittest
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("demo", Path(__file__).with_name("demo-automation-panel.py"))
demo = importlib.util.module_from_spec(spec)
spec.loader.exec_module(demo)

LEFT = dict(id=1, name="DP-1", x=-1920, y=0, width=1920, height=1080, scale_120=120, transform=0)
RIGHT = dict(id=2, name="HDMI-A-1", x=0, y=0, width=2560, height=1440, scale_120=150, transform=1)
LAYOUT = {d["name"]: {k: d[k] for k in demo.DISPLAY_FIELDS} for d in [LEFT, RIGHT]}
SHOWN = dict(epoch=3, event="presented", outputs=[LEFT, RIGHT])
CLEAR = dict(epoch=3, event="cleared", outputs=[RIGHT, LEFT])
CLICK = dict(epoch=3, event="click", id=2)
PREFIX = "2026-12-23T01:00:00.345670Z  INFO kylver_compositor::state::broker_badge::drm: PANEL_DRM "
PROMPT = "Protected status bar prompt committed\n"
KEY = 'STOP badge stopped by user trigger="Super+Escape"\n'
BUTTON = 'STOP badge stopped by user trigger="click"\n'


def line(event):
    return PREFIX + json.dumps(event, separators=(",", ":")) + "\n"


START = PROMPT + line(SHOWN)


class DrmEvidenceTests(unittest.TestCase):
    @patch("subprocess.check_output")
    def test_layout_excludes_private_metadata_and_disabled_outputs(self, query):
        rows = [dict(d, enabled=True, serial="private") for d in LAYOUT.values()]
        query.return_value = json.dumps({"data": rows + [{"enabled": False}]})
        self.assertEqual(demo.drm_layout("DP-1"), LAYOUT)
        with self.assertRaises(SystemExit):
            demo.drm_layout("DP-3")
        rows[1]["mirror_of"] = "DP-1"
        query.return_value = json.dumps({"data": rows})
        with self.assertRaises(SystemExit):
            demo.drm_layout("DP-1")

    @patch("builtins.print")
    def test_accepts_only_presented_outputs_and_identifies_the_clicked_screen(self, report):
        self.assertEqual(demo.presentation(START, LAYOUT), SHOWN)
        for trigger, log in [(None, ""), ("Super+Escape", KEY), ("click", BUTTON + line(CLICK))]:
            demo.verify_clear(START + log + line(CLEAR), SHOWN, trigger, LAYOUT)
        report.assert_any_call("STOP clicked on", "HDMI-A-1")

    @patch("builtins.print")
    def test_vblank_clearance_in_smithay_drm_spans(self, _report):
        for backend in ("drm_atomic", "drm_legacy"):
            cleared = line(CLEAR).replace("INFO ", f"INFO {backend}: ")
            for trigger, log in [(None, ""), ("Super+Escape", KEY), ("click", BUTTON + line(CLICK))]:
                with self.subTest(backend=backend, trigger=trigger):
                    demo.verify_clear(START + log + cleared, SHOWN, trigger, LAYOUT)

    def test_drm_receipt_diagnostics_redact_untrusted_text(self):
        cleared = line(CLEAR).replace("INFO ", "INFO drm_atomic: ")
        for bad in [
            cleared.replace("drm_atomic", "private"),
            cleared.replace("drm_atomic:", "private: drm_atomic:"),
            cleared.replace("kylver_compositor", "private"),
            cleared.replace("INFO", "WARN"),
            cleared.rstrip(),
        ]:
            with self.subTest(bad=bad), self.assertRaisesRegex(SystemExit, r"^Malformed DRM receipt line 3\.$"):
                demo.verify_clear(START + bad, SHOWN, None, LAYOUT)
        with self.assertRaisesRegex(SystemExit, r"^Invalid DRM receipt JSON at line 3\.$"):
            demo.drm_events(START + PREFIX + "private\n")

    def test_no_plain_escape_on_drm(self):
        escape = KEY.replace("Super+", "")
        self.assertEqual(demo.stop_trigger(escape, "nested"), "Escape")
        for trigger in [escape, "", KEY + KEY, BUTTON + KEY, KEY.replace("Super+", "Alt+")]:
            with self.subTest(trigger=trigger), self.assertRaises(SystemExit):
                demo.stop_trigger(trigger, "drm")

    def test_invalid_or_stale_evidence_does_not_authorize_a_read(self):
        cases = [
            PROMPT, START + line(SHOWN), line(SHOWN) + PROMPT, START + line(CLEAR),
            START + KEY, START.rstrip(), START.replace("INFO", "WARN"), PROMPT + PREFIX + "{\n",
            START.replace('"epoch":3', '"epoch":2,"epoch":3'),
            PROMPT + line(dict(SHOWN, event="cleared")), PROMPT + line(dict(SHOWN, epoch=0)),
            PROMPT + line(dict(SHOWN, epoch=True)), PROMPT + line(dict(SHOWN, unexpected="private")),
        ]
        for outputs in [[], [LEFT], [LEFT, LEFT], [LEFT, dict(RIGHT, name="DP-1")],
                        [LEFT, dict(RIGHT, id=1)], [LEFT, dict(RIGHT, scale_120=120)],
                        [LEFT, dict(RIGHT, serial="private")], [LEFT, dict(RIGHT, transform=True)]]:
            cases.append(PROMPT + line(dict(SHOWN, outputs=outputs)))
        for log in cases:
            with self.subTest(log=log), self.assertRaises(SystemExit):
                demo.presentation(log, LAYOUT)

    def test_stale_incomplete_or_out_of_order_clear_fails(self):
        for tail in ["", line(CLEAR) + line(CLEAR), line(CLICK) + line(CLEAR),
                     line(dict(CLEAR, epoch=2)), line(dict(CLEAR, outputs=[LEFT])),
                     line(dict(CLEAR, outputs=[LEFT, dict(RIGHT, id=4)])), KEY + line(CLEAR)]:
            with self.subTest(tail=tail), self.assertRaises(SystemExit):
                demo.verify_clear(START + tail, SHOWN, None, LAYOUT)

    def test_click_must_match_trigger_epoch_and_output(self):
        for tail in [BUTTON + line(CLEAR), KEY + line(CLICK) + line(CLEAR),
                     BUTTON + line(CLEAR) + line(CLICK), BUTTON + line(CLICK) + BUTTON + line(CLEAR),
                     line(CLICK) + line(CLEAR) + BUTTON, BUTTON + line(CLICK) + line(CLICK) + line(CLEAR),
                     BUTTON + line(dict(CLICK, id=5)) + line(CLEAR),
                     BUTTON + line(dict(CLICK, epoch=1)) + line(CLEAR)]:
            with self.subTest(tail=tail), self.assertRaises(SystemExit):
                demo.verify_clear(START + tail, SHOWN, "click", LAYOUT)

    @patch("builtins.print")
    @patch("time.sleep")
    def test_delayed_clear_leaves_time_for_visual_confirmation(self, sleep, report):
        complete = START + KEY + line(CLEAR)
        with patch.object(demo, "host_log", side_effect=[START + KEY, complete, complete]):
            demo.await_clear(SHOWN, "Super+Escape", LAYOUT)
        sleep.assert_called_with(1)
        report.assert_called_once()

    @patch("time.monotonic", side_effect=[0, 1, 4])
    @patch("time.sleep")
    def test_clear_has_a_deadline(self, sleep, _clock):
        with patch.object(demo, "host_log", return_value=START):
            with self.assertRaisesRegex(SystemExit, "Timed out"):
                demo.await_clear(SHOWN, None, LAYOUT)
        sleep.assert_called_once_with(0.05)


if __name__ == "__main__":
    unittest.main()
