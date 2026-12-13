#!/usr/bin/env python3
"""Build/install `kylver-de` onto a `strata-qemu-testing` Arch Linux VM and boot it.

Uses the Arch Linux golden image and QEMU/overlay/SSH helpers from
``~/dev/strata-qemu-testing`` (never modifying the golden image):

1. Builds ``kylver-de`` as an Arch Linux ``.pkg.tar.*`` package and local pacman
   repo (``kylver-local.db.tar.gz``) via native ``xtask pkg-arch`` or the
   containerized ``packaging/arch/build-arch-pkg.sh`` builder.
2. Creates a throwaway CoW qcow2 overlay on top of ``strata-qemu-testing``'s
   read-only ``arch`` golden image.
3. Boots the overlay headless, uploads the local repo and provisioning scripts,
   installs ``kylver-de`` + Vulkan/Wayland desktop runtime packages, creates
   the login user (default: ``test`` / ``password``), configures ``greetd`` +
   ``agreety`` on VT1 to launch ``kylver --session`` at login, verifies the
   installation with ``smoke-test-guest.sh``, and shuts down cleanly.
4. Boots the provisioned overlay into an interactive graphical QEMU window at
   the login prompt (or runs ``--verify-login`` headless via QMP ``send-key``).
"""

from __future__ import annotations

import argparse
import logging
import os
import re
import shlex
import shutil
import subprocess
import sys
import time
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

log = logging.getLogger("kylver-arch-vm")

SCRIPT_DIR = Path(__file__).resolve().parent
ARCH_PACKAGING_DIR = SCRIPT_DIR.parent
REPO_ROOT = ARCH_PACKAGING_DIR.parent.parent

DEFAULT_STRATA_QEMU_DIR = Path.home() / "dev" / "strata-qemu-testing"
DEFAULT_REPO_NAME = "kylver-local"
DEFAULT_USER = "test"
DEFAULT_PASSWORD = "password"
DEFAULT_GPU_MODE = "virgl"
GUEST_STAGE_DIR = "/tmp/kylver-stage"
GUEST_SESSION_WRAPPER = "/usr/local/bin/kylver-qemu-session"
GUEST_GPU_MARKER = "/etc/kylver-qemu-gpu"

PROVISION_TIMEOUT_S = 600
SMOKE_TIMEOUT_S = 120
LOGIN_READY_TIMEOUT_S = 90
SESSION_READY_TIMEOUT_S = 90
SETTLE_S = 0.4

# Runtime + build dependencies from packaging/arch/PKGBUILD used to decide
# whether native `makepkg` can run without installing host packages.
NATIVE_MAKEPKG_DEPS = (
    "glibc",
    "gcc-libs",
    "mesa",
    "libdrm",
    "vulkan-icd-loader",
    "wayland",
    "libinput",
    "libxkbcommon",
    "seatd",
    "systemd-libs",
    "systemd",
    "pam",
    "pipewire",
    "wireplumber",
    "xdg-desktop-portal",
    "xorg-xwayland",
    "wl-clipboard",
    "polkit",
    "dbus",
    "rust",
    "cargo",
    "clang",
    "pkgconf",
    "wayland-protocols",
    "vulkan-headers",
)

POSIX_USER_RE = re.compile(r"^[a-z_][a-z0-9_-]*$")
REPO_NAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")


class LaunchError(RuntimeError):
    """Fail-closed launcher error."""


@dataclass(frozen=True)
class RepoArtifacts:
    """Built Arch Linux package and local pacman repository database."""

    repo_dir: Path
    repo_name: str
    package: Path
    db_files: tuple[Path, ...]


@dataclass(frozen=True)
class StrataModules:
    """Imported modules from ``~/dev/strata-qemu-testing``."""

    root: Path
    artifacts: Any
    cli: Any
    config: Any
    guest: Any
    image_build: Any
    overlay: Any
    ports: Any
    qemu: Any
    run_test: Any
    ssh: Any


def default_strata_qemu_dir() -> Path:
    raw = os.environ.get("STRATA_QEMU_DIR")
    if raw:
        return Path(raw).expanduser().resolve()
    return DEFAULT_STRATA_QEMU_DIR


def default_repo_dir(repo_root: Path = REPO_ROOT) -> Path:
    cargo_target = os.environ.get("CARGO_TARGET_DIR")
    if cargo_target:
        return Path(cargo_target).expanduser().resolve() / "arch-pkg"
    return repo_root / "target" / "arch-pkg"


def load_strata_modules(strata_dir: Path) -> StrataModules:
    """Import ``strataqemu`` directly from the ``strata-qemu-testing`` checkout."""
    resolved = strata_dir.expanduser().resolve()
    pkg_dir = resolved / "strataqemu"
    if not pkg_dir.is_dir():
        raise LaunchError(
            f"strata-qemu-testing not found at {resolved} "
            "(missing strataqemu/ package; pass --strata-qemu-dir or set STRATA_QEMU_DIR)"
        )
    if str(resolved) not in sys.path:
        sys.path.insert(0, str(resolved))
    from strataqemu import (  # type: ignore[import-not-found]
        artifacts,
        cli,
        config,
        guest,
        image_build,
        overlay,
        ports,
        qemu,
        run_test,
        ssh,
    )

    return StrataModules(
        root=resolved,
        artifacts=artifacts,
        cli=cli,
        config=config,
        guest=guest,
        image_build=image_build,
        overlay=overlay,
        ports=ports,
        qemu=qemu,
        run_test=run_test,
        ssh=ssh,
    )


def validate_inputs(
    *,
    user: str,
    password: str,
    repo_name: str,
    build_mode: str,
    gpu_mode: str,
    display: str,
) -> None:
    if not POSIX_USER_RE.fullmatch(user):
        raise LaunchError(
            f"invalid --user {user!r} (must match POSIX username [a-z_][a-z0-9_-]*)"
        )
    if "\n" in password or "\r" in password or not password:
        raise LaunchError("invalid --password (must be non-empty without newlines)")
    if not REPO_NAME_RE.fullmatch(repo_name):
        raise LaunchError(
            f"invalid --repo-name {repo_name!r} (must match [A-Za-z0-9][A-Za-z0-9._-]*)"
        )
    if build_mode not in ("auto", "native", "container", "skip"):
        raise LaunchError(f"invalid --build-mode {build_mode!r}")
    if gpu_mode not in ("virgl", "venus", "swrast"):
        raise LaunchError(f"invalid --gpu {gpu_mode!r}")
    if display not in ("auto", "gtk", "sdl"):
        raise LaunchError(f"invalid --display {display!r}")


def can_build_natively(
    *,
    which: Callable[[str], str | None] = shutil.which,
    run: Callable[..., subprocess.CompletedProcess] = subprocess.run,
) -> bool:
    """True when host has makepkg, repo-add, pacman, and all PKGBUILD deps."""
    for tool in ("makepkg", "repo-add", "pacman", "cargo"):
        if which(tool) is None:
            return False
    try:
        proc = run(
            ["pacman", "-T", *NATIVE_MAKEPKG_DEPS],
            check=False,
            capture_output=True,
            text=True,
            timeout=15,
        )
    except (OSError, subprocess.TimeoutExpired):
        return False
    return proc.returncode == 0


def detect_container_engine(
    *,
    which: Callable[[str], str | None] = shutil.which,
    run: Callable[..., subprocess.CompletedProcess] = subprocess.run,
) -> str | None:
    for engine in ("docker", "podman"):
        if which(engine) is None:
            continue
        try:
            proc = run(
                [engine, "info"],
                check=False,
                capture_output=True,
                text=True,
                timeout=10,
            )
            if proc.returncode == 0:
                return engine
        except (OSError, subprocess.TimeoutExpired):
            continue
    return None


def resolve_build_mode(
    requested: str,
    *,
    native_ok: Callable[[], bool] = can_build_natively,
    container_engine: Callable[[], str | None] = detect_container_engine,
) -> tuple[str, str | None]:
    """Return ``(effective_mode, container_engine)``."""
    if requested == "skip":
        return ("skip", None)
    if requested == "native":
        return ("native", None)
    if requested == "container":
        engine = container_engine()
        return ("container", engine)
    if native_ok():
        return ("native", None)
    engine = container_engine()
    if engine is not None:
        return ("container", engine)
    raise LaunchError(
        "cannot auto-select Arch package builder: host lacks PKGBUILD "
        "makedepends (install missing packages reported by `pacman -T`) and "
        "neither docker nor podman daemon is reachable; pass --build-mode or --skip-build"
    )


def build_package_command(
    *,
    effective_mode: str,
    repo_dir: Path,
    repo_name: str,
    source_mode: str,
    nocheck: bool,
    container_engine: str | None = None,
    repo_root: Path = REPO_ROOT,
) -> tuple[list[str], dict[str, str]]:
    """Build command + extra env vars to produce ``kylver-de`` + local pacman DB."""
    if effective_mode == "native":
        cmd = [
            "cargo",
            "run",
            "--manifest-path",
            str(repo_root / "Cargo.toml"),
            "-p",
            "xtask",
            "--",
            "pkg-arch",
            "--makepkg",
            "--out-dir",
            str(repo_dir),
            "--source-mode",
            source_mode,
            "--repo-name",
            repo_name,
        ]
        if nocheck:
            cmd.append("--nocheck")
        env = {}
        if not os.environ.get("CARGO_TARGET_DIR"):
            env["CARGO_TARGET_DIR"] = str(repo_root / "target")
        return cmd, env

    if effective_mode == "container":
        cmd = [
            str(repo_root / "packaging" / "arch" / "build-arch-pkg.sh"),
            "--out-dir",
            str(repo_dir),
            "--source-mode",
            source_mode,
            "--repo-name",
            repo_name,
        ]
        if container_engine:
            cmd.extend(["--engine", container_engine])
        if nocheck:
            cmd.append("--nocheck")
        return cmd, {}

    raise LaunchError(f"unexpected build mode {effective_mode!r}")


def discover_repo_artifacts(repo_dir: Path, repo_name: str) -> RepoArtifacts:
    """Locate the built ``kylver-de`` package archive and pacman DB files."""
    if not repo_dir.is_dir():
        raise LaunchError(f"Arch package repository directory not found: {repo_dir}")

    pkgs = sorted(
        (
            p
            for p in repo_dir.glob("kylver-de-*.pkg.tar.*")
            if p.is_file()
            and not p.name.endswith(".sig")
            and not p.name.startswith("kylver-de-debug-")
        ),
        key=lambda p: p.stat().st_mtime,
    )
    if not pkgs:
        raise LaunchError(
            f"no kylver-de-*.pkg.tar.* archive found in {repo_dir}; "
            "run without --skip-build to build it first"
        )
    package = pkgs[-1]

    db_gz = repo_dir / f"{repo_name}.db.tar.gz"
    db_link = repo_dir / f"{repo_name}.db"
    if not db_gz.is_file() and not db_link.is_file():
        raise LaunchError(
            f"pacman repo database {repo_name}.db.tar.gz not found in {repo_dir}"
        )

    db_files: list[Path] = []
    for name in (
        f"{repo_name}.db.tar.gz",
        f"{repo_name}.db",
        f"{repo_name}.files.tar.gz",
        f"{repo_name}.files",
    ):
        cand = repo_dir / name
        if cand.is_file() and not cand.is_symlink():
            db_files.append(cand)
    if not db_files:
        # Handle symlinks pointing to real archives if db.tar.gz had another suffix.
        for cand in sorted(repo_dir.glob(f"{repo_name}.db*")):
            if cand.is_file():
                db_files.append(cand.resolve())
    # Deduplicate preserving order
    unique_db = tuple(dict.fromkeys(db_files))
    return RepoArtifacts(
        repo_dir=repo_dir,
        repo_name=repo_name,
        package=package,
        db_files=unique_db,
    )


def render_greetd_config(*, user: str, autologin: bool) -> str:
    """Render ``/etc/greetd/config.toml`` launching Kylver at login."""
    lines = [
        "[terminal]",
        "vt = 1",
        "",
    ]
    if autologin:
        lines.extend(
            [
                "[initial_session]",
                f'command = "{GUEST_SESSION_WRAPPER}"',
                f'user = "{user}"',
                "",
            ]
        )
    lines.extend(
        [
            "[default_session]",
            f'command = "agreety --cmd {GUEST_SESSION_WRAPPER}"',
            'user = "greeter"',
            "",
        ]
    )
    return "\n".join(lines)


def render_session_wrapper(*, gpu_mode: str) -> str:
    """Render ``/usr/local/bin/kylver-qemu-session`` invoked by greetd."""
    return f"""#!/usr/bin/env bash
set -euo pipefail

export XDG_SESSION_TYPE=wayland
export XDG_CURRENT_DESKTOP=kylver
export XDG_SESSION_DESKTOP=kylver

gpu_mode={shlex.quote(gpu_mode)}
if [[ -f {shlex.quote(GUEST_GPU_MARKER)} ]]; then
  gpu_mode="$(cat {shlex.quote(GUEST_GPU_MARKER)} 2>/dev/null || printf '%s' "$gpu_mode")"
fi

if [[ "$gpu_mode" == "swrast" && -z "${{VK_DRIVER_FILES:-}}" ]]; then
  for _kylver_icd in /usr/share/vulkan/icd.d/lvp_icd.*.json; do
    if [[ -f "$_kylver_icd" ]]; then
      export VK_DRIVER_FILES="$_kylver_icd"
      break
    fi
  done
  unset _kylver_icd
fi

exec /usr/bin/kylver --session "$@"
"""


def render_guest_setup_script(
    *,
    user: str,
    password: str,
    repo_name: str,
    autologin: bool,
    gpu_mode: str,
) -> str:
    """Render the guest root provisioning script executed over SSH."""
    greetd_cfg = render_greetd_config(user=user, autologin=autologin)
    wrapper = render_session_wrapper(gpu_mode=gpu_mode)
    user_q = shlex.quote(user)
    pass_q = shlex.quote(password)
    repo_name_q = shlex.quote(repo_name)
    stage_q = shlex.quote(GUEST_STAGE_DIR)
    gpu_q = shlex.quote(gpu_mode)

    return f"""#!/usr/bin/env bash
set -euo pipefail

STAGE_DIR={stage_q}
REPO_DIR="${{STAGE_DIR}}/repo"
REPO_NAME={repo_name_q}
USER_NAME={user_q}
USER_PASS={pass_q}
GPU_MODE={gpu_q}

# Ensure standard pacman .db / .files symlinks exist alongside the uploaded archives.
if [[ -f "${{REPO_DIR}}/${{REPO_NAME}}.db.tar.gz" && ! -e "${{REPO_DIR}}/${{REPO_NAME}}.db" ]]; then
  ln -sf "${{REPO_NAME}}.db.tar.gz" "${{REPO_DIR}}/${{REPO_NAME}}.db"
fi
if [[ -f "${{REPO_DIR}}/${{REPO_NAME}}.files.tar.gz" && ! -e "${{REPO_DIR}}/${{REPO_NAME}}.files" ]]; then
  ln -sf "${{REPO_NAME}}.files.tar.gz" "${{REPO_DIR}}/${{REPO_NAME}}.files"
fi

# Stop the golden image's autologin Hyprland session before upgrading & reconfiguring VT1.
systemctl stop greetd.service 2>/dev/null || true

# Run the repository's idempotent Arch QEMU provisioning script.
chmod +x "${{STAGE_DIR}}/kylver-qemu-provision.sh" "${{STAGE_DIR}}/smoke-test-guest.sh"
"${{STAGE_DIR}}/kylver-qemu-provision.sh" \\
  --repo-dir "${{REPO_DIR}}" \\
  --repo-name "${{REPO_NAME}}" \\
  --user "${{USER_NAME}}" \\
  --password "${{USER_PASS}}" \\
  --no-autologin

# Authorize the strata-qemu-testing SSH key for the configured login user as well.
USER_HOME="$(getent passwd "${{USER_NAME}}" | cut -d: -f6)"
USER_GROUP="$(id -gn "${{USER_NAME}}")"
if [[ -f /home/tester/.ssh/authorized_keys ]]; then
  install -d -m 0700 -o "${{USER_NAME}}" -g "${{USER_GROUP}}" "${{USER_HOME}}/.ssh"
  install -m 0600 -o "${{USER_NAME}}" -g "${{USER_GROUP}}" \\
    /home/tester/.ssh/authorized_keys "${{USER_HOME}}/.ssh/authorized_keys"
fi

# Ensure greeter user exists for greetd + agreety.
if ! id -u greeter >/dev/null 2>&1; then
  useradd -r -M -s /usr/bin/nologin -G video greeter
fi

# Record GPU mode and install optional systemd --user Vulkan drop-in for swrast.
printf '%s\\n' "${{GPU_MODE}}" > {shlex.quote(GUEST_GPU_MARKER)}
chmod 0644 {shlex.quote(GUEST_GPU_MARKER)}
DROPIN_DIR="/etc/systemd/user/kylver.service.d"
if [[ "${{GPU_MODE}}" == "swrast" ]]; then
  LVP_ICD=""
  for cand in /usr/share/vulkan/icd.d/lvp_icd.*.json; do
    if [[ -f "${{cand}}" ]]; then
      LVP_ICD="${{cand}}"
      break
    fi
  done
  if [[ -n "${{LVP_ICD}}" ]]; then
    mkdir -p "${{DROPIN_DIR}}"
    printf '[Service]\\nEnvironment=VK_DRIVER_FILES=%s\\n' "${{LVP_ICD}}" > "${{DROPIN_DIR}}/10-qemu-gpu.conf"
    chmod 0644 "${{DROPIN_DIR}}/10-qemu-gpu.conf"
  fi
else
  rm -f "${{DROPIN_DIR}}/10-qemu-gpu.conf"
  rmdir "${{DROPIN_DIR}}" 2>/dev/null || true
fi

# Install Kylver session wrapper invoked by greetd at login.
cat > {shlex.quote(GUEST_SESSION_WRAPPER)} <<'KYLVER_SESSION_WRAPPER_EOF'
{wrapper}KYLVER_SESSION_WRAPPER_EOF
chmod 0755 {shlex.quote(GUEST_SESSION_WRAPPER)}

# Configure greetd on VT1 (interactive agreety login by default, or initial_session autologin).
mkdir -p /etc/greetd
cat > /etc/greetd/config.toml <<'KYLVER_GREETD_EOF'
{greetd_cfg}KYLVER_GREETD_EOF
chmod 0644 /etc/greetd/config.toml

# Add login hint to /etc/issue so credentials are visible right above agreety's prompt.
cat > /etc/issue <<KYLVER_ISSUE_EOF
Arch Linux \\r (\\l) — Kylver DE (login: ${{USER_NAME}} / ${{USER_PASS}})

KYLVER_ISSUE_EOF
chmod 0644 /etc/issue

# Ensure greetd owns VT1 cleanly on next boot (no getty@tty1 race).
systemctl disable --now getty@tty1.service 2>/dev/null || true
systemctl mask getty@tty1.service 2>/dev/null || true
systemctl set-default graphical.target
systemctl enable greetd.service
systemctl enable seatd.service
systemctl enable sshd.service

# Copy smoke-test-guest.sh into a persistent location for post-boot verification.
install -m 0755 "${{STAGE_DIR}}/smoke-test-guest.sh" /usr/local/bin/kylver-smoke-test-guest
"""


def customize_qemu_argv(
    argv: list[str],
    *,
    gpu_mode: str,
    graphical: bool,
    graphical_ui: str,
    memory_mib: int,
) -> list[str]:
    """Adjust ``strataqemu.qemu.build_qemu_argv`` output for ``venus`` / ``swrast``."""
    out = list(argv)
    if gpu_mode == "virgl":
        return out

    if gpu_mode == "swrast":
        for i, tok in enumerate(out):
            if tok == "virtio-vga-gl":
                out[i] = "virtio-vga"
            elif tok == "virtio-gpu-gl-pci":
                out[i] = "virtio-gpu-pci"
            elif graphical and tok == f"{graphical_ui},gl=on":
                out[i] = graphical_ui
            elif not graphical and tok == "egl-headless,gl=on":
                out[i] = "none"
        return out

    if gpu_mode == "venus":
        # VirtIO-GPU Venus requires shared memory-backend-memfd + blob + hostmem.
        for i, tok in enumerate(out):
            if tok == "-machine" and i + 1 < len(out):
                if "memory-backend=" not in out[i + 1]:
                    out[i + 1] = f"{out[i + 1]},memory-backend=mem0"
            elif tok == "virtio-vga-gl":
                out[i] = "virtio-vga-gl,venus=on,blob=on,hostmem=2G"
            elif tok == "virtio-gpu-gl-pci":
                out[i] = "virtio-gpu-gl-pci,venus=on,blob=on,hostmem=2G"
        out.extend(
            [
                "-object",
                f"memory-backend-memfd,id=mem0,size={memory_mib}M,share=on",
            ]
        )
        return out

    raise LaunchError(f"unsupported gpu_mode {gpu_mode!r}")


def _append_log(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as fh:
        fh.write(text)
        if not text.endswith("\n"):
            fh.write("\n")


def _ssh_run(
    machine: Any,
    command: str,
    *,
    timeout: float = 120.0,
    check: bool = True,
    user: str | None = None,
) -> subprocess.CompletedProcess[str]:
    if user is None:
        argv = machine.ssh(command)
    else:
        from strataqemu.ssh import ssh_command  # type: ignore[import-not-found]

        argv = ssh_command(
            port=machine.ssh_port,
            identity=machine.identity,
            user=user,
            remote_command=command,
        )
    log.debug("ssh(%s): %s", user or machine.user, command)
    proc = subprocess.run(
        argv,
        check=False,
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    _append_log(
        machine.artifacts.root / "ssh.log",
        f"$ [{user or machine.user}] {command}\n[exit {proc.returncode}]\n"
        f"{proc.stdout}{proc.stderr}",
    )
    if check and proc.returncode != 0:
        raise LaunchError(
            f"SSH command failed (exit {proc.returncode}): {command}\n"
            f"{proc.stdout}{proc.stderr}"
        )
    return proc


def _scp_upload(
    strata: StrataModules,
    machine: Any,
    source: Path,
    dest: str,
) -> None:
    argv = strata.ssh.scp_command(
        port=machine.ssh_port,
        identity=machine.identity,
        source=str(source),
        destination=dest,
        user=machine.user,
    )
    log.debug("scp: %s -> %s", source, dest)
    proc = subprocess.run(
        argv,
        check=False,
        capture_output=True,
        text=True,
        timeout=120,
    )
    _append_log(
        machine.artifacts.root / "ssh.log",
        f"$ scp {source} -> {dest}\n[exit {proc.returncode}]\n"
        f"{proc.stdout}{proc.stderr}",
    )
    if proc.returncode != 0:
        raise LaunchError(
            f"scp upload failed ({source} -> {dest}): {proc.stderr or proc.stdout}"
        )


def _spawn_vm(
    strata: StrataModules,
    *,
    guest: Any,
    overlay: Path,
    run_dir: Path,
    identity: Path,
    graphical: bool,
    graphical_ui: str,
    gpu_mode: str,
    inherit_stdio: bool = False,
) -> Any:
    arts = strata.artifacts.RunArtifacts(run_dir)

    def attempt() -> Any:
        ssh_port = strata.ports.allocate_ssh_port()
        vnc_port: int | None = None if graphical else strata.ports.allocate_vnc_port()
        arts.ssh_port_file.write_text(f"{ssh_port}\n", encoding="utf-8")
        argv = strata.qemu.build_qemu_argv(
            overlay=overlay,
            run_dir=run_dir,
            ssh_port=ssh_port,
            vnc_port=vnc_port,
            cpus=guest.cpus,
            memory_mib=guest.memory_mib,
            graphical=graphical,
            graphical_ui=graphical_ui,
            disk_cache="unsafe",
        )
        argv = customize_qemu_argv(
            argv,
            gpu_mode=gpu_mode,
            graphical=graphical,
            graphical_ui=graphical_ui,
            memory_mib=guest.memory_mib,
        )
        log.debug("qemu argv: %s", " ".join(argv))
        if inherit_stdio:
            proc = subprocess.Popen(argv)
        else:
            logf = arts.qemu_log.open("ab")
            try:
                proc = subprocess.Popen(
                    argv,
                    stdout=logf,
                    stderr=subprocess.STDOUT,
                    stdin=subprocess.DEVNULL,
                )
            except Exception:
                logf.close()
                raise
        time.sleep(SETTLE_S)
        if proc.poll() is not None:
            text = ""
            try:
                text = arts.qemu_log.read_text(encoding="utf-8", errors="replace")
            except OSError:
                pass
            if strata.ports.is_address_already_in_use(text):
                raise strata.ports.AddressAlreadyInUse(text)
            raise LaunchError(
                f"QEMU exited immediately with code {proc.returncode}\n{text[-4000:]}"
            )
        return strata.qemu.Machine(
            overlay,
            run_dir,
            ssh_port=ssh_port,
            vnc_port=vnc_port,
            graphical=graphical,
            identity=identity,
            user=guest.user.name,
            process=proc,
        )

    return strata.ports.retry_on_addr_in_use(attempt)


def _provision_overlay(
    strata: StrataModules,
    *,
    guest: Any,
    overlay: Path,
    run_dir: Path,
    identity: Path,
    repo_artifacts: RepoArtifacts,
    user: str,
    password: str,
    autologin: bool,
    gpu_mode: str,
    skip_smoke: bool,
) -> None:
    prov_dir = run_dir / "provision"
    prov_dir.mkdir(parents=True, exist_ok=True)

    setup_script = prov_dir / "guest-setup.sh"
    setup_script.write_text(
        render_guest_setup_script(
            user=user,
            password=password,
            repo_name=repo_artifacts.repo_name,
            autologin=autologin,
            gpu_mode=gpu_mode,
        ),
        encoding="utf-8",
    )
    setup_script.chmod(0o755)

    print("==> [2/4] Booting Arch overlay headless for provisioning...")
    machine = _spawn_vm(
        strata,
        guest=guest,
        overlay=overlay,
        run_dir=prov_dir,
        identity=identity,
        graphical=False,
        graphical_ui="gtk",
        gpu_mode="virgl",
    )
    try:
        strata.image_build.wait_ssh(machine, timeout=guest.boot_timeout_s)
        print(f"    SSH ready (port {machine.ssh_port}); uploading kylver-de package and scripts...")
        _ssh_run(
            machine,
            f"rm -rf {shlex.quote(GUEST_STAGE_DIR)} && "
            f"mkdir -p {shlex.quote(GUEST_STAGE_DIR + '/repo')}",
            timeout=30,
        )

        # Upload package archive + pacman repo DB + provisioning scripts
        upload_pairs: list[tuple[Path, str]] = [
            (repo_artifacts.package, f"{GUEST_STAGE_DIR}/repo/{repo_artifacts.package.name}"),
        ]
        for db_file in repo_artifacts.db_files:
            upload_pairs.append((db_file, f"{GUEST_STAGE_DIR}/repo/{db_file.name}"))
        for helper_name in (
            "kylver-qemu-provision.sh",
            "pacman-local.conf.in",
            "smoke-test-guest.sh",
        ):
            helper_path = SCRIPT_DIR / helper_name
            if not helper_path.is_file():
                raise LaunchError(f"missing helper script: {helper_path}")
            upload_pairs.append((helper_path, f"{GUEST_STAGE_DIR}/{helper_name}"))
        upload_pairs.append((setup_script, f"{GUEST_STAGE_DIR}/guest-setup.sh"))

        for src, dst in upload_pairs:
            _scp_upload(strata, machine, src, dst)

        print(
            f"==> [3/4] Installing kylver-de and configuring greetd login "
            f"(user={user!r}, autologin={'on' if autologin else 'off'})..."
        )
        proc = _ssh_run(
            machine,
            f"sudo -n bash {shlex.quote(GUEST_STAGE_DIR + '/guest-setup.sh')}",
            timeout=PROVISION_TIMEOUT_S,
        )
        if proc.stdout.strip():
            for line in proc.stdout.strip().splitlines()[-12:]:
                print(f"    {line}")

        if not skip_smoke:
            print("    Running in-guest package smoke test (smoke-test-guest.sh)...")
            smoke = _ssh_run(
                machine,
                "/usr/local/bin/kylver-smoke-test-guest",
                timeout=SMOKE_TIMEOUT_S,
                user=user,
            )
            for line in smoke.stdout.strip().splitlines():
                if line.startswith(("[FAIL]", "Guest smoke test summary:")):
                    print(f"    {line}")

        _ssh_run(
            machine,
            f"sudo -n rm -rf {shlex.quote(GUEST_STAGE_DIR)} && sync",
            timeout=30,
        )
    finally:
        strata.run_test._shutdown_machine(machine)


def _wait_greetd_ready(machine: Any, *, timeout: float) -> None:
    deadline = time.monotonic() + timeout
    last = ""
    while time.monotonic() < deadline:
        proc = _ssh_run(
            machine,
            "systemctl is-active greetd.service && pgrep -x agreety >/dev/null",
            timeout=15,
            check=False,
        )
        if proc.returncode == 0:
            return
        last = f"rc={proc.returncode} {proc.stdout.strip()} {proc.stderr.strip()}".strip()
        time.sleep(1.5)
    raise LaunchError(f"greetd/agreety did not become ready within {timeout}s ({last})")


def _wait_kylver_session_active(
    machine: Any,
    *,
    user: str,
    timeout: float,
) -> str:
    deadline = time.monotonic() + timeout
    last = ""
    while time.monotonic() < deadline:
        proc = _ssh_run(
            machine,
            "/usr/local/bin/kylver-smoke-test-guest --require-session",
            timeout=30,
            check=False,
            user=user,
        )
        if proc.returncode == 0:
            return proc.stdout
        last = f"{proc.stdout}\n{proc.stderr}".strip()
        time.sleep(2.0)

    # Gather diagnostic journal output on failure.
    diag = _ssh_run(
        machine,
        "sudo -n journalctl -u greetd -b --no-pager -n 40; "
        "echo '--- user journal ---'; "
        "journalctl --user -b --no-pager -n 60 2>&1 || true",
        timeout=20,
        check=False,
        user=user,
    )
    raise LaunchError(
        f"Kylver live session did not pass --require-session within {timeout}s.\n"
        f"Last smoke output:\n{last}\n\nGuest journal:\n{diag.stdout}{diag.stderr}"
    )


def _run_verify_login(
    strata: StrataModules,
    *,
    guest: Any,
    overlay: Path,
    run_dir: Path,
    identity: Path,
    user: str,
    password: str,
    autologin: bool,
    gpu_mode: str,
) -> Path | None:
    print("==> [4/4] Verifying interactive login and live Kylver session...")
    machine = _spawn_vm(
        strata,
        guest=guest,
        overlay=overlay,
        run_dir=run_dir,
        identity=identity,
        graphical=False,
        graphical_ui="gtk",
        gpu_mode=gpu_mode,
    )
    try:
        strata.image_build.wait_ssh(machine, timeout=guest.boot_timeout_s)
        if not autologin:
            _wait_greetd_ready(machine, timeout=LOGIN_READY_TIMEOUT_S)
            # Capture login screen screenshot before typing credentials.
            if machine.vnc_port is not None:
                strata.qemu.vnc_framebuffer_png(
                    run_dir / "login-prompt.png", display=machine.vnc_port
                )
            print(f"    greetd/agreety ready on VT1; logging in as {user!r} via QMP send-key...")
            time.sleep(1.0)
            if not strata.qemu.qmp_type_text(machine.artifacts.qmp_sock, f"{user}\n"):
                raise LaunchError("QMP send-key failed while typing username")
            time.sleep(1.5)
            if not strata.qemu.qmp_type_text(machine.artifacts.qmp_sock, f"{password}\n"):
                raise LaunchError("QMP send-key failed while typing password")

        smoke_out = _wait_kylver_session_active(
            machine,
            user=user,
            timeout=SESSION_READY_TIMEOUT_S,
        )
        for line in smoke_out.strip().splitlines():
            if line.startswith(("[PASS]", "[FAIL]", "Guest smoke test summary:")):
                print(f"    {line}")

        shot: Path | None = None
        if machine.vnc_port is not None:
            cand = run_dir / "login-session.png"
            time.sleep(2.0)
            if strata.qemu.vnc_framebuffer_png(cand, display=machine.vnc_port):
                shot = cand
                print(f"    Captured live session screenshot: {shot}")
        return shot
    finally:
        strata.run_test._shutdown_machine(machine)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="launch-arch-vm.py",
        description=(
            "Build/install kylver-de on top of strata-qemu-testing's Arch Linux "
            "golden image and launch an interactive session at login."
        ),
    )
    parser.add_argument(
        "--strata-qemu-dir",
        type=Path,
        default=None,
        metavar="DIR",
        help="Path to strata-qemu-testing repo (default: $STRATA_QEMU_DIR or ~/dev/strata-qemu-testing)",
    )
    parser.add_argument(
        "--repo-dir",
        type=Path,
        default=None,
        metavar="DIR",
        help="Local pacman repo / build output directory (default: target/arch-pkg)",
    )
    parser.add_argument(
        "--repo-name",
        default=DEFAULT_REPO_NAME,
        metavar="NAME",
        help=f"Local pacman repo name (default: {DEFAULT_REPO_NAME})",
    )
    parser.add_argument(
        "--build-mode",
        choices=("auto", "native", "container", "skip"),
        default="auto",
        help="How to build the Arch package (default: auto)",
    )
    parser.add_argument(
        "--skip-build",
        action="store_true",
        help="Alias for --build-mode skip (reuse existing package in --repo-dir)",
    )
    parser.add_argument(
        "--nocheck",
        action="store_true",
        help="Pass --nocheck to makepkg when building the package",
    )
    parser.add_argument(
        "--source-mode",
        choices=("worktree", "git-archive"),
        default="worktree",
        help="Source snapshot mode for package build (default: worktree)",
    )
    parser.add_argument(
        "--user",
        default=DEFAULT_USER,
        help=f"Guest login username (default: {DEFAULT_USER})",
    )
    parser.add_argument(
        "--password",
        default=DEFAULT_PASSWORD,
        help=f"Guest login password (default: {DEFAULT_PASSWORD})",
    )
    parser.add_argument(
        "--autologin",
        action="store_true",
        help="Auto-login the guest user on first boot instead of stopping at the login prompt",
    )
    parser.add_argument(
        "--build-golden",
        action="store_true",
        help="Automatically build strata-qemu-testing's `arch` golden image if missing",
    )
    parser.add_argument(
        "--gpu",
        choices=("virgl", "venus", "swrast"),
        default=DEFAULT_GPU_MODE,
        help=f"QEMU GPU mode for the interactive VM (default: {DEFAULT_GPU_MODE})",
    )
    parser.add_argument(
        "--display",
        choices=("auto", "gtk", "sdl"),
        default="auto",
        help="Graphical QEMU display backend (default: auto)",
    )
    parser.add_argument(
        "--headless",
        action="store_true",
        help="Run the post-provision VM headless (SSH + VNC, no window)",
    )
    parser.add_argument(
        "--provision-only",
        action="store_true",
        help="Build and provision the overlay, verify with smoke-test-guest.sh, and exit (implies --keep)",
    )
    parser.add_argument(
        "--verify-login",
        action="store_true",
        help=(
            "Automated end-to-end verification: boot headless, log in as --user/--password "
            "via QMP send-key, and assert `kylver --session` is live"
        ),
    )
    parser.add_argument(
        "--skip-smoke",
        action="store_true",
        help="Skip running smoke-test-guest.sh during provisioning",
    )
    parser.add_argument(
        "--keep",
        action="store_true",
        help="Retain the run directory and provisioned overlay after exit",
    )
    parser.add_argument(
        "--overlay",
        type=Path,
        default=None,
        metavar="FILE",
        help="Boot an already-provisioned overlay directly (skips build and provisioning)",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print planned actions without building, modifying disk, or launching QEMU",
    )
    parser.add_argument(
        "-v",
        "--verbose",
        action="store_true",
        help="Enable verbose debug logging",
    )
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(line_buffering=True)
    if hasattr(sys.stderr, "reconfigure"):
        sys.stderr.reconfigure(line_buffering=True)

    parser = build_parser()
    args = parser.parse_args(list(argv) if argv is not None else None)

    logging.basicConfig(
        level=logging.DEBUG if args.verbose else logging.WARNING,
        format="%(name)s: %(message)s",
    )

    build_mode = "skip" if args.skip_build else args.build_mode
    if args.overlay is not None:
        build_mode = "skip"

    try:
        validate_inputs(
            user=args.user,
            password=args.password,
            repo_name=args.repo_name,
            build_mode=build_mode,
            gpu_mode=args.gpu,
            display=args.display,
        )
    except LaunchError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    if args.provision_only and args.verify_login:
        print(
            "error: --provision-only and --verify-login cannot be combined",
            file=sys.stderr,
        )
        return 2

    strata_dir = (
        args.strata_qemu_dir.expanduser().resolve()
        if args.strata_qemu_dir is not None
        else default_strata_qemu_dir()
    )
    repo_dir = (
        args.repo_dir.expanduser().resolve()
        if args.repo_dir is not None
        else default_repo_dir()
    )

    try:
        strata = load_strata_modules(strata_dir)
    except LaunchError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1

    cache = strata.config.cache_dir()
    guest = strata.guest.load_guest("arch")
    golden = strata.image_build.golden_qcow2(guest, cache)
    ui = (
        strata.run_test.choose_graphical_ui()
        if args.display == "auto"
        else args.display
    )

    if args.dry_run:
        effective_mode, engine = (
            ("skip", None)
            if build_mode == "skip"
            else resolve_build_mode(build_mode)
        )
        print(f"[dry-run] strata-qemu-testing : {strata.root}")
        print(f"[dry-run] arch golden         : {golden} (exists={golden.is_file()})")
        print(f"[dry-run] package repo dir    : {repo_dir} (repo={args.repo_name})")
        if effective_mode == "skip":
            print("[dry-run] step 1 (build)      : skipped")
        else:
            cmd, extra_env = build_package_command(
                effective_mode=effective_mode,
                repo_dir=repo_dir,
                repo_name=args.repo_name,
                source_mode=args.source_mode,
                nocheck=args.nocheck,
                container_engine=engine,
            )
            env_note = f" env={extra_env}" if extra_env else ""
            print(f"[dry-run] step 1 (build)      : ({effective_mode}) {' '.join(cmd)}{env_note}")
        if args.overlay is not None:
            print(f"[dry-run] step 2-3 (provision): skipped (reusing overlay {args.overlay})")
        else:
            print(
                f"[dry-run] step 2-3 (provision): create CoW overlay -> boot headless -> "
                f"install kylver-de -> configure greetd/agreety for {args.user}/{args.password} "
                f"(autologin={args.autologin})"
            )
        if args.provision_only:
            print("[dry-run] step 4 (launch)     : skipped (--provision-only)")
        elif args.verify_login:
            print(
                f"[dry-run] step 4 (verify)     : boot headless (gpu={args.gpu}) -> "
                f"QMP send-key login ({args.user}) -> assert live Kylver session"
            )
        else:
            mode_desc = "headless (SSH+VNC)" if args.headless else f"graphical ({ui}, gpu={args.gpu})"
            print(
                f"[dry-run] step 4 (launch)     : boot interactive Arch VM [{mode_desc}] "
                f"at login ({args.user}/{args.password})"
            )
        return 0

    host = strata.cli.check_host()
    if not host.ok:
        for err in host.errors:
            print(f"error: {err}", file=sys.stderr)
        return 1
    if host.ssh_key is None:
        print("error: strata-qemu-testing check-host ok but SSH key missing", file=sys.stderr)
        return 1

    if args.overlay is None and not golden.is_file():
        if args.build_golden:
            print("==> Building missing strata-qemu-testing `arch` golden image...")
            rc = strata.image_build.run_image_build("arch")
            if rc != 0:
                print("error: failed to build strata-qemu-testing arch golden image", file=sys.stderr)
                return rc
        else:
            print(
                f"error: strata-qemu-testing arch golden image not found at {golden}\n"
                f"Run `(cd {strata.root} && mise run image-build -- arch)` "
                "or re-run with --build-golden.",
                file=sys.stderr,
            )
            return 1

    # Step 1: Build Arch package & local pacman repo (unless skipped).
    try:
        effective_mode, engine = resolve_build_mode(build_mode)
        if effective_mode != "skip":
            cmd, extra_env = build_package_command(
                effective_mode=effective_mode,
                repo_dir=repo_dir,
                repo_name=args.repo_name,
                source_mode=args.source_mode,
                nocheck=args.nocheck,
                container_engine=engine,
            )
            print(f"==> [1/4] Building kylver-de Arch package ({effective_mode})...")
            env = os.environ.copy()
            env.update(extra_env)
            proc = subprocess.run(cmd, env=env, check=False)
            if proc.returncode != 0:
                raise LaunchError(f"package build failed with exit code {proc.returncode}")

        repo_artifacts: RepoArtifacts | None = None
        if args.overlay is None:
            repo_artifacts = discover_repo_artifacts(repo_dir, args.repo_name)
            print(f"    Using Arch package: {repo_artifacts.package}")
    except LaunchError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1

    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    run_dir = strata.artifacts.runs_dir(cache) / f"{stamp}-kylver-arch"
    run_dir.mkdir(parents=True, exist_ok=True)
    keep = args.keep or args.provision_only
    failed = False
    interactive_machine: Any = None

    try:
        if args.overlay is not None:
            overlay = args.overlay.expanduser().resolve()
            if not overlay.is_file():
                raise LaunchError(f"--overlay file not found: {overlay}")
            print(f"==> Reusing provisioned overlay: {overlay}")
        else:
            assert repo_artifacts is not None
            overlay = strata.overlay.create_overlay(golden, run_dir / "overlay.qcow2")
            _provision_overlay(
                strata,
                guest=guest,
                overlay=overlay,
                run_dir=run_dir,
                identity=host.ssh_key,
                repo_artifacts=repo_artifacts,
                user=args.user,
                password=args.password,
                autologin=args.autologin,
                gpu_mode=args.gpu,
                skip_smoke=args.skip_smoke,
            )

        if args.provision_only:
            print(f"\nProvisioned Arch + Kylver overlay ready: {overlay}")
            print(
                f"Boot later with: {Path(__file__).name} --overlay {shlex.quote(str(overlay))}"
            )
            return 0

        if args.verify_login:
            shot = _run_verify_login(
                strata,
                guest=guest,
                overlay=overlay,
                run_dir=run_dir,
                identity=host.ssh_key,
                user=args.user,
                password=args.password,
                autologin=args.autologin,
                gpu_mode=args.gpu,
            )
            print("\nEnd-to-end login + Kylver session verification PASSED.")
            if shot is not None:
                print(f"  screenshot : {shot}")
            return 0

        graphical = not args.headless
        print(
            f"==> [4/4] Launching Arch + Kylver VM "
            f"({'graphical ' + ui if graphical else 'headless'}, gpu={args.gpu})..."
        )
        interactive_machine = _spawn_vm(
            strata,
            guest=guest,
            overlay=overlay,
            run_dir=run_dir,
            identity=host.ssh_key,
            graphical=graphical,
            graphical_ui=ui,
            gpu_mode=args.gpu,
            inherit_stdio=True,
        )
        print(f"    Login credentials : {args.user} / {args.password}")
        if args.autologin:
            print(f"    Session mode      : autologin -> kylver --session ({args.user})")
        else:
            print("    Session mode      : greetd/agreety on VT1 -> kylver --session at login")
        print(
            f"    SSH access        : ssh -i {shlex.quote(str(host.ssh_key))} "
            f"-p {interactive_machine.ssh_port} {args.user}@127.0.0.1"
        )
        if not graphical and interactive_machine.vnc_port is not None:
            print(
                f"    VNC display       : 127.0.0.1:{5900 + interactive_machine.vnc_port}"
            )
        if keep:
            print(f"    Overlay (kept)    : {overlay}")

        if interactive_machine._proc is not None:
            interactive_machine._proc.wait()
        return 0
    except KeyboardInterrupt:
        print("\nInterrupted; shutting down VM...", file=sys.stderr)
        return 130
    except Exception as exc:
        failed = True
        log.exception("launch-arch-vm failed")
        print(f"error: {exc}", file=sys.stderr)
        return 1
    finally:
        if interactive_machine is not None:
            strata.run_test._shutdown_machine(interactive_machine)
        if not keep and not failed:
            shutil.rmtree(run_dir, ignore_errors=True)
        elif keep or failed:
            print(f"Kept run directory: {run_dir}", file=sys.stderr)


if __name__ == "__main__":
    raise SystemExit(main())
