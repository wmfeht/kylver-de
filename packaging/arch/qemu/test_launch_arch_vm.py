#!/usr/bin/env python3
# SPDX-License-Identifier: MIT

"""Unit tests for packaging/arch/qemu/launch-arch-vm.py (no QEMU/KVM required)."""

from __future__ import annotations

import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT_PATH = Path(__file__).resolve().parent / "launch-arch-vm.py"
SPEC = importlib.util.spec_from_file_location("launch_arch_vm", SCRIPT_PATH)
assert SPEC is not None and SPEC.loader is not None
mod = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = mod
SPEC.loader.exec_module(mod)


class LaunchArchVmTests(unittest.TestCase):
    def test_defaults_use_test_password_and_interactive_login(self) -> None:
        parser = mod.build_parser()
        args = parser.parse_args([])
        self.assertEqual(args.user, "test")
        self.assertEqual(args.password, "password")
        self.assertFalse(args.autologin)
        self.assertEqual(args.build_mode, "auto")
        self.assertEqual(args.gpu, "virgl")
        self.assertFalse(args.headless)

    def test_validate_inputs_rejects_bad_user_and_password(self) -> None:
        mod.validate_inputs(
            user="test",
            password="password",
            repo_name="kylver-local",
            build_mode="auto",
            gpu_mode="virgl",
            display="auto",
        )
        with self.assertRaises(mod.LaunchError):
            mod.validate_inputs(
                user="Bad User",
                password="password",
                repo_name="kylver-local",
                build_mode="auto",
                gpu_mode="virgl",
                display="auto",
            )
        with self.assertRaises(mod.LaunchError):
            mod.validate_inputs(
                user="test",
                password="bad\npass",
                repo_name="kylver-local",
                build_mode="auto",
                gpu_mode="virgl",
                display="auto",
            )

    def test_render_greetd_config_interactive_vs_autologin(self) -> None:
        interactive = mod.render_greetd_config(user="test", autologin=False)
        self.assertIn("[terminal]\nvt = 1", interactive)
        self.assertNotIn("[initial_session]", interactive)
        self.assertIn(
            f'command = "agreety --cmd {mod.GUEST_SESSION_WRAPPER}"', interactive
        )
        self.assertIn('user = "greeter"', interactive)

        autologin = mod.render_greetd_config(user="test", autologin=True)
        self.assertIn("[initial_session]", autologin)
        self.assertIn(f'command = "{mod.GUEST_SESSION_WRAPPER}"', autologin)
        self.assertIn('user = "test"', autologin)
        self.assertIn("[default_session]", autologin)

    def test_render_session_wrapper_launches_kylver_session(self) -> None:
        wrapper = mod.render_session_wrapper(gpu_mode="virgl")
        self.assertIn("export XDG_SESSION_TYPE=wayland", wrapper)
        self.assertIn("export XDG_CURRENT_DESKTOP=kylver", wrapper)
        self.assertIn("exec /usr/bin/kylver --session", wrapper)

    def test_render_guest_setup_script_sets_credentials_and_greetd(self) -> None:
        script = mod.render_guest_setup_script(
            user="test",
            password="password",
            repo_name="kylver-local",
            autologin=False,
            gpu_mode="virgl",
        )
        self.assertIn("USER_NAME=test", script)
        self.assertIn("USER_PASS=password", script)
        self.assertIn("kylver-qemu-provision.sh", script)
        self.assertIn("/etc/greetd/config.toml", script)
        self.assertIn("agreety --cmd /usr/local/bin/kylver-qemu-session", script)
        self.assertIn("systemctl enable greetd.service", script)
        self.assertIn("systemctl mask getty@tty1.service", script)

    def test_resolve_build_mode_auto_selection(self) -> None:
        self.assertEqual(
            mod.resolve_build_mode(
                "auto", native_ok=lambda: True, container_engine=lambda: "docker"
            ),
            ("native", None),
        )
        self.assertEqual(
            mod.resolve_build_mode(
                "auto", native_ok=lambda: False, container_engine=lambda: "docker"
            ),
            ("container", "docker"),
        )
        self.assertEqual(
            mod.resolve_build_mode(
                "skip", native_ok=lambda: False, container_engine=lambda: None
            ),
            ("skip", None),
        )
        with self.assertRaises(mod.LaunchError):
            mod.resolve_build_mode(
                "auto", native_ok=lambda: False, container_engine=lambda: None
            )

    def test_build_package_command_native_and_container(self) -> None:
        repo_dir = Path("/tmp/kylver-repo")
        native_cmd, native_env = mod.build_package_command(
            effective_mode="native",
            repo_dir=repo_dir,
            repo_name="kylver-local",
            source_mode="worktree",
            nocheck=True,
        )
        self.assertIn("pkg-arch", native_cmd)
        self.assertIn("--makepkg", native_cmd)
        self.assertIn("--nocheck", native_cmd)
        self.assertIn("kylver-local", native_cmd)
        self.assertIsInstance(native_env, dict)

        cont_cmd, cont_env = mod.build_package_command(
            effective_mode="container",
            repo_dir=repo_dir,
            repo_name="kylver-local",
            source_mode="git-archive",
            nocheck=False,
            container_engine="podman",
        )
        self.assertTrue(cont_cmd[0].endswith("build-arch-pkg.sh"))
        self.assertIn("--engine", cont_cmd)
        self.assertIn("podman", cont_cmd)
        self.assertIn("git-archive", cont_cmd)
        self.assertEqual(cont_env, {})

    def test_customize_qemu_argv_for_gpu_modes(self) -> None:
        base = [
            "qemu-system-x86_64",
            "-machine",
            "q35,accel=kvm,usb=off",
            "-vga",
            "none",
            "-device",
            "virtio-vga-gl",
            "-display",
            "gtk,gl=on",
        ]
        self.assertEqual(
            mod.customize_qemu_argv(
                base, gpu_mode="virgl", graphical=True, graphical_ui="gtk", memory_mib=8192
            ),
            base,
        )

        swrast = mod.customize_qemu_argv(
            base, gpu_mode="swrast", graphical=True, graphical_ui="gtk", memory_mib=8192
        )
        self.assertIn("virtio-vga", swrast)
        self.assertNotIn("virtio-vga-gl", swrast)
        self.assertIn("gtk", swrast)
        self.assertNotIn("gtk,gl=on", swrast)

        venus = mod.customize_qemu_argv(
            base, gpu_mode="venus", graphical=True, graphical_ui="gtk", memory_mib=8192
        )
        self.assertIn("q35,accel=kvm,usb=off,memory-backend=mem0", venus)
        self.assertIn("virtio-vga-gl,venus=on,blob=on,hostmem=2G", venus)
        self.assertIn("memory-backend-memfd,id=mem0,size=8192M,share=on", venus)

    def test_discover_repo_artifacts_picks_latest_and_ignores_debug(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "kylver-de-0.1.0-1-x86_64.pkg.tar.zst").write_bytes(b"pkg")
            (root / "kylver-de-0.1.0-1-x86_64.pkg.tar.zst.sig").write_bytes(b"sig")
            (root / "kylver-de-debug-0.1.0-1-x86_64.pkg.tar.zst").write_bytes(b"dbg")
            (root / "kylver-local.db.tar.gz").write_bytes(b"db")
            (root / "kylver-local.files.tar.gz").write_bytes(b"files")

            found = mod.discover_repo_artifacts(root, "kylver-local")
            self.assertEqual(found.package.name, "kylver-de-0.1.0-1-x86_64.pkg.tar.zst")
            self.assertEqual(
                {p.name for p in found.db_files},
                {"kylver-local.db.tar.gz", "kylver-local.files.tar.gz"},
            )


if __name__ == "__main__":
    unittest.main()
