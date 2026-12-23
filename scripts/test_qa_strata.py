#!/usr/bin/env python3
# SPDX-License-Identifier: MIT

import contextlib
import importlib.util
import io
import json
import shlex
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch


spec = importlib.util.spec_from_file_location("qa", Path(__file__).with_name("qa-strata.py"))
qa = importlib.util.module_from_spec(spec)
spec.loader.exec_module(qa)


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.output = Path(temporary.name).resolve() / "private reports"
        self.executable = "/opt/App Files/Strata $(exit 1)"
        self.calls = []

    def fake_run(self, command, *, stdout, **kwargs):
        self.calls.append(command)
        if command[0] == "ffmpeg":
            command[-1].write_bytes(b"checkpoint video")
        elif qa.DEMO in command:
            parent = Path(command[-1].removeprefix("--output-dir="))
            directory = parent / "strata-demo-example"
            directory.mkdir(parents=True)
            for name in ("02-after.png", "01-before.png", "unrelated.png"):
                (directory / name).touch()
            ops = ("ui.screenshot", "input.perform", "ui.screenshot")
            with (directory / "trace.jsonl").open("w") as log:
                for op in ops:
                    print(json.dumps(dict(request=dict(op=op), reply=dict(ok=True, control_map={}))), file=log)
                if parent.name != "overlays":
                    print(json.dumps(dict(request=dict(op="desktop.snapshot"),
                                          reply=dict(application=dict(workspace_verified=True)))), file=log)
        return subprocess.CompletedProcess(command, 0)

    def run_qa(self, run, video=False):
        args = ["--output-dir", str(self.output), "--strata", self.executable]
        if video:
            args.append("--video")
        output = io.StringIO()
        with patch.object(qa.subprocess, "run", run), contextlib.redirect_stdout(output):
            status = qa.main(args)
        root = Path(output.getvalue().splitlines()[0])
        self.assertEqual(root.parent, self.output)
        self.assertEqual(root.stat().st_mode & 0o777, 0o700)
        summary = (root / "summary.txt").read_text()
        data = json.loads((root / "report.json").read_text())
        self.assertIn(data["rerun"], summary)
        self.assertEqual(status, 0 if data["passed"] else 1)
        for step in data["steps"]:
            self.assertTrue((root / step["log"]).is_file())
            self.assertGreaterEqual(step["seconds"], 0)
        return data

    def test_private_sessions_record_matching_actions_and_captures(self):
        result = self.run_qa(self.fake_run)
        self.assertTrue(result["passed"])
        self.assertEqual([step["name"] for step in result["steps"]], ["build", *qa.CASES])
        self.assertEqual(shlex.split(result["rerun"]), [
            "mise", "run", "qa-strata", "--", f"--strata={self.executable}", f"--output-dir={self.output}"
        ])
        self.assertEqual(self.calls[0], qa.BUILD)
        self.assertEqual(len(self.calls), 4)
        for command, step in zip(self.calls[1:], result["steps"][1:], strict=True):
            self.assertIn("--" + step["name"], command)
            self.assertNotIn("--show", command)
            self.assertEqual(step["actions"], [2])
            self.assertEqual(step["captures"], [{"line": 1, "control_map": True}, {"line": 3, "control_map": True}])
            if step["name"] != "overlays":
                self.assertEqual(step["workspace_verified_line"], 4)
            self.assertFalse(Path(step["trace"]).is_absolute())
            self.assertEqual([Path(p).name for p in step["screenshots"]], ["01-before.png", "02-after.png"])

    def test_failure_preserves_partial_evidence_and_stops(self):
        def fail(command, **kwargs):
            result = self.fake_run(command, **kwargs)
            if "--rename" in command:
                print("AssertionError: old row remains", file=kwargs["stdout"])
                result.returncode = 1
            return result

        result = self.run_qa(fail, video=True)
        self.assertFalse(result["passed"])
        self.assertEqual(len(self.calls), 3)
        failure = result["steps"][-1]
        self.assertIn("old row remains", failure["failure"])
        self.assertIn("trace", failure)

    def test_zero_exit_without_workspace_verification_fails(self):
        def unverified(command, **kwargs):
            result = self.fake_run(command, **kwargs)
            if "--create" in command:
                trace, = self.output.glob("strata-qa-*/create/*/trace.jsonl")
                trace.write_text(trace.read_text().replace('"workspace_verified": true', '"workspace_verified": false'))
            return result

        result = self.run_qa(unverified)
        self.assertFalse(result["passed"])
        self.assertIn("Missing file verification", result["steps"][-1]["failure"])

    def test_zero_exit_without_artifacts_fails(self):
        result = self.run_qa(lambda *args, **kwargs: subprocess.CompletedProcess([], 0))
        self.assertFalse(result["passed"])
        self.assertEqual(result["steps"][-1]["name"], "overlays")

    def test_video_uses_only_ordered_checkpoints(self):
        result = self.run_qa(self.fake_run, video=True)
        self.assertTrue(result["passed"])
        self.assertIn("--video", shlex.split(result["rerun"]))
        video = self.calls[-1]
        self.assertEqual(video[0], "ffmpeg")
        self.assertEqual(video[-1].name, result["steps"][-1]["video"])
        frames = [value for value in video if isinstance(value, Path) and value.suffix == ".png"]
        self.assertEqual([path.name for path in frames], ["01-before.png", "02-after.png"] * 3)
        self.assertEqual([path.parent.parent.name for path in frames[::2]], list(qa.CASES))

    def test_missing_ffmpeg_is_a_failure(self):
        def missing(command, **kwargs):
            if command[0] == "ffmpeg":
                raise FileNotFoundError("missing ffmpeg")
            return self.fake_run(command, **kwargs)

        result = self.run_qa(missing, video=True)
        self.assertFalse(result["passed"])
        self.assertIn("missing ffmpeg", result["steps"][-1]["failure"])


if __name__ == "__main__":
    unittest.main()
