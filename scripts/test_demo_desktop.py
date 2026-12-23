#!/usr/bin/env python3
# SPDX-License-Identifier: MIT

import importlib.util
import unittest
from pathlib import Path
from unittest.mock import Mock, patch


spec = importlib.util.spec_from_file_location("desktop", Path(__file__).with_name("demo-desktop.py"))
desktop = importlib.util.module_from_spec(spec)
spec.loader.exec_module(desktop)


class DesktopTest(unittest.TestCase):
    def setUp(self):
        self.demo = desktop.Desktop(None, None, None, None)
        self.demo.refs = ("files", "browser", "settings")
        self.demo.window = "files"
        apps = [dict(window=ref, status="running", title="same") for ref in self.demo.refs]
        windows = [dict(ref=ref, app_id=name) for ref, name in zip(self.demo.refs, desktop.APPS)]
        self.scene = dict(application=apps[0], applications=apps, windows=windows[::-1],
                          focused_window="files", keyboard_owner=dict(ref="files"),
                          blocking_modal=None, structural_revision=18)

    def test_matches_windows_independently_of_title_and_stacking_order(self):
        self.assertEqual(self.demo.focused(self.scene), 18)

    def test_rejects_swapped_exited_and_replaced_windows(self):
        app = self.scene["applications"][1]
        window = self.scene["windows"][1]
        for change in [dict(window="files"), dict(status="exited")]:
            with self.subTest(change=change), patch.dict(app, change), self.assertRaises(RuntimeError):
                self.demo.focused(self.scene)
        app["window"] = window["ref"] = "replacement"
        with self.assertRaises(RuntimeError):
            self.demo.focused(self.scene)

    def test_refuses_unexpected_focus_modal_or_keyboard_owner(self):
        for change in [dict(focused_window="browser"), dict(blocking_modal="modal"),
                       dict(keyboard_owner=None), dict(keyboard_owner=dict(ref="settings"))]:
            with self.subTest(change=change), patch.dict(self.scene, change), self.assertRaises(RuntimeError):
                self.demo.focused(self.scene)

    def test_successful_rehearsal_is_not_a_refusal(self):
        self.demo.send = Mock(return_value=dict(ok=True, status="rehearsed", delivered=False))
        with self.assertRaises(RuntimeError):
            self.demo.refuse(("blocked",), ref="browser", events=[dict(key="Tab")])
        self.assertIs(self.demo.send.call_args.kwargs["dry_run"], True)


if __name__ == "__main__":
    unittest.main()
