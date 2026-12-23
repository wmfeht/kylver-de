#!/usr/bin/env python3
# SPDX-License-Identifier: MIT

import importlib.util
import io
import json
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("audio", Path(__file__).with_name("demo-automation-audio.py"))
audio = importlib.util.module_from_spec(spec)
spec.loader.exec_module(audio)

PROMPT = "Audio demo prompt requested\n"
APPROVAL = PROMPT + "Audio demo approved\n"
DENIAL = "Audio demo denied by user\n"
PRESENT = "STOP badge presented on all enabled outputs\n"
ESCAPE = 'STOP badge stopped by user trigger="Escape"\n'
KEY = ESCAPE.replace("Escape", "Super+Escape")
BUTTON = ESCAPE.replace("Escape", "click")
LEFT = dict(id=1, name="DP-1", x=-1920, y=0, width=1920, height=1080, scale_120=120, transform=0)
RIGHT = dict(id=2, name="HDMI-A-1", x=0, y=0, width=2560, height=1440, scale_120=150, transform=1)
LAYOUT = {d["name"]: {k: d[k] for k in audio.panel.DISPLAY_FIELDS} for d in [LEFT, RIGHT]}
SHOWN = dict(epoch=3, event="presented", outputs=[LEFT, RIGHT])
CLEAR = dict(epoch=3, event="cleared", outputs=[RIGHT, LEFT])
CLICK = dict(epoch=3, event="click", id=2)
PREFIX = "2026-12-23T01:00:00.345670Z  INFO kylver_compositor::state::broker_badge::drm: PANEL_DRM "


def line(event):
    return PREFIX + json.dumps(event) + "\n"


START = PRESENT + line(SHOWN)


class Replies(unittest.TestCase):
    def test_cli_round_trip_requires_exact_request_sequence_and_no_extra_frames(self):
        with tempfile.TemporaryDirectory() as tmp:
            cli = Path(tmp) / "client"
            cli.write_text('''#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
import json, sys
requests = []
for line in sys.stdin:
    r = json.loads(line)
    requests.append(r)
    if len(requests) == 1:
        assert r == dict(id=1, op="hello", version=1, request=["audio.inspect"])
        reply = dict(id=1, ok=True, granted=[], session="s11-32", version=1, environment="live",
                     isolation="local-unconfined", timing="realtime", delivery_modes=[],
                     max_outcome_strength="accepted", expires_in_s=119,
                     limits=dict(max_request_bytes=65536, max_reply_bytes=262144, max_inline_png_bytes=49152,
                                 max_sequence_steps=16, max_sequence_ms=5000, max_wait_ms=15000))
    elif len(requests) == 2:
        assert r == dict(id=2, op="ui.inspect", scope="audio.default_output")
        reply = dict(id=2, ok=True, muted=True, volume_pct=50)
    else:
        reply = dict(id=r["id"], ok=False, error=dict(code="denied", message="no active grant"))
        if r["op"] == "ui.act":
            reply["delivered"] = False
    print(json.dumps(reply), flush=True)
assert [r["id"] for r in requests] == [1, 2, 2, 3, 4, 5, 6, 7, 8]
assert requests[1] == requests[2] == dict(requests[3], id=2)
assert requests[4] == dict(id=4, op="ui.inspect", ref="device")
assert requests[5] == dict(id=5, op="desktop.snapshot")
assert requests[6] == dict(id=6, op="ui.screenshot", surface="bar", delivery="handle")
assert requests[7] == dict(requests[8], id=7) == dict(id=7, op="ui.act", request_id="test", ref="device",
                                                  expected_revision=1, action="set_muted", value=True)
''')
            cli.chmod(0o700)
            with patch.object(audio.panel, "CLI", cli):
                audio.drive("allow")
                with cli.open("a") as file:
                    file.write('print("extra frame")\n')
                with self.assertRaisesRegex(SystemExit, "trailing"):
                    audio.drive("allow")

    def test_rejects_approval_in_any_other_slot(self):
        frame = b'{"id":2,"ok":true,"muted":true,"volume_pct":50}\n'
        for mode, index in (("allow", 2), ("deny", 1), ("expire", 1), ("stop", 1)):
            self.assertRaises(SystemExit, audio.verify_reply, frame, index, mode)

    def test_malformed_or_changed_frames(self):
        for frame in (b'', b'{}', b'no data\n', b'{"id":2,"ok":1,"muted":true,"volume_pct":50}\n',
                      b'{"id":2,"ok":true,"muted":1,"volume_pct":50}\n',
                      b'{"id":2,"ok":true,"muted":true,"volume_pct":50,"label":"private"}\n',
                      b'{"id":2,"ok":true,"muted":true,"volume_pct":51,"volume_pct":50}\n'):
            self.assertRaises(SystemExit, audio.verify_reply, frame, 1, "allow")
        for delivered in (True, 0, None):
            frame = json.dumps(dict(id=8, ok=False, delivered=delivered,
                                    error=dict(code="denied", message="no active grant")))
            self.assertRaises(SystemExit, audio.verify_reply, (frame + "\n").encode(), 8, "stop")


class Decisions(unittest.TestCase):
    def test_rejects_expiry_as_denial(self):
        broker = PROMPT + "Audio inspection not approved\n"
        audio.verify_decision("deny", "nested", DENIAL, broker)
        audio.verify_decision("expire", "drm", "", PROMPT)
        for host in ("", DENIAL * 2, DENIAL + PRESENT, DENIAL + BUTTON, DENIAL + line(SHOWN)):
            self.assertRaises(SystemExit, audio.verify_decision, "deny", "nested", host, broker)
        self.assertRaises(SystemExit, audio.verify_decision, "expire", "drm", DENIAL, broker)

    def test_requires_exact_approval_before_presentation(self):
        audio.verify_decision("allow", "nested", PRESENT, APPROVAL)
        for broker in (PROMPT, APPROVAL + PROMPT, APPROVAL + "Audio inspection not approved\n",
                       APPROVAL + APPROVAL, "prefix " + APPROVAL, "Audio demo approved\n" + PROMPT):
            self.assertRaises(SystemExit, audio.verify_decision, "allow", "nested", PRESENT, broker)
        for host in ("", PRESENT * 2, PRESENT + KEY, PRESENT + DENIAL, PRESENT + line(SHOWN)):
            self.assertRaises(SystemExit, audio.verify_decision, "allow", "nested", host, APPROVAL)

    def test_requires_backend_specific_user_stop(self):
        for trigger, backend, expected in [(ESCAPE, "nested", "Escape"), (KEY, "drm", "Super+Escape"),
                                           (BUTTON, "nested", "click"), (BUTTON, "drm", "click")]:
            self.assertEqual(audio.verify_decision("stop", backend, PRESENT + trigger, APPROVAL), expected)
        for backend, host in (("nested", PRESENT), ("drm", PRESENT + ESCAPE), ("nested", PRESENT + KEY),
                              ("drm", KEY + PRESENT), ("nested", PRESENT + BUTTON + BUTTON)):
            self.assertRaises(SystemExit, audio.verify_decision, "stop", backend, host, APPROVAL)

    def check_wait(self, times, ready):
        with patch.object(audio.time, "monotonic", side_effect=times), \
                patch.object(audio.panel, "ready", side_effect=ready), \
                patch.object(audio.select, "select", side_effect=[([], [], [])] * (len(times)-2) + [([1], [], [])]):
            audio.verify_expiry(1)

    def test_expiry_needs_blocked_readiness_and_full_wait(self):
        self.check_wait([0, 0.2, 0.5, 13.9, 15.1], [True, False, False])
        self.assertRaises(SystemExit, self.check_wait, [0, .2, .8], [False])
        self.assertRaises(SystemExit, self.check_wait, [0, .2, 13, 15], [False, True])
        self.assertRaises(SystemExit, self.check_wait, [0, .2, 15], [True])
        self.assertRaises(SystemExit, self.check_wait, [0, .2, 1, 15], [False, True])


class DisplayEvidence(unittest.TestCase):
    def test_independent_outputs_only(self):
        with patch.object(audio.panel, "fixture_query") as query:
            query.return_value = [dict(LEFT, enabled=True), dict(RIGHT, enabled=True)]
            self.assertEqual(audio.layout(), LAYOUT)
            query.assert_called_once_with("monitor", "list")
            for outputs in ([], [dict(LEFT, enabled=False)], [dict(RIGHT, enabled=True, mirror_of="DP-1")],
                            [dict(LEFT, name="bad\nname", enabled=True)], [dict(LEFT, enabled=True)] * 2):
                query.return_value = outputs
                self.assertRaises(SystemExit, audio.layout)

    def test_click_and_keyboard_proof(self):
        for stop, trigger in ((KEY, "Super+Escape"), (BUTTON + line(CLICK), "click"), ("", None)):
            out = io.StringIO()
            with redirect_stdout(out):
                audio.verify_drm("private seed\n" + START + stop + line(CLEAR), LAYOUT, trigger)
            self.assertIn("DRM badge cleared", out.getvalue())
            self.assertEqual("STOP clicked on HDMI-A-1" in out.getvalue(), trigger == "click")
            self.assertNotIn("private seed", out.getvalue())

    def test_rejects_stale_incomplete_malformed_or_misordered_receipts(self):
        end = line(CLEAR)
        for log in (START, START + line(dict(CLEAR, epoch=4)), START + end + end,
                    START + line(dict(CLEAR, outputs=[LEFT])), START + line(dict(CLEAR, outputs=[LEFT, LEFT])),
                    START + line(dict(CLEAR, outputs=[LEFT, dict(RIGHT, scale_120=120)])),
                    PRESENT + line(CLEAR) + line(SHOWN), line(SHOWN) + PRESENT + end,
                    PRESENT + line(dict(SHOWN, private="seed")) + end, START + PREFIX + "bad\n" + end):
            self.assertRaises(SystemExit, audio.verify_drm, log, LAYOUT, None)
        for stop in (BUTTON, line(CLICK) + BUTTON, BUTTON + line(dict(CLICK, id=4)),
                     BUTTON + line(dict(CLICK, epoch=1)), BUTTON + line(dict(CLICK, id=True))):
            self.assertRaises(SystemExit, audio.verify_drm, START + stop + end, LAYOUT, "click")


if __name__ == "__main__":
    unittest.main()
