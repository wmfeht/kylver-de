# SPDX-License-Identifier: MIT

"""Compare release Kylver and installed Hyprland under the same isolated Wayland host."""

import argparse
import json
import math
import os
from pathlib import Path
import shutil
import signal
from statistics import median
import subprocess as sp
import sys
import tempfile
import time
from contextlib import contextmanager


ROOT = Path(__file__).resolve().parents[1]
RELEASE = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve() / "release"
PROBE = RELEASE / "examples/wayland_probe"
SWAY = """xwayland disable
default_border none
output * mode 1280x720@60Hz
"""
NIRI = """layout {
    gaps 0
    default-column-width { proportion 1.0; }
}
animations { off; }
hotkey-overlay { skip-at-startup; }
prefer-no-csd
window-rule { open-fullscreen true; }
"""
HYPR = """hl.monitor({output="", mode="1280x720@60", position="auto", scale=1})
hl.config({
    general={layout="master"},
    xwayland={enabled=false},
    ecosystem={no_update_news=true, no_donation_nag=true},
    misc={disable_hyprland_logo=true, disable_splash_rendering=true},
})
"""


def environment(home):
    home.mkdir(mode=0o700)
    bus = f"unix:path={home}/no-bus"
    # No inherited display, session variables, helper programs or personal config.
    return dict(HOME=str(home), XDG_RUNTIME_DIR=str(home), PATH="/nonexistent",
                DBUS_SESSION_BUS_ADDRESS=bus, DBUS_SYSTEM_BUS_ADDRESS=bus,
                LIBSEAT_BACKEND="none", RUST_LOG="warn", LANG="C.UTF-8")


def wait_display(proc, home):
    deadline = time.monotonic() + 12
    while proc.poll() is None and time.monotonic() < deadline:
        for path in home.glob("wayland-*"):
            if path.is_socket():
                return str(path)
        time.sleep(0.002)
    raise RuntimeError(f"no Wayland socket from {proc.args[0]} (exit {proc.poll()})")


def stop(proc):
    if proc.poll() is not None:
        return
    os.killpg(proc.pid, signal.SIGTERM)
    try:
        proc.wait(timeout=3)
    except sp.TimeoutExpired:
        os.killpg(proc.pid, signal.SIGKILL)
        proc.wait()


@contextmanager
def compositor(cmd, env):
    home = Path(env["HOME"])
    log = home / "compositor.log"
    with log.open("w") as out:
        started = time.monotonic()
        proc = sp.Popen(cmd, env=env, stdout=out, stderr=sp.STDOUT, start_new_session=True)
        try:
            display = wait_display(proc, home)
            yield proc, dict(env, WAYLAND_DISPLAY=display), started
        except Exception:
            print(log.read_text(errors="replace")[-1500:], file=sys.stderr)
            raise
        finally:
            stop(proc)


@contextmanager
def host(root, device):
    # niri provides xdg_wm_base v6 for Aquamarine; Sway 1.12 advertises v5.
    sway = root / "sway.conf"
    sway.write_text(SWAY)
    niri = root / "config.kdl"
    niri.write_text(NIRI)
    env = dict(environment(root / "sway"), WLR_BACKENDS="headless",
               WLR_RENDERER="gles2", WLR_RENDER_DRM_DEVICE=device)
    with compositor([shutil.which("sway"), "--unsupported-gpu", "-c", sway], env) as outer:
        env = dict(environment(root / "niri"), WAYLAND_DISPLAY=outer[1]["WAYLAND_DISPLAY"])
        with compositor([shutil.which("niri"), "-c", niri], env) as inner:
            time.sleep(1)
            yield inner[1]["WAYLAND_DISPLAY"]


def cpu_seconds(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")


def idle_metrics(pid):
    time.sleep(1)  # Let startup animations finish.
    start = time.monotonic()
    before = cpu_seconds(pid)
    time.sleep(2)
    cpu = 100 * (cpu_seconds(pid) - before) / (time.monotonic() - start)
    fields = Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines()
    pss = next(int(line.split()[1]) for line in fields if line.startswith("Pss:"))
    return {"idle_cpu_pct": [cpu], "idle_pss_mib": [pss / 1024]}


def measure(name, home, parent):
    env = dict(environment(home), WAYLAND_DISPLAY=parent)
    if name == "Kylver":
        cmd = [RELEASE / "kylver", "--backend", "nested", "--no-shell",
               "--width", "1280", "--height", "720", "--layouts-dir", ROOT / "layouts",
               "--layout", "kylver.master"]
    else:
        config = home / "hyprland.lua"
        config.write_text(HYPR)
        env.update(AQ_DRM_DEVICES="/dev/null", HYPRLAND_NO_SD_VARS="1")
        cmd = [shutil.which("Hyprland"), "-c", config]

    with compositor(cmd, env) as (proc, client, started):
        sp.check_output([PROBE, "--ready"], env=client, timeout=15)
        ready = (time.monotonic() - started) * 1000
        metrics = idle_metrics(proc.pid)
        result = sp.check_output([PROBE], env=client, timeout=40)
        return {"ready_ms": [ready], **metrics, **json.loads(result)}


def samples_for(group, key):
    return [x for run in group for x in run[key]]


def summarize(runs):
    print(f"{'metric':<24} {'Kylver':>12} {'Hyprland':>12}")
    for key in runs["Kylver"][0]:
        samples = [samples_for(group, key) for group in runs.values()]
        print(f"{key:<24}", *(f"{median(xs):12.2f}" for xs in samples))
        if key.endswith("_us"):
            tails = [sorted(xs)[math.ceil(len(xs) * 0.95) - 1] for xs in samples]
            print(f"{key + ' p95':<24}", *(f"{x:12.2f}" for x in tails))


def options():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runs", default=4, type=int, help="pairs of fresh sessions")
    parser.add_argument("--device", default="/dev/dri/renderD128")
    parser.add_argument("--json", type=Path, help="save individual samples")
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    for command in ("sway", "niri", "Hyprland"):
        if not shutil.which(command):
            parser.error(f"missing {command}")
    return args


def main():
    args = options()
    runs = {"Kylver": [], "Hyprland": []}
    # Keep runtime paths short enough for Hyprland's instance socket names.
    with tempfile.TemporaryDirectory(prefix="b") as folder:
        root = Path(folder)
        with host(root, args.device) as parent:
            for i in range(args.runs):
                for name in (reversed(runs) if i % 2 else runs):
                    print(f"{i + 1}/{args.runs} {name}", file=sys.stderr, flush=True)
                    runs[name].append(measure(name, root / f"{name[0]}{i}", parent))
    summarize(runs)
    if args.json:
        args.json.write_text(json.dumps(runs, indent=2) + "\n")


if __name__ == "__main__":
    main()
