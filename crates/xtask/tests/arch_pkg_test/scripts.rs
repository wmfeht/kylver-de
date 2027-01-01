// SPDX-License-Identifier: MIT

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::assert_bash_syntax_ok;
use xtask::fs_ops::MODE_EXECUTABLE;

fn collect_shell_scripts_recursively(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .expect("read packaging/arch directory")
        .map(|entry| entry.expect("read dir entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_shell_scripts_recursively(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("sh") {
            out.push(path);
        }
    }
}

pub(super) fn assert_shell_scripts(arch_dir: &Path) {
    let mut discovered_scripts = Vec::new();
    collect_shell_scripts_recursively(arch_dir, &mut discovered_scripts);

    let expected_scripts = vec![
        arch_dir.join("build-arch-pkg.sh"),
        arch_dir.join("qemu/kylver-qemu-provision.sh"),
        arch_dir.join("qemu/run-qemu.sh"),
        arch_dir.join("qemu/smoke-test-guest.sh"),
    ];
    assert_eq!(
        discovered_scripts, expected_scripts,
        "unexpected set of .sh scripts under packaging/arch/"
    );

    for script in &discovered_scripts {
        assert_script(script);
    }
}

fn assert_script(script: &Path) {
    let meta = fs::metadata(script).expect("stat shell script");
    let mode = meta.permissions().mode() & 0o777;
    assert_eq!(
        mode,
        MODE_EXECUTABLE,
        "script {} must have mode 0755, got {:04o}",
        script.display(),
        mode
    );

    let content = fs::read_to_string(script).expect("read shell script");
    assert!(
        content.starts_with("#!/usr/bin/env bash\n"),
        "script {} must start with #!/usr/bin/env bash",
        script.display()
    );
    assert!(
        content.contains("set -euo pipefail"),
        "script {} must enable `set -euo pipefail`",
        script.display()
    );

    assert_bash_syntax_ok(script);

    let help = Command::new(script)
        .arg("--help")
        .output()
        .expect("run script --help");
    assert!(
        help.status.success(),
        "{} --help failed: {}",
        script.display(),
        String::from_utf8_lossy(&help.stderr)
    );
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(
        help_stdout.contains("Usage:"),
        "{} --help output missing Usage banner:\n{help_stdout}",
        script.display()
    );

    let bad_flag = Command::new(script)
        .arg("--definitely-unknown-flag")
        .output()
        .expect("run script with unknown flag");
    assert!(
        !bad_flag.status.success(),
        "{} must reject unknown flags with non-zero exit code",
        script.display()
    );
}

pub(super) fn assert_builder(arch_dir: &Path, temp: &Path) {
    let dry_out_dir = temp.join("container-dry-out");
    let build_dry = Command::new(arch_dir.join("build-arch-pkg.sh"))
        .args([
            "--dry-run",
            "--out-dir",
            dry_out_dir.to_str().expect("utf8 path"),
            "--source-mode",
            "git-archive",
            "--pkgver",
            "0.1.0.r5.g1234abc",
            "--pkgrel",
            "2",
            "--repo-name",
            "kylver-local",
            "--nocheck",
            "--rebuild-image",
        ])
        .output()
        .expect("run build-arch-pkg.sh --dry-run");
    assert!(
        build_dry.status.success(),
        "build-arch-pkg.sh --dry-run failed: {}",
        String::from_utf8_lossy(&build_dry.stderr)
    );
    assert!(
        !dry_out_dir.exists(),
        "build-arch-pkg.sh --dry-run must not create --out-dir"
    );
    let build_dry_stdout = String::from_utf8_lossy(&build_dry.stdout);
    assert!(build_dry_stdout.contains("[dry-run]"));
    assert!(build_dry_stdout.contains("kylver-arch-builder:latest"));
    assert!(build_dry_stdout.contains("kylver-local.db.tar.gz"));
}

pub(super) fn assert_provisioning(arch_dir: &Path) {
    let provision_dry = Command::new(arch_dir.join("qemu/kylver-qemu-provision.sh"))
        .args([
            "--dry-run",
            "--repo-dir",
            "/mnt/kylver-repo",
            "--repo-name",
            "kylver-local",
            "--user",
            "kylver",
            "--autologin",
        ])
        .output()
        .expect("run kylver-qemu-provision.sh --dry-run");
    assert!(
        provision_dry.status.success(),
        "kylver-qemu-provision.sh --dry-run failed: {}",
        String::from_utf8_lossy(&provision_dry.stderr)
    );
    let provision_stdout = String::from_utf8_lossy(&provision_dry.stdout);
    assert!(provision_stdout.contains("[kylver-local]"));
    assert!(provision_stdout.contains("Server = file:///mnt/kylver-repo"));
    assert!(provision_stdout.contains("vulkan-virtio"));
    assert!(provision_stdout.contains("vulkan-swrast"));

    let stock_dry = Command::new(arch_dir.join("qemu/kylver-qemu-provision.sh"))
        .args(["--dry-run", "--stock", "--repo-dir", "/mnt/kylver-repo"])
        .output()
        .expect("run kylver-qemu-provision.sh --dry-run --stock");
    assert!(
        stock_dry.status.success(),
        "kylver-qemu-provision.sh --dry-run --stock failed: {}",
        String::from_utf8_lossy(&stock_dry.stderr)
    );
    let stock_stdout = String::from_utf8_lossy(&stock_dry.stdout);
    assert!(stock_stdout.contains("[dry-run] Stock mode         : yes"));
    let pkgs_line = stock_stdout
        .lines()
        .find(|line| line.starts_with("[dry-run] Packages"))
        .expect("missing Packages line in --stock dry-run output");
    for required in [
        "kylver-de",
        "vulkan-virtio",
        "vulkan-swrast",
        "openssh",
        "sudo",
    ] {
        assert!(
            pkgs_line.contains(required),
            "--stock packages missing `{required}`: {pkgs_line}"
        );
    }
    for extra in [
        "foot",
        "ttf-firacode-nerd",
        "xdg-desktop-portal-gtk",
        "mesa",
    ] {
        assert!(
            !pkgs_line.contains(extra),
            "--stock packages must omit extra `{extra}`: {pkgs_line}"
        );
    }
}

pub(super) fn assert_smoke_test(arch_dir: &Path) {
    let smoke_dry = Command::new(arch_dir.join("qemu/smoke-test-guest.sh"))
        .args(["--dry-run", "--require-session"])
        .output()
        .expect("run smoke-test-guest.sh --dry-run");
    assert!(
        smoke_dry.status.success(),
        "smoke-test-guest.sh --dry-run failed: {}",
        String::from_utf8_lossy(&smoke_dry.stderr)
    );
    let smoke_stdout = String::from_utf8_lossy(&smoke_dry.stdout);
    assert!(smoke_stdout.contains("pacman -Q kylver-de"));
    assert!(smoke_stdout.contains("kylverctl ping"));
    assert!(smoke_stdout.contains("search providers"));
    assert!(smoke_stdout.contains("sync targets"));
    assert!(smoke_stdout.contains("rules/kylver-settings.toml"));
    assert!(smoke_stdout.contains("login-manager status"));
}

pub(super) fn assert_headless_guest(arch_dir: &Path, temp: &Path, fake_image: &Path) {
    let fake_repo = temp.join("repo");
    let fake_serial = temp.join("serial.log");
    let qemu_dry = Command::new(arch_dir.join("qemu/run-qemu.sh"))
        .args([
            "--image",
            fake_image.to_str().expect("utf8 image path"),
            "--repo-dir",
            fake_repo.to_str().expect("utf8 repo path"),
            "--gpu",
            "headless",
            "--bios",
            "--ssh-port",
            "2222",
            "--serial-log",
            fake_serial.to_str().expect("utf8 serial path"),
            "--dry-run",
        ])
        .output()
        .expect("run run-qemu.sh --dry-run");
    assert!(
        qemu_dry.status.success(),
        "run-qemu.sh --dry-run failed: {}",
        String::from_utf8_lossy(&qemu_dry.stderr)
    );
    assert!(!fake_image.exists());
    assert!(!fake_serial.exists());
    let qemu_stdout = String::from_utf8_lossy(&qemu_dry.stdout);
    assert!(qemu_stdout.contains("mount_tag=kylver-repo"));
    assert!(qemu_stdout.contains("-display none"));
    assert!(qemu_stdout.contains("hostfwd=tcp:127.0.0.1:2222-:22"));
}

pub(super) fn assert_relative_target(arch_dir: &Path, temp: &Path) {
    // Regression: relative CARGO_TARGET_DIR must resolve to an absolute `/work` bind-mount path.
    let rel_target_dry = Command::new(arch_dir.join("build-arch-pkg.sh"))
        .current_dir(temp)
        .env("CARGO_TARGET_DIR", "rel-target")
        .arg("--dry-run")
        .output()
        .expect("run build-arch-pkg.sh with relative CARGO_TARGET_DIR");
    assert!(
        rel_target_dry.status.success(),
        "build-arch-pkg.sh --dry-run with relative CARGO_TARGET_DIR failed: {}",
        String::from_utf8_lossy(&rel_target_dry.stderr)
    );
    let expected_abs_mount = format!("-v {}/rel-target/arch-pkg:/work:", temp.display());
    let rel_target_stdout = String::from_utf8_lossy(&rel_target_dry.stdout);
    assert!(
        rel_target_stdout.contains(&expected_abs_mount),
        "expected absolute /work bind-mount `{expected_abs_mount}` in:\n{rel_target_stdout}"
    );
    assert!(
        rel_target_stdout.contains("verify-arch-pkg"),
        "expected verify-arch-pkg before repo-add in:\n{rel_target_stdout}"
    );
}

pub(super) fn assert_literal_ampersand(arch_dir: &Path) {
    // Regression: `--repo-dir` containing `&` must not be corrupted by bash 5.2+ patsub_replacement.
    let amp_provision = Command::new(arch_dir.join("qemu/kylver-qemu-provision.sh"))
        .args(["--dry-run", "--repo-dir", "/mnt/foo&bar"])
        .output()
        .expect("run kylver-qemu-provision.sh with & in repo-dir");
    assert!(
        amp_provision.status.success(),
        "kylver-qemu-provision.sh --dry-run with & failed: {}",
        String::from_utf8_lossy(&amp_provision.stderr)
    );
    let amp_stdout = String::from_utf8_lossy(&amp_provision.stdout);
    assert!(
        amp_stdout.contains("Server = file:///mnt/foo&bar"),
        "expected literal `&` in rendered repo snippet:\n{amp_stdout}"
    );
    assert!(amp_stdout.contains("sudo"));
}

pub(super) fn assert_invalid_firmware(arch_dir: &Path, fake_image: &Path) {
    // Regression: run-qemu.sh rejects commas in --ovmf-code and --ovmf-vars without --ovmf-code.
    let bad_ovmf_comma = Command::new(arch_dir.join("qemu/run-qemu.sh"))
        .args([
            "--image",
            fake_image.to_str().expect("utf8 image path"),
            "--ovmf-code",
            "/tmp/bad,comma.fd",
            "--dry-run",
        ])
        .output()
        .expect("run run-qemu.sh with comma in --ovmf-code");
    assert!(
        !bad_ovmf_comma.status.success(),
        "run-qemu.sh must reject commas in --ovmf-code"
    );

    let vars_without_code = Command::new(arch_dir.join("qemu/run-qemu.sh"))
        .args([
            "--image",
            fake_image.to_str().expect("utf8 image path"),
            "--ovmf-vars",
            "/tmp/vars.fd",
            "--dry-run",
        ])
        .output()
        .expect("run run-qemu.sh with --ovmf-vars without --ovmf-code");
    assert!(
        !vars_without_code.status.success(),
        "run-qemu.sh must reject --ovmf-vars without --ovmf-code"
    );
}

pub(super) fn assert_aarch64_guest(arch_dir: &Path, fake_image: &Path) {
    // Regression: cross-arch aarch64 QEMU uses `-machine virt` and avoids misleading SeaBIOS note.
    let aarch_dry = Command::new(arch_dir.join("qemu/run-qemu.sh"))
        .args([
            "--image",
            fake_image.to_str().expect("utf8 image path"),
            "--qemu-bin",
            "qemu-system-aarch64",
            "--gpu",
            "headless",
            "--dry-run",
        ])
        .output()
        .expect("run run-qemu.sh --qemu-bin qemu-system-aarch64 --dry-run");
    assert!(
        aarch_dry.status.success(),
        "run-qemu.sh aarch64 --dry-run failed: {}",
        String::from_utf8_lossy(&aarch_dry.stderr)
    );
    let aarch_stdout = String::from_utf8_lossy(&aarch_dry.stdout);
    let aarch_stderr = String::from_utf8_lossy(&aarch_dry.stderr);
    assert!(aarch_stdout.contains("-machine virt"));
    assert!(aarch_stdout.contains("virtio-gpu-pci"));
    assert!(!aarch_stderr.contains("SeaBIOS"));
}

pub(super) fn assert_builder_image(root: &Path) {
    let dockerfile = fs::read_to_string(root.join("packaging/arch/Dockerfile.arch-builder"))
        .expect("read Dockerfile.arch-builder");
    for required in [
        "FROM archlinux:base-devel",
        "ARG BUILDER_UID=1000",
        "ARG BUILDER_GID=1000",
        "ARG USE_RUSTUP=0",
        "rust_pkgs=(rust)",
        "pacman -Syu --noconfirm --needed",
        "pacman -Scc --noconfirm",
        "visudo -cf /etc/sudoers.d/builder-pacman",
        "wayland-protocols",
        "vulkan-headers",
        "xdg-desktop-portal",
        "pacman-contrib",
        "zstd",
        "USER builder",
        "/cache/cargo",
    ] {
        assert!(
            dockerfile.contains(required),
            "Dockerfile.arch-builder missing `{required}`"
        );
    }
    let pacman_pkgs = extract_pacman_install_tokens(&dockerfile);
    for dep in xtask::arch::ARCH_DEPENDS
        .iter()
        .chain(xtask::arch::ARCH_MAKEDEPENDS.iter())
    {
        if *dep == "rust" || *dep == "cargo" {
            assert!(
                dockerfile.contains("rust_pkgs=(rust)"),
                "Dockerfile.arch-builder missing default `rust` package providing `{dep}`"
            );
            continue;
        }
        assert!(
            pacman_pkgs.contains(dep),
            "Dockerfile.arch-builder pacman -Syu list missing exact dependency token `{dep}`: {pacman_pkgs:?}"
        );
    }
    assert!(
        !dockerfile.contains("groupmod -n"),
        "Dockerfile.arch-builder must never rename an existing system group"
    );
    assert!(
        !dockerfile.contains("rust_pkgs=(rust cargo)"),
        "Dockerfile.arch-builder should install `rust` directly without virtual `cargo`"
    );
}

pub(super) fn assert_guest_templates(root: &Path) {
    let repo_conf = fs::read_to_string(root.join("packaging/arch/qemu/pacman-local.conf.in"))
        .expect("read pacman-local.conf.in");
    for required in [
        "[kylver-local]",
        "SigLevel = Optional TrustAll",
        "Server = file://@REPO_DIR@",
    ] {
        assert!(
            repo_conf.contains(required),
            "pacman-local.conf.in missing `{required}`"
        );
    }

    let readme =
        fs::read_to_string(root.join("packaging/arch/qemu/README.md")).expect("read qemu README");
    for required in [
        "mise run pkg:arch",
        "mise run pkg:arch:container",
        "build-arch-pkg.sh",
        "kylver-qemu-provision.sh",
        "run-qemu.sh",
        "smoke-test-guest.sh",
        "kylver-repo",
        "sudo bash -c",
    ] {
        assert!(
            readme.contains(required),
            "packaging/arch/qemu/README.md missing `{required}`"
        );
    }
    assert!(
        !readme.contains("sudo pacman --config <("),
        "README must wrap process substitution inside `sudo bash -c` so sudo closefrom does not close FD >= 3"
    );
}

pub(super) fn assert_mise_tasks(root: &Path) {
    let mise = fs::read_to_string(root.join("mise.toml")).expect("read mise.toml");
    assert!(
        mise.contains("[tasks.\"pkg:arch:container\"]")
            && mise.contains("run = \"./packaging/arch/build-arch-pkg.sh\""),
        "mise.toml `pkg:arch:container` must invoke `./packaging/arch/build-arch-pkg.sh`"
    );
    assert!(
        mise.contains("[tasks.\"qemu:arch\"]")
            && mise.contains("interactive = true")
            && mise.contains("run = \"./packaging/arch/qemu/launch-arch-vm.py\""),
        "mise.toml `qemu:arch` must be interactive and invoke `./packaging/arch/qemu/launch-arch-vm.py`"
    );
    assert!(
        mise.contains("[tasks.\"qemu:arch:verify\"]")
            && mise.contains("run = \"./packaging/arch/qemu/launch-arch-vm.py --verify-login\""),
        "mise.toml `qemu:arch:verify` must invoke `./packaging/arch/qemu/launch-arch-vm.py --verify-login`"
    );
}

pub(super) fn assert_launcher(root: &Path) {
    let launcher = root.join("packaging/arch/qemu/launch-arch-vm.py");
    assert!(launcher.is_file(), "missing {}", launcher.display());
    let launcher_src = fs::read_to_string(&launcher).expect("read launch-arch-vm.py");
    let makepkg_deps = extract_native_makepkg_deps(&launcher_src);
    for dep in xtask::arch::ARCH_DEPENDS
        .iter()
        .chain(xtask::arch::ARCH_MAKEDEPENDS.iter())
    {
        assert!(
            makepkg_deps.contains(dep),
            "launch-arch-vm.py NATIVE_MAKEPKG_DEPS missing exact token `{dep}`: {makepkg_deps:?}"
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&launcher)
            .expect("stat launch-arch-vm.py")
            .permissions()
            .mode();
        assert_ne!(
            mode & 0o111,
            0,
            "launch-arch-vm.py must have executable permission bits set"
        );
    }
    if Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        let py_test = Command::new("python3")
            .arg("-B")
            .arg(root.join("packaging/arch/qemu/test_launch_arch_vm.py"))
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .output()
            .expect("run test_launch_arch_vm.py");
        assert!(
            py_test.status.success(),
            "test_launch_arch_vm.py failed:\n{}\n{}",
            String::from_utf8_lossy(&py_test.stdout),
            String::from_utf8_lossy(&py_test.stderr)
        );
    }
}

fn extract_pacman_install_tokens(dockerfile: &str) -> std::collections::BTreeSet<&str> {
    let mut tokens = std::collections::BTreeSet::new();
    let Some(start) = dockerfile.find("pacman -Syu --noconfirm --needed") else {
        panic!("Dockerfile.arch-builder missing `pacman -Syu --noconfirm --needed`");
    };
    let tail = &dockerfile[start + "pacman -Syu --noconfirm --needed".len()..];
    for line in tail.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("&&") || trimmed.starts_with(';') || trimmed.is_empty() {
            break;
        }
        let cleaned = trimmed.trim_end_matches('\\').trim();
        if cleaned.is_empty() || cleaned.starts_with('#') {
            continue;
        }
        for tok in cleaned.split_whitespace() {
            if !tok.starts_with('"') {
                tokens.insert(tok);
            }
        }
        if !trimmed.ends_with('\\') {
            break;
        }
    }
    tokens
}

fn extract_native_makepkg_deps(launcher_src: &str) -> std::collections::BTreeSet<&str> {
    let mut deps = std::collections::BTreeSet::new();
    let Some(start) = launcher_src.find("NATIVE_MAKEPKG_DEPS = (") else {
        panic!("launch-arch-vm.py missing `NATIVE_MAKEPKG_DEPS = (`");
    };
    let body = &launcher_src[start + "NATIVE_MAKEPKG_DEPS = (".len()..];
    let Some(end) = body.find("\n)") else {
        panic!("unterminated NATIVE_MAKEPKG_DEPS tuple in launch-arch-vm.py");
    };
    for line in body[..end].lines() {
        let code = line.split('#').next().unwrap_or("").trim();
        let trimmed = code.trim_end_matches(',').trim();
        if let Some(pkg) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            deps.insert(pkg);
        }
    }
    deps
}
