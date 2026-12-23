#!/usr/bin/env python3
# SPDX-License-Identifier: MIT

import argparse
import json
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path


DEMO = Path(__file__).resolve().with_name("demo-strata.py")
DESKTOP = DEMO.with_name("demo-desktop.py")
CASES = ("overlays", "rename", "create")
BUILD = ["cargo", "build", "--workspace", "--all-features",
         "--bin", "kylver-test-host", "--bin", "kylver-dev-driver"]


def video_command(root, steps):
    frames = [root / image for step in steps for image in step.get("screenshots", [])]
    command = ["ffmpeg", "-nostdin", "-n", "-loglevel", "error", "-xerror"]
    filters = []
    for index, frame in enumerate(frames):
        command.extend(["-f", "image2", "-pattern_type", "none", "-loop", "1",
                        "-framerate", "12", "-t", "2", "-i", frame])
        filters.append(f"[{index}:v]scale=1920:1080:force_original_aspect_ratio=decrease:"
                       f"force_divisible_by=2,pad=1920:1080:(ow-iw)/2:(oh-ih)/2,setsar=1[v{index}]")
    streams = "".join(f"[v{i}]" for i in range(len(frames)))
    filters.append(f"{streams}concat=n={len(frames)}:v=1:a=0")
    return command + ["-filter_complex", ";".join(filters), "-c:v", "libx264", "-pix_fmt",
                      "yuv420p", "-movflags", "+faststart", root / "checkpoints.mp4"]


def index_case(root, step, record):
    folder = root / step["name"]
    prefix = "desktop-demo-*" if step["name"] == "desktop" else "strata-demo-*"
    images = sorted(folder.glob(f"{prefix}/[0-9][0-9]-*.png"))
    step["screenshots"] = [str(path.relative_to(root)) for path in images]
    traces = list(folder.glob(f"{prefix}/trace.jsonl"))
    if len(traces) != 1:
        raise ValueError("Expected one private session trace")
    trace = traces[0]
    step["trace"] = str(trace.relative_to(root))
    step["actions"] = []
    step["refusals"] = []
    step["captures"] = []
    if record:
        recording = trace.with_name("session.mp4")
        if recording.is_file() and recording.stat().st_size:
            step["recording"] = str(recording.relative_to(root))
    with trace.open() as source:
        for line, raw in enumerate(source, 1):
            event = json.loads(raw)
            op = event["request"]["op"]
            reply = event["reply"]
            if op in ("input.perform", "window.manage"):
                step["actions"].append(line)
                if not reply["ok"]:
                    step["refusals"].append(dict(line=line, code=reply["error"]["code"]))
            if op == "ui.screenshot" and reply["ok"]:
                step["captures"].append(dict(line=line, control_map="control_map" in reply))
            if op == "desktop.snapshot" and reply.get("application", {}).get("workspace_verified") is True:
                step["workspace_verified_line"] = line
    if record and "recording" not in step:
        raise ValueError("Missing or empty session recording")
    if step["name"] in ("rename", "create") and "workspace_verified_line" not in step:
        raise ValueError("Missing file verification")
    if step["name"] == "desktop":
        codes = {refusal["code"] for refusal in step["refusals"]}
        if len(images) != 5 or not {"blocked", "stale_target", "stale_capture"} <= codes:
            raise ValueError("Incomplete desktop screenshots or refusal evidence")
    if len(images) < 2 or len(images) != len(step["captures"]) or not step["actions"]:
        raise ValueError("Incomplete screenshots or action trace")


def execute(command, log, timeout):
    try:
        result = subprocess.run(command, stdin=subprocess.DEVNULL, stdout=log,
                                stderr=subprocess.STDOUT, timeout=timeout)
    except (OSError, subprocess.TimeoutExpired) as error:
        return str(error)
    if result.returncode:
        log.flush()
        lines = Path(log.name).read_text(errors="replace").splitlines()
        detail = lines[-1] if lines else "No output"
        return f"Exit {result.returncode} · {detail}"


def run_step(root, steps, name, command, timeout):
    started = time.monotonic()
    step = dict(name=name, log=f"{name}.log")
    steps.append(step)
    with (root / step["log"]).open("x") as log:
        failure = execute(command, log, timeout)
        try:
            if name in CASES or name == "desktop":
                index_case(root, step, "--record" in command)
            if name == "video" and not failure:
                if not (root / "checkpoints.mp4").stat().st_size:
                    raise ValueError("Empty checkpoint reel")
                step["video"] = "checkpoints.mp4"
        except (OSError, ValueError, KeyError, TypeError) as error:
            failure = failure or str(error)
        if failure:
            step["failure"] = failure
            print(failure, file=log)
    step["seconds"] = round(time.monotonic() - started, 3)
    step["passed"] = failure is None
    return step["passed"]


def run(root, steps, strata, options):
    build = BUILD + ["--bin", "kylver-settings"] if options.desktop else BUILD
    if not run_step(root, steps, "build", build, 900):
        return False
    cases = {case: [DEMO, f"--{case}"] for case in CASES}
    if options.desktop:
        cases["desktop"] = [DESKTOP]
    for case, script in cases.items():
        if options.record:
            script.append("--record")
        command = [sys.executable, "-I", "-B", *script, f"--strata={strata}",
                   f"--output-dir={root / case}"]
        if not run_step(root, steps, case, command, 120):
            return False
    return not options.video or run_step(root, steps, "video", video_command(root, steps), 180)


def report(root, steps, passed, rerun):
    result = dict(passed=passed, steps=steps, rerun=shlex.join(rerun))
    (root / "report.json").write_text(json.dumps(result, indent=2) + "\n")
    lines = ["Strata QA passed" if passed else "Strata QA failed"]
    for step in steps:
        status = "PASS" if step["passed"] else "FAIL"
        lines.append(f"{status}  {step['name']}  {step['seconds']} s  {step['log']}")
        if "failure" in step:
            lines.append(f"  {step['failure']}")
        if "trace" in step:
            lines.append(f"  {step['trace']}")
            lines.append(f"  Action trace lines {step['actions']}")
            for refusal in step["refusals"]:
                lines.append(f"  Refused at trace line {refusal['line']} with {refusal['code']}")
            for image, capture in zip(step["screenshots"], step["captures"]):
                marks = " with control map" if capture["control_map"] else ""
                lines.append(f"  {image} at trace line {capture['line']}{marks}")
            if "workspace_verified_line" in step:
                lines.append(f"  Files verified at trace line {step['workspace_verified_line']}")
        if "recording" in step:
            lines.append(f"  {step['recording']}  Continuous focused window recording")
        if "video" in step:
            lines.append("  checkpoints.mp4  Two seconds per saved screenshot")
    lines.extend(["", "Rerun in fresh private sessions", result["rerun"]])
    summary = "\n".join(lines)
    (root / "summary.txt").write_text(summary + "\n")
    print(summary)


def main(argv=None):
    parser = argparse.ArgumentParser(description="Run Strata QA in fresh private sessions.")
    parser.add_argument("--record", action="store_true", help="Save continuous focused window video as session.mp4")
    parser.add_argument("--strata", default="strata", help="Strata executable name or path")
    parser.add_argument("--output-dir", type=Path, default=Path(os.getenv("CARGO_TARGET_DIR", "target")))
    parser.add_argument("--desktop", action="store_true", help="Also check focus across Strata, Firefox and Settings")
    parser.add_argument("--video", action="store_true", help="Use FFmpeg to show two seconds per screenshot")
    options = parser.parse_args(argv)
    options.output_dir.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix="strata-qa-", dir=options.output_dir)).resolve()
    print(root, flush=True)
    strata = shutil.which(options.strata)
    executable = Path(strata).resolve() if strata else options.strata
    rerun = ["mise", "run", "qa-strata", "--", f"--strata={executable}", f"--output-dir={root.parent}"]
    if options.desktop:
        rerun.append("--desktop")
    if options.record:
        rerun.append("--record")
    if options.video:
        rerun.append("--video")
    steps = []
    passed = run(root, steps, executable, options)
    report(root, steps, passed, rerun)
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
