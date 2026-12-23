#!/usr/bin/env python3
# SPDX-License-Identifier: MIT

import importlib.util
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

spec = importlib.util.spec_from_file_location("strata", Path(__file__).with_name("demo-strata.py"))
strata = importlib.util.module_from_spec(spec)
spec.loader.exec_module(strata)


class DriverRecording(unittest.TestCase):
    def test_checks_recording_after_driver_finishes(self):
        with tempfile.TemporaryDirectory() as folder, patch.object(strata.subprocess, "Popen") as launch:
            output = Path(folder).resolve()
            recording = output / "session.mp4"

            def finish(timeout):
                recording.write_bytes(b"video")
                return 0

            launch.return_value.__enter__.return_value.wait.side_effect = finish
            with patch("builtins.print"), strata.driver("strata", "/tmp/Demo", record_dir=output):
                self.assertFalse(recording.exists())
            self.assertEqual(launch.call_args.args[0][-2:], ["--record", recording])
            self.assertTrue(recording.is_file())

    def test_requires_recording_only_when_requested(self):
        with tempfile.TemporaryDirectory() as folder, patch.object(strata.subprocess, "Popen") as launch:
            launch.return_value.__enter__.return_value.wait.return_value = 0
            with strata.driver("strata", "/tmp/Demo"):
                self.assertNotIn("--record", launch.call_args.args[0])
            with self.assertRaisesRegex(RuntimeError, "Missing or empty session recording"):
                with strata.driver("strata", "/tmp/Demo", record_dir=Path(folder).resolve()):
                    pass


class MenuTarget(unittest.TestCase):
    def setUp(self):
        self.item = dict(role="menu item", name="New File", bounds_px=[31, 40, 61, 20])
        self.menu = dict(role="menu", name="Launch.txt", bounds_px=[20, 25, 90, 85])
        for mark in [self.item, self.menu]:
            mark["bounds_logical"] = mark["bounds_px"]
        self.controls = dict(source="atspi", capture="c1", truncated=False, next_offset=None,
                             marks=[self.menu, self.item])
        self.shot = dict(capture="c1", size_px=[200, 120], control_map=self.controls)

    def test_targets_center_inside_expected_menu(self):
        self.assertEqual(strata.new_file_point(self.shot), [61, 50])

    def test_requires_current_complete_map(self):
        for change in [dict(capture="c0"), dict(truncated=True), dict(next_offset=2)]:
            with self.subTest(change=change), patch.dict(self.controls, change):
                with self.assertRaises(RuntimeError):
                    strata.new_file_point(self.shot)

    def test_refuses_ambiguous_or_covered_item(self):
        for name in ["New File", "Delete"]:
            marks = [self.menu, self.item, dict(self.item, name=name)]
            with self.subTest(name=name), patch.dict(self.controls, marks=marks):
                with self.assertRaises(RuntimeError):
                    strata.new_file_point(self.shot)

    def test_refuses_wrong_menu_or_clipped_target(self):
        for change in [dict(name="Other"), dict(bounds_px=[50, 25, 30, 40]),
                       dict(bounds_px=[20, 25, 200, 85])]:
            if "bounds_px" in change:
                change["bounds_logical"] = change["bounds_px"]
            with self.subTest(change=change), patch.dict(self.menu, change):
                with self.assertRaises(RuntimeError):
                    strata.new_file_point(self.shot)

    def test_refuses_clipped_menu_and_item_inside_capture(self):
        self.menu.update(bounds_px=[0, 25, 110, 85], bounds_logical=[0, 25, 110, 85])
        self.item.update(bounds_px=[0, 40, 92, 20], bounds_logical=[0, 40, 92, 20])
        self.assertEqual(strata.new_file_point(self.shot), [46, 50])
        for mark in [self.item, self.menu]:
            _, y, w, h = mark["bounds_px"]
            with self.subTest(role=mark["role"]), patch.dict(mark, bounds_logical=[-5, y, w + 5, h]):
                with self.assertRaises(RuntimeError):
                    strata.new_file_point(self.shot)


class WorkspaceVerification(unittest.TestCase):
    def setUp(self):
        self.demo = strata.Demo(None, None, None, None)
        self.demo.window = "w1"
        self.close = dict(status="accepted", delivered=True)
        self.result = dict(status="exited", window="w1", workspace_verified=True)

    def test_waits_for_verifier_after_close(self):
        running = dict(status="running", window="w1")
        self.demo.send = Mock(side_effect=[self.close, dict(application=running),
                                           dict(application=self.result)])
        self.demo.verify_workspace()
        self.assertEqual(self.demo.send.call_count, 3)

    def test_rejects_failed_missing_and_foreign_verification(self):
        for result in [dict(self.result, workspace_verified=False), dict(status="exited", window="w1"),
                       dict(self.result, window="w2"), dict(self.result, workspace_verified=1)]:
            with self.subTest(result=result):
                self.demo.send = Mock(side_effect=[self.close, dict(application=result)])
                with self.assertRaises(RuntimeError):
                    self.demo.verify_workspace()


if __name__ == "__main__":
    unittest.main()
