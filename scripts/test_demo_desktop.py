#!/usr/bin/env python3
# SPDX-License-Identifier: MIT

import importlib.util
import unittest
from pathlib import Path
from unittest.mock import Mock, call, patch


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

    def settings(self, *marks, destination_frame=23):
        self.demo.window = "settings"
        self.scene.update(focused_window="settings", keyboard_owner=dict(ref="settings"))
        controls = dict(source="atspi", capture="c5", truncated=False, next_offset=None, marks=marks)
        shot = dict(capture="c5", frame_id=22, control_map=controls)
        self.demo.capture = Mock(side_effect=[shot, dict(capture="c6", frame_id=destination_frame)])
        self.demo.find = Mock(return_value=True)
        self.demo.send = Mock(side_effect=[self.scene, dict(status="accepted", delivered=True), self.scene])

    def test_navigates_using_current_settings_mark_and_verifies_new_page(self):
        self.settings(dict(role="button", name="Bar", mark=14))
        self.demo.open_bar_settings()
        self.assertEqual(self.demo.find.call_args_list, [
            call("label", "Appearance"), call("label", "Bar"), call("label", "Edge position")
        ])
        wait = call("ui.wait", until={"surface": "settings", "stable_ms": 150}, timeout_ms=5000)
        click = call("input.perform", request_id="click-0", capture="c5", expect_focus="settings",
                     expected_revision=18, events=[{"click": True}], mark=14)
        self.assertEqual(self.demo.send.call_args_list, [wait, click, wait])
        before, after = self.demo.capture.call_args_list
        self.assertEqual(before.args, ("05-settings.png",))
        self.assertEqual(after.args, ("06-bar.png",))
        self.assertEqual(before.kwargs, after.kwargs)

    def test_settings_navigation_rejects_ambiguous_button_before_clicking(self):
        self.settings(*(dict(role="button", name="Bar", mark=i) for i in (12, 14)))
        with self.assertRaisesRegex(RuntimeError, "Expected one button named Bar"):
            self.demo.open_bar_settings()
        self.demo.send.assert_called_once()

    def test_updated_labels_with_a_stale_frame_fail_navigation(self):
        self.settings(dict(role="button", name="Bar", mark=14), destination_frame=22)
        with self.assertRaisesRegex(RuntimeError, "new frame"):
            self.demo.open_bar_settings()

    def test_bar_heading_alone_does_not_prove_navigation(self):
        self.settings(dict(role="button", name="Bar", mark=14))
        self.demo.find.side_effect = [True, True, False]
        with (patch.object(desktop.time, "monotonic", side_effect=[0, 0, 1, 1, 8]),
              patch.object(desktop.time, "sleep"), self.assertRaisesRegex(TimeoutError, "Edge position")):
            self.demo.open_bar_settings()
        self.demo.capture.assert_called_once()

    def test_settings_navigation_requires_focused_settings(self):
        self.settings()
        self.scene["focused_window"] = "files"
        with self.assertRaisesRegex(RuntimeError, "Expected keyboard focus"):
            self.demo.open_bar_settings()
        self.demo.capture.assert_not_called()

    def test_checkpoint_numbers_follow_capture_order(self):
        with patch.object(desktop.strata.Demo, "capture") as save:
            for name in ["01-original.png", "02-editor.png", "03-renamed.png", "04-preview.png", "03-form.png"]:
                self.demo.capture(name)
        self.assertEqual([c.args[0] for c in save.call_args_list],
                         ["01-original.png", "02-editor.png", "03-renamed.png", "04-preview.png", "05-form.png"])

    def test_file_workflows_verify_the_restored_name_and_filesystem(self):
        for op, name in [("rename", "Brief.txt"), ("create", "Report.txt")]:
            with self.subTest(op=op):
                steps = Mock()
                self.demo.send = Mock(return_value=self.scene)
                for method in [op, "visit_companions", "dismiss_preview", "wait", "capture", "verify_workspace"]:
                    setattr(self.demo, method, getattr(steps, method))
                getattr(steps, op).return_value = "files-capture"
                self.demo.run_files(op)
                preview = [call.dismiss_preview()] if op == "rename" else []
                self.assertEqual(steps.mock_calls, [
                    getattr(call, op)(), call.visit_companions("files-capture"), *preview,
                    call.wait("Projects", "list item", name),
                    call.capture("07-restored.png", annotate=desktop.strata.RAW_OVERLAY),
                    call.verify_workspace(),
                ])

    def test_refuses_to_close_strata_if_keyboard_ownership_changed(self):
        changed = dict(self.scene, keyboard_owner=dict(ref="browser"))
        self.demo.send = Mock(side_effect=[self.scene, changed])
        self.demo.create = Mock(return_value="files-capture")
        self.demo.visit_companions = Mock()
        self.demo.wait = Mock()
        self.demo.capture = Mock()
        self.demo.verify_workspace = Mock()
        with self.assertRaisesRegex(RuntimeError, "Expected keyboard focus"):
            self.demo.run_files("create")
        self.demo.verify_workspace.assert_not_called()

    def test_successful_rehearsal_is_not_a_refusal(self):
        self.demo.send = Mock(return_value=dict(ok=True, status="rehearsed", delivered=False))
        with self.assertRaises(RuntimeError):
            self.demo.refuse(("blocked",), ref="browser", events=[dict(key="Tab")])
        self.assertIs(self.demo.send.call_args.kwargs["dry_run"], True)


if __name__ == "__main__":
    unittest.main()
