#!/usr/bin/env python3
# SPDX-License-Identifier: MIT

import importlib.util
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import MagicMock, Mock, patch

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


def inspection(frame, tick, reference):
    return dict(ok=True, surface="s1", frame_id=frame, semantic_revision=frame, controls=[
        dict(role="button", actions=[], name="Check panel", ref=f"check{frame}"),
        dict(role="button", actions=[], name=f"Tick {tick}", ref=reference),
    ])


class NestedReceiptTests(unittest.TestCase):
    def check_receipt(self, target, status, revision, dirty, *, git_output=None, mode="expire"):
        launcher = Path(__file__).resolve().with_name("demo-automation-panel.sh")
        args = [mode] if target == "panel" else ["--" + target, mode]
        with tempfile.TemporaryDirectory() as root:
            script = """
                cargo() { :; }
                cp() { if [[ $* == *fixture.updates* ]]; then echo ticker; fi; }
                git() {
                    if [[ $REVISION == unknown ]]; then return 127; fi
                    if [[ $1 == rev-parse ]]; then echo "$REVISION"; else echo ' M private'; fi
                }
                env() { echo 'private session output'; return "$STATUS"; }
                source "$0"
            """
            result = subprocess.run(
                ["/usr/bin/bash", "-c", script, launcher, *args], cwd=root,
                env=dict(HOME=root, PATH="/usr/bin", DISPLAY=":0", STATUS=str(status),
                         REVISION=git_output or revision),
                text=True, capture_output=True, timeout=5,
            )
            self.assertEqual(result.returncode, status, result.stderr)
            self.assertIn("private session output", result.stdout)
            self.assertEqual("ticker" in result.stdout, target == "panel" and mode == "updates")
            receipt, = (Path(root) / "target/automation-panel").iterdir()
            self.assertIn(str(receipt), result.stdout)
            self.assertEqual(receipt.stat().st_mode & 0o777, 0o600)
            self.assertEqual(receipt.read_text(),
                             f"revision={revision} dirty={dirty} target={target} mode={mode} backend=nested\n"
                             f"exit_status={status}\n")

    def test_panel_logs_only_metadata_and_preserves_failure(self):
        self.check_receipt("panel", 73, "a" * 40, "true")

    def test_invalid_revision_cannot_add_fields(self):
        self.check_receipt("panel", 0, "unknown", "true", git_output="a" * 40 + "\nprivate output")

    def test_panel_runs_without_git(self):
        self.check_receipt("panel", 0, "unknown", "unknown")

    @unittest.skipUnless(Path("/usr/bin/foot").is_file(), "window launcher requires Foot")
    def test_window_logs_its_own_target(self):
        for mode in ("expire", "updates", "updates-expire"):
            self.check_receipt("window", 0, "b" * 40, "true", mode=mode)
        self.check_receipt("panel", 0, "b" * 40, "true", mode="updates")

    @unittest.skipUnless(all(Path("/usr/bin", tool).is_file() for tool in ("Xwayland", "zenity")),
                         "XWayland rehearsal requires Xwayland and Zenity")
    def test_xwayland_logs_its_own_target(self):
        for mode in ("allow", "updates", "updates-expire", "stop", "deny", "expire"):
            self.check_receipt("xwayland", 0, "d" * 40, "true", mode=mode)

    @unittest.skipUnless(Path("/usr/bin/foot").is_file(), "launcher rehearsal requires Foot")
    def test_launcher_receipt(self):
        self.check_receipt("launcher", 0, "c" * 40, "true")


class LauncherTests(unittest.TestCase):
    def setUp(self):
        self.surface = "s0123456789abcdef"
        self.first, self.before = self.frame(1, 2)
        self.last, self.after = self.frame(2, 1)
        self.stable = dict(self.last, stable_ms=150)
        del self.stable["controls"]
        self.refusal = dict(id=2, ok=False, error=dict(code="denied"))
        self.stale = dict(id=2, ok=False, error=dict(code="stale_frame"))
        self.log = demo.LAUNCHER_COMMITTED + "\n" + demo.PRESENTED + "\n"
        self.fixture = Mock(spec=demo.LauncherWindows)

    def frame(self, number, count):
        base = dict(id=2, ok=True, surface=self.surface, frame_id=number,
                    semantic_revision=number, structural_revision=number)
        rows = [dict(role="option", name=None, name_status="missing", revision=number,
                     actions=[], scroll_parent=None, bounds_logical=[0, 40 * i, 200, 40],
                     bounds_px=[0, 40 * i, 200, 40], ref=f"b123456789abcdef0-{number}{i}",
                     states=["selected"] if i == 0 else []) for i in range(count)]
        scene = dict(base, selected_item=rows[0]["ref"], cursor=number, bounds_logical=[0, 0, 1440, 900],
                     scale_120=120, focused_window=None, pointer_target=None, blocking_modal=None,
                     keyboard_owner=dict(kind="panel", surface=self.surface, ref=self.surface))
        return dict(base, controls=rows), scene

    def rehearse(self, replies, mode="allow", first=None, logs=None):
        hello = dict(id=1, ok=True, granted=[])
        with patch("builtins.print"), patch("time.sleep"), \
                patch("time.monotonic_ns", side_effect=[0, 150_000_000]), \
                patch.object(demo, "host_log", side_effect=logs or [self.log]), \
                patch.object(demo, "prompt", return_value=first or self.first) as ask, \
                patch.object(demo, "exchange", side_effect=[hello, *replies, self.refusal]) as exchange:
            demo.rehearse(None, None, mode, "nested", None, self.fixture)
        ask.assert_called_once_with(None, None, mode, "nested", demo.LAUNCHER_PROMPT, demo.LAUNCHER_COMMITTED)
        self.assertEqual(exchange.call_args.args[1], demo.LAUNCHER_PROMPT)
        return [call.args[1] for call in exchange.call_args_list[1:-1]]

    def test_rechecks_anonymous_rows_on_the_same_surface_within_eight_reads(self):
        updated, scene = self.frame(3, 1)
        requests = self.rehearse([self.first, self.before, self.stable, self.stale,
                                   self.last, scene, updated], first=self.stale)
        self.assertEqual([q["id"] for q in requests], list(range(3, 10)))
        self.assertEqual(requests[0], dict(demo.LAUNCHER_PROMPT, id=3))
        self.assertEqual(requests[2]["until"], dict(surface=self.surface, stable_ms=150))
        for i in (1, 3, 4, 5, 6):
            op = "desktop.snapshot" if i in (1, 5) else "ui.inspect"
            self.assertEqual(requests[i], dict(id=i + 3, op=op, scope=self.surface))
        self.fixture.remove_result.assert_called_once()
        second, before = self.frame(2, 2)
        with self.assertRaisesRegex(SystemExit, "read limit"):
            self.rehearse([self.first, before, second, self.stable, self.stale,
                           self.last, scene], first=self.stale)

    def test_rejects_private_fields_wrong_routing_and_stale_evidence(self):
        for target, changes in [
            (self.first, dict(query="secret")), (self.before, dict(focused_window="private")),
            (self.first["controls"][1], dict(states=["selected"])),
            (self.first["controls"][1], dict(name="title")),
            (self.last["controls"][0], dict(actions=["click"])),
            (self.last["controls"][0], dict(value="private")),
            (self.last["controls"][0], dict(ref=self.before["selected_item"])),
            (self.stable, dict(surface="other")), (self.after, dict(keyboard_owner=None)),
            (self.after, dict(cursor=1)), (self.after, dict(selected_item=self.before["selected_item"])),
            (self.after, dict(frame_id=1)), (self.after, dict(pointer_target=dict(kind="window"))),
        ]:
            with self.subTest(changes=changes), patch.dict(target, changes), self.assertRaises(SystemExit):
                self.rehearse([self.before, self.stable, self.last, self.after])
        with self.assertRaises(SystemExit):
            self.rehearse([], logs=[self.log + demo.WINDOW_COMMITTED])

    def test_denial_and_expiry_never_remove_a_result(self):
        for mode in ("deny", "expire"):
            requests = self.rehearse([self.refusal], mode, first=self.refusal)
            self.assertEqual(requests, [dict(demo.LAUNCHER_PROMPT, id=3)])
        self.fixture.remove_result.assert_not_called()

    def test_escape_interrupts_wait_then_rejects_a_fresh_snapshot(self):
        stopped = self.log + 'STOP badge stopped by user trigger="Escape"\n'
        with patch.object(demo, "send") as send, patch.object(demo, "receive", return_value=self.refusal):
            reads = self.rehearse([self.before, self.refusal], "stop", logs=[self.log, self.log, stopped])
            send.assert_called_once_with(None, dict(id=4, op="ui.wait", until=dict(surface=self.surface, stable_ms=5000)))
            self.assertEqual(reads[-1], dict(id=5, op="desktop.snapshot", scope=self.surface))
            self.fixture.remove_result.assert_not_called()
            with self.assertRaises(SystemExit):
                self.rehearse([self.before, self.before], "stop", logs=[self.log, self.log, stopped])

    def test_no_launcher_drm_or_update_modes(self):
        for args in [("allow", "drm"), ("updates", "nested"), ("updates-expire", "nested")]:
            with self.subTest(args=args), self.assertRaises(SystemExit):
                demo.main(*args, "launcher")

    @patch("time.sleep")
    @patch.object(demo, "private_display", return_value="/isolated/run/wayland-1")
    def test_launcher_uses_only_two_disposable_clients_and_reaps_both_on_failure(self, _display, _sleep):
        first = dict(id=1, app_id="private.fixture1", focused=True, settling=False)
        second = dict(id=2, app_id="private.fixture2", focused=False, settling=False)
        both = [first, second]
        shown = dict(panel_id="launcher", role="launcher", visible=True, width=1440, height=900)
        replacement = [dict(second, id=3)]
        results = [both, both, None, [], [shown], both, replacement, replacement]
        with patch("subprocess.Popen") as launch, patch.object(demo, "fixture_query", side_effect=results) as query:
            children = [MagicMock() for _ in range(2)]
            for child in children:
                child.__enter__.return_value = child
                child.poll.return_value = None
            launch.side_effect = children
            with self.assertRaisesRegex(SystemExit, "replaced"), demo.launcher_fixture() as fixture:
                self.assertEqual(query.call_args_list[2].args, ("launcher", "show", "windows"))
                fixture.remove_result()
            for i, child in enumerate(children, 1):
                launch_args = launch.call_args_list[i - 1]
                self.assertEqual(launch_args.kwargs["env"]["WAYLAND_DISPLAY"], "/isolated/run/wayland-1")
                self.assertIn(f"--app-id=private.fixture{i}", launch_args.args[0])
                child.terminate.assert_called()
                child.wait.assert_called()


class UpdatingBarTests(unittest.TestCase):
    def setUp(self):
        self.first = inspection(1, 8, "old")
        self.before = dict(id=3, ok=True, surface="s1", frame_id=1, semantic_revision=1,
                           cursor=42, bounds_logical=[0, 0, 800, 30], scale_120=120)
        self.stale = dict(id=2, ok=False, error=dict(code="stale_frame", message="panel frame changed"))
        self.busy = dict(id=4, ok=False, error=dict(code="timeout"))
        self.stable = dict(id=5, ok=True, surface="s1", frame_id=3, semantic_revision=3, stable_ms=150)
        self.changed = dict(self.before, id=6, cursor=43, frame_id=3, semantic_revision=3)
        self.view = inspection(3, 10, "new")
        self.view["controls"].extend(dict(role="textinput", name=None, name_status="redacted", actions=[])
                                     for _ in range(2))

    def verify(self, times=(0, 1610, 1610, 1770), replies=None, first=None):
        if replies is None:
            replies = [self.before, self.busy, self.stable, self.changed, self.view]
        responses = [dict(reply, id=i) for i, reply in enumerate(replies, 3)]
        with patch("time.monotonic_ns", side_effect=[t * 1_000_000 for t in times]), \
                patch.object(demo, "host_log", return_value=demo.PRESENTED), \
                patch.object(demo, "exchange", side_effect=responses) as send:
            demo.approved(None, first or self.first, "updates", "nested")
        return [call.args[1] for call in send.call_args_list]

    @patch("builtins.print")
    def test_counter_advances_after_long_wait_times_out(self, report):
        requests = self.verify()
        self.assertEqual([r["id"] for r in requests], list(range(3, 8)))
        self.assertEqual(requests[3]["changes_since"], self.before["cursor"])
        self.assertEqual(requests[1]["until"]["stable_ms"], 1300)
        self.assertEqual(requests[2]["until"]["stable_ms"], 150)
        self.assertTrue(requests[4]["include_non_actionable"])
        self.assertIn("Tick 8 advanced to Tick 10", report.call_args.args[0])

    @patch("builtins.print")
    def test_retries_opening_and_changed_snapshot_only_with_fresh_ids(self, _report):
        requests = self.verify(first=self.stale, replies=[
            self.first, self.before, self.busy, self.stable, self.stale, self.changed, self.view,
        ])
        self.assertEqual([r["id"] for r in requests], list(range(3, 10)))
        self.assertEqual(requests[0], dict(demo.PROMPT, id=3))
        self.assertEqual(requests[5], dict(requests[4], id=8))
        self.assertEqual(requests[5]["changes_since"], self.before["cursor"])
        self.assertTrue(requests[6]["include_non_actionable"])

    @patch("builtins.print")
    def test_retries_both_waits_with_the_remaining_time(self, _report):
        requests = self.verify(times=(0, 200, 1600, 1600, 1900, 2050), replies=[
            self.before, self.stale, self.busy, self.stale, self.stable, self.changed, self.view,
        ])
        waits = [r for r in requests if r["op"] == "ui.wait"]
        self.assertEqual([r["timeout_ms"] for r in waits], [1600, 1400, 1500, 1200])
        self.assertEqual([r["id"] for r in waits], [4, 5, 6, 7])

    def test_retries_cannot_exceed_the_grant_or_wait_deadline(self):
        with self.assertRaisesRegex(SystemExit, "No retries"):
            self.verify(first=self.stale, replies=[self.first, self.stale, self.stale])
        with self.assertRaisesRegex(SystemExit, "original deadline"):
            self.verify(times=(0, 301), replies=[self.before, self.stale])
        with self.assertRaisesRegex(SystemExit, "ended before"):
            self.verify(times=(0, 1600, 1600, 1800, 1900),
                        replies=[self.before, self.busy, self.stale, self.stable])

    def test_rejects_stale_responses_with_payload_and_other_failures(self):
        for reply in [
            dict(self.stale, controls=[]), dict(self.stale, cursor=123),
            dict(self.stale, error=dict(code="stale_frame", detail="data")),
            dict(self.stale, error=dict(code="stale_frame", message="private")),
            dict(self.stale, error=dict(code="denied")),
        ]:
            with self.subTest(reply=reply), self.assertRaises(SystemExit):
                self.verify(replies=[reply])

    @patch("builtins.print")
    @patch("time.monotonic_ns", side_effect=[0, 1_600_000_000, 1_600_000_000, 1_750_000_000])
    def test_drm_can_clear_after_last_permitted_read(self, _clock, _report):
        hello = dict(id=1, ok=True, granted=[])
        refused = dict(id=2, ok=False, error=dict(code="denied"))
        replies = [self.before, self.busy, self.stable, self.stale, self.changed, self.stale, self.view]
        responses = [dict(reply, id=i) for i, reply in enumerate(replies, 3)]
        log = START + demo.PRESENTED + "\n"
        with patch.object(demo, "host_log", side_effect=[log, log, log + line(CLEAR)]), \
                patch.object(demo, "prompt", return_value=self.first), \
                patch.object(demo, "exchange", side_effect=[hello, *responses, refused]) as send:
            shown, trigger = demo.rehearse(None, None, "updates", "drm", LAYOUT)
            self.assertEqual(send.call_args_list[-2].args[1]["id"], 9)
            self.assertEqual(send.call_args_list[-1].args[1], demo.PROMPT)
            demo.verify_clear(demo.host_log(), shown, trigger, LAYOUT)

    def test_wait_cannot_report_a_result_early(self):
        for times in [(0, 1200), (0, 1610, 1610, 1620)]:
            with self.subTest(times=times), self.assertRaises(SystemExit):
                self.verify(times)

    def test_missing_or_stale_evidence_fails(self):
        for reply, key, bad in [
            (self.before, "surface", "other"), (self.busy, "error", {"code": "denied"}),
            (self.busy, "controls", []), (self.stable, "stable_ms", 1300),
            (self.stable, "frame_id", 1), (self.changed, "unchanged", True),
            (self.changed, "cursor", 42), (self.changed, "semantic_revision", 1),
            (self.view, "surface", "other"), (self.view["controls"][1], "name", "Tick 8"),
            (self.view["controls"][1], "ref", "old"), (self.view["controls"][0], "actions", ["click"]),
            (self.view["controls"][2], "name", "leaked"), (self.view["controls"][3], "name_status", "ok"),
            (self.view["controls"][1], "test_key", "tick"), (self.view, "extra", "fixture-secret"),
        ]:
            with self.subTest(key=key, bad=bad), patch.dict(reply, {key: bad}), self.assertRaises(SystemExit):
                self.verify()


class WindowEvidenceTests(unittest.TestCase):
    def setUp(self):
        self.bounds = [12, 42, 1416, 846]
        surface = "s0123456789abcdef"
        window = "w123456789abcdef0-1"
        self.first = dict(id=2, ok=True, surface=surface, cursor=3, structural_revision=42,
                          bounds_logical=self.bounds, scale_120=120, window=window, focused_window=window,
                          keyboard_owner=dict(kind="window", ref=window, surface=surface),
                          pointer_target=None, blocking_modal=None, selected_item=None)
        self.compact = dict(id=3, ok=True, surface=surface, cursor=3, structural_revision=42, unchanged=True)
        self.refusal = dict(ok=False, error=dict(code="denied"))
        self.log = demo.WINDOW_COMMITTED + "\n" + demo.PRESENTED + "\n"
        self.updates_log = demo.UPDATES_COMMITTED + "\n" + demo.PRESENTED + "\n"
        self.after = [189, 148, 1060, 634]
        self.tiled = dict(id=42, app_id="private.fixture", focused=True, floating=False,
                          settling=False, visual_bounds_logical=self.bounds)
        self.floating = dict(self.tiled, floating=True, visual_bounds_logical=self.after)

    def test_rejects_window_metadata_leaks_or_missing_focus(self):
        demo.verify_window(self.first, self.bounds)
        for change in [
            dict(title="Window fixture"), dict(app_id="private.fixture"), dict(output_id=1),
            dict(focused_window=None), dict(surface="focused_window"), dict(window="w1", focused_window="w1"),
            dict(pointer_target=dict(self.first["keyboard_owner"], ref="other")),
            dict(cursor=None), dict(bounds_logical=[0, 0, 40, 60]), dict(selected_item="other"),
        ]:
            with self.subTest(change=change), self.assertRaises(SystemExit):
                demo.verify_window(dict(self.first, **change), self.bounds)

    def run_approval(self, mode="allow", last=None, logs=None):
        replies = [self.compact, *[dict(self.refusal, id=i) for i in (4, 5, 2, 6)],
                   last or dict(self.compact, id=7)]
        with patch("builtins.print"), patch("time.sleep"), \
                patch.object(demo, "host_log", side_effect=logs or [self.log]), \
                patch.object(demo, "exchange", side_effect=replies) as send:
            demo.approved_window(None, self.first, mode, Mock(bounds=self.bounds), demo.WINDOW_COMMITTED)
        return [call.args[1] for call in send.call_args_list]

    def test_compact_reads_and_independent_refusals(self):
        reads = self.run_approval()
        scoped = dict(op="desktop.snapshot", scope=self.first["surface"])
        self.assertEqual(reads, [
            dict(scoped, id=3, changes_since=3), dict(demo.PROMPT, id=4),
            dict(id=5, op="desktop.snapshot"), dict(scoped, id=2),
            dict(demo.WINDOW_PROMPT, id=6), dict(scoped, id=7, changes_since=3),
        ])

    def test_missing_presentation_or_stale_cursor_fails(self):
        for log in [demo.PRESENTED, PROMPT + demo.PRESENTED, demo.PRESENTED + demo.WINDOW_COMMITTED]:
            with self.subTest(log=log), self.assertRaises(SystemExit):
                self.run_approval(logs=[log])
        for change in [dict(unchanged=False), dict(cursor=4), dict(title="private"), dict(surface="other")]:
            with self.subTest(change=change), self.assertRaises(SystemExit):
                self.run_approval(last=dict(self.compact, id=7, **change))

    def test_escape_requires_a_fresh_scoped_denial(self):
        stopped = self.log + 'STOP badge stopped by user trigger="Escape"\n'
        logs = [self.log, self.log, stopped, stopped]
        reads = self.run_approval("stop", dict(self.refusal, id=7), logs)
        self.assertEqual(reads[-1], dict(id=7, op="desktop.snapshot", scope=self.first["surface"]))
        with self.assertRaises(SystemExit):
            self.run_approval("stop", logs=logs)
        with self.assertRaises(SystemExit):
            self.run_approval("stop", logs=[self.log, stopped])

    @patch("builtins.print")
    def test_expired_window_request_retries_only_the_window(self, _report):
        replies = [dict(id=1, ok=True, granted=[]), dict(self.refusal, id=3), dict(self.refusal, id=2)]
        with patch.object(demo, "prompt", return_value=replies[-1]) as ask, \
                patch.object(demo, "exchange", side_effect=replies) as send:
            demo.rehearse(None, None, "expire", "nested", None, self.bounds)
        self.assertEqual(ask.call_args.args[-2:], (demo.WINDOW_PROMPT, demo.WINDOW_COMMITTED))
        self.assertEqual([c.args[1] for c in send.call_args_list[1:]],
                         [dict(demo.WINDOW_PROMPT, id=3), demo.WINDOW_PROMPT])

    @patch("time.sleep")
    @patch("subprocess.check_output")
    @patch("subprocess.Popen")
    @patch.object(demo, "private_display", return_value="/isolated/run/wayland-1")
    def test_launches_only_the_disposable_client_and_stops_it_on_error(self, _display, launch, query, _sleep):
        child = launch.return_value.__enter__.return_value
        child.poll.return_value = None
        settled = self.tiled
        query.side_effect = [json.dumps(dict(data=rows)) for rows in (
            [], [dict(settled, settling=True)], [dict(settled, focused=False)], [settled], [settled],
        )]
        with self.assertRaisesRegex(SystemExit, "cancel"), demo.window_fixture() as fixture:
            self.assertEqual(fixture.bounds, self.bounds)
            self.assertEqual(query.call_count, 5)
            raise SystemExit("cancel")
        self.assertEqual(launch.call_args.kwargs["env"]["WAYLAND_DISPLAY"], "/isolated/run/wayland-1")
        self.assertEqual(launch.call_args.args[0][-2:], ["/usr/bin/sleep", "35"])
        child.terminate.assert_called_once()
        child.wait.assert_called_once()

    def test_no_window_drm_or_panel_update_expiry_modes(self):
        for args in [("allow", "drm"), ("updates", "drm"), ("updates-expire", "drm")]:
            with self.subTest(args=args), self.assertRaises(SystemExit):
                demo.main(*args, "window")
        with self.assertRaises(SystemExit):
            demo.main("updates-expire")

    def updates(self, changed=None, compact=None, stale=None, log=None, mode="updates", xdisplay=None):
        new = "w123456789abcdef0-2"
        fixture = Mock(spec=demo.FixtureWindow, bounds=self.bounds, xdisplay=xdisplay)
        fixture.float_window.return_value = self.after
        changed = dict(self.first, id=3, bounds_logical=self.after, cursor=4, window=new,
                       focused_window=new, keyboard_owner=None) | (changed or {})
        replies = [dict(id=1, ok=True, granted=[])]
        if mode == "updates":
            replies.extend([changed, dict(self.compact, id=4, cursor=4) | (compact or {}),
                            dict(id=5, ok=False, error=dict(code="cursor_expired")) | (stale or {})])
            retries = (10, 11, 2)
        else:
            retries = (3, 2)
        replies.extend(dict(self.refusal, id=i) for i in retries)
        first = self.first if mode == "updates" else dict(self.refusal, id=2)
        with patch("builtins.print"), patch("time.sleep"), \
                patch.object(demo, "host_log", return_value=log or self.updates_log), \
                patch.object(demo, "prompt", return_value=first) as ask, \
                patch.object(demo, "exchange", side_effect=replies) as send:
            demo.rehearse(None, None, mode, "nested", None, fixture)
        action = "updates" if mode == "updates" else "expire"
        marker = demo.XWAYLAND_UPDATES_COMMITTED if xdisplay else demo.UPDATES_COMMITTED
        ask.assert_called_once_with(None, None, action, "nested", demo.WINDOW_UPDATES, marker)
        self.assertEqual(fixture.float_window.call_count, int(mode == "updates"))
        return [call.args[1] for call in send.call_args_list[1:]]

    def test_xwayland_updates_require_their_own_consent(self):
        log = demo.XWAYLAND_UPDATES_COMMITTED + demo.PRESENTED
        self.assertEqual(self.updates(log=log, xdisplay=":3"), self.updates())
        self.assertEqual(self.updates(xdisplay=":3", mode="updates-expire"), self.updates(mode="updates-expire"))
        for change in [dict(log=log), dict(xdisplay=":3"), dict(xdisplay=":3", log=self.updates_log + log),
                       dict(xdisplay=":3", log=demo.XWAYLAND_COMMITTED + demo.PRESENTED)]:
            with self.subTest(change=change), self.assertRaises(SystemExit):
                self.updates(**change)

    def test_update_checks_changed_then_compact_then_expired_then_replays(self):
        snapshot = dict(op="desktop.snapshot", scope=self.first["surface"])
        self.assertEqual(self.updates(), [
            dict(snapshot, id=3, changes_since=3), dict(snapshot, id=4, changes_since=4),
            dict(snapshot, id=5, changes_since=3), dict(demo.WINDOW_UPDATES, id=10),
            dict(demo.WINDOW_PROMPT, id=11), demo.WINDOW_UPDATES,
        ])
        self.assertEqual(self.updates(mode="updates-expire"),
                         [dict(demo.WINDOW_UPDATES, id=3), demo.WINDOW_UPDATES])

    def test_window_update_rejects_fixed_approval_stale_references_and_leaks(self):
        for change in [
            dict(log=self.log), dict(log=demo.WINDOW_COMMITTED + self.updates_log),
            dict(changed=self.compact), dict(changed=dict(cursor=3)),
            dict(changed=dict(window=self.first["window"], focused_window=self.first["window"])),
            dict(changed=dict(surface="sffffffffffffffff")), dict(changed=dict(bounds_logical=self.bounds)),
            dict(compact=dict(cursor=5)), dict(compact=dict(title="private")),
            dict(stale=dict(error=dict(code="denied"))), dict(stale=dict(window="private")),
        ]:
            with self.subTest(change=change), self.assertRaises(SystemExit):
                self.updates(**change)

    @patch("time.sleep")
    def test_update_reserves_the_last_read_for_expired_cursor(self, _sleep):
        fixture = Mock(bounds=self.bounds)
        fixture.float_window.return_value = self.after

        def advancing(_stream, request):
            number = request["id"]
            ref = f"w123456789abcdef0-{number}"
            return dict(self.first, id=number, cursor=number + 1, window=ref, focused_window=ref,
                        keyboard_owner=None, bounds_logical=self.after)

        with patch.object(demo, "host_log", return_value=self.updates_log), \
                patch.object(demo, "exchange", side_effect=advancing) as send, \
                self.assertRaisesRegex(SystemExit, "read limit"):
            demo.approved_window_updates(None, self.first, fixture)
        self.assertEqual([call.args[1]["id"] for call in send.call_args_list], list(range(3, 9)))

    @patch("time.sleep")
    def test_float_targets_only_the_original_private_window_and_waits_for_geometry(self, _sleep):
        child = Mock()
        child.poll.return_value = None
        tiled = json.dumps(dict(data=[self.tiled]))
        floating = json.dumps(dict(data=[self.floating]))
        with patch("subprocess.check_output", side_effect=[
            tiled, tiled, tiled, '{"status":"ok"}', tiled, tiled, floating, floating,
        ]) as query:
            fixture = demo.FixtureWindow(child)
            self.assertEqual(fixture.float_window(), self.after)
        self.assertEqual(query.call_args_list[3].args[0], [
            demo.CLI, "--socket", demo.ROOT / "run/control.sock", "--json", "window", "float", "42",
        ])
        for rows in [[], [self.tiled, self.tiled], [dict(self.tiled, id=43)],
                     [dict(self.tiled, app_id="other")], [dict(self.tiled, focused=False)]]:
            with self.subTest(rows=rows), \
                    patch("subprocess.check_output", return_value=json.dumps(dict(data=rows))) as query:
                with self.assertRaises(SystemExit):
                    fixture.float_window()
                self.assertEqual(query.call_count, 1)
        replacement = json.dumps(dict(data=[dict(self.floating, id=43)]))
        with patch("subprocess.check_output", side_effect=[tiled, '{"status":"ok"}', replacement]):
            with self.assertRaisesRegex(SystemExit, "fixture window changed"):
                fixture.float_window()

    @patch("builtins.print")
    @patch("time.sleep")
    def test_xwayland_replacement_on_private_display(self, _sleep, _report):
        log = demo.XWAYLAND_COMMITTED + demo.PRESENTED
        replies = [dict(id=1, ok=True, granted=[]), self.compact, *[dict(self.refusal, id=i) for i in (4, 5, 2, 6)],
                   dict(self.compact, id=7), dict(self.refusal, id=8), dict(self.refusal, id=2)]
        display = {"xwayland_display": ":7"}
        rows = [dict(self.tiled, app_id="zenity", title=demo.XWAYLAND_TITLE, id=i) for i in (10, 11)]
        clients = [MagicMock(), MagicMock()]
        for child in clients:
            child.__enter__.return_value = child
            child.poll.return_value = None
            child.wait.side_effect = lambda *args, child=child: setattr(child.poll, "return_value", 0)
        windows = [json.dumps(dict(data=[row])) for row in rows for _ in range(2)]
        host = dict(DISPLAY=":9", WAYLAND_DISPLAY="host", WAYLAND_SOCKET="42", XAUTHORITY="host")
        with (
            patch.dict(demo.os.environ, host), patch.object(demo, "private_display"),
            patch.object(demo, "host_log", return_value=log),
            patch.object(demo, "fixture_query", side_effect=[{}, display, [], display]),
            patch("subprocess.check_output", side_effect=windows),
            patch("subprocess.Popen", side_effect=clients) as launch,
            patch.object(demo, "prompt", return_value=self.first) as ask,
            patch.object(demo, "exchange", side_effect=replies) as send,
            demo.xwayland_fixture() as fixture,
        ):
            demo.rehearse(None, None, "allow", "nested", None, fixture)
        ask.assert_called_once_with(None, None, "allow", "nested", demo.WINDOW_PROMPT, demo.XWAYLAND_COMMITTED)
        self.assertEqual(send.call_args_list[-2].args[1],
                         dict(id=8, op="desktop.snapshot", scope=self.first["surface"]))
        for child, call in zip(clients, launch.call_args_list, strict=True):
            env = call.kwargs["env"]
            self.assertEqual((env["DISPLAY"], env["GDK_BACKEND"]), (":7", "x11"))
            self.assertFalse(env.keys() & {"WAYLAND_SOCKET", "WAYLAND_DISPLAY", "XAUTHORITY"})
            self.assertIn("--title=" + demo.XWAYLAND_TITLE, call.args[0])
            child.terminate.assert_called_once()
            child.wait.assert_called_once()

    @patch("builtins.print")
    @patch("time.sleep")
    def test_xwayland_replacement_requires_timely_scoped_refusal(self, _sleep, _report):
        snapshot = dict(op="desktop.snapshot", scope=self.first["surface"])
        fixture = Mock(identifier=10, xdisplay=":2")
        fixture.child.poll.return_value = None
        for identifier, reply, elapsed, log in [(10, self.refusal, 1, ""), (11, self.first, 1, ""),
                                                (11, self.refusal, 7, ""), (11, self.refusal, 1, demo.STOPPED)]:
            with self.subTest(identifier=identifier, elapsed=elapsed, log=log), \
                    patch.object(demo, "fixture_query", return_value=[]), \
                    patch.object(demo, "xwayland_fixture") as new, patch("time.monotonic", return_value=elapsed), \
                    patch.object(demo, "exchange", return_value=dict(reply, id=8)), \
                    patch.object(demo, "host_log", return_value=log), self.assertRaises(SystemExit):
                replacement = new.return_value.__enter__.return_value
                replacement.identifier = identifier
                replacement.child.poll.return_value = None
                demo.check_replacement(None, snapshot, fixture, 6)

    @patch.object(demo, "private_display")
    @patch("subprocess.Popen")
    def test_invalid_xwayland_displays_and_drm_never_launch(self, launch, _display):
        for display in (":8", ":8.0", "other:7", ":1\n", ":a", 1, ""):
            with self.subTest(display=display), \
                    patch.object(demo, "fixture_query", return_value={"xwayland_display": display}), \
                    self.assertRaises(SystemExit), demo.xwayland_fixture(":7" if display == ":8" else None):
                self.fail("unexpected display accepted")
        with self.assertRaises(SystemExit):
            demo.main("allow", "drm", "xwayland")
        launch.assert_not_called()

    def test_xwayland_denial_and_expiry_do_not_replace_the_window(self):
        replies = [dict(id=1, ok=True, granted=[]), dict(self.refusal, id=3), dict(self.refusal, id=2)]
        fixture = Mock(spec=demo.FixtureWindow, xdisplay=":7", child=Mock())
        for mode in ("deny", "expire"):
            with (
                self.subTest(mode=mode), patch("builtins.print"),
                patch.object(demo, "prompt", return_value=replies[-1]) as ask,
                patch.object(demo, "exchange", side_effect=replies),
            ):
                demo.rehearse(None, None, mode, "nested", None, fixture)
                ask.assert_called_once_with(None, None, mode, "nested", demo.WINDOW_PROMPT, demo.XWAYLAND_COMMITTED)
        fixture.child.terminate.assert_not_called()

    def test_wrong_xwayland_window_aborts_and_reaps_child(self):
        for window in [dict(self.tiled, title=demo.XWAYLAND_TITLE), dict(self.tiled, app_id="zenity", title="other")]:
            with self.subTest(window=window), patch.object(demo, "private_xdisplay", return_value=":7"), \
                    patch("subprocess.check_output", return_value=json.dumps(dict(data=[window]))), \
                    patch("subprocess.Popen") as launch:
                child = launch.return_value.__enter__.return_value
                child.poll.return_value = None
                with self.assertRaises(SystemExit), demo.xwayland_fixture():
                    self.fail("unexpected window accepted")
                child.terminate.assert_called_once()
                child.wait.assert_called_once()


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
