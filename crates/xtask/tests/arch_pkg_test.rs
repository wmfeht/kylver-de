//! Hermetic integration tests for Arch Linux packaging (`packaging/arch/*` and `xtask pkg-arch`).
//!
//! Every test runs inside an isolated [`tempfile::TempDir`] without modifying host paths.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Result;
use tempfile::TempDir;
use xtask::fs_ops::{MODE_DATA_FILE, MODE_EXECUTABLE};
use xtask::runner::{BuildRunner, CommandOutcome, SystemctlRunner};
use xtask::{
    ARCH_DEPENDS, ARCH_INSTALL_SCRIPTLET, ARCH_PAM_BACKUP_PATH, ARCH_PKGNAME, ArchPackageSpec,
    ArchSourceMode, ArchToolRunner, BINARIES, EnvPaths, InstallArgs, PkgArchArgs,
    REQUIRED_ARCH_DEPENDS, TaskContext, derive_arch_pkgver, read_workspace_version, run_install,
    run_pkg_arch_with_runner, sha256_file,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("resolve repository root")
}

fn has_git_checkout(root: &Path) -> bool {
    root.join(".git").exists()
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
}

fn assert_bash_syntax_ok(path: &Path) {
    let output = Command::new("bash")
        .arg("-n")
        .arg(path)
        .output()
        .expect("run bash -n");
    assert!(
        output.status.success(),
        "bash -n failed for {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn parse_srcinfo(content: &str) -> BTreeMap<String, Vec<String>> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((key, val)) = trimmed.split_once(" = ") {
            map.entry(key.trim().to_owned())
                .or_default()
                .push(val.trim().to_owned());
        }
    }
    map
}

fn bash_eval_pkgbuild_values(pkgbuild_path: &Path, expr: &str) -> Vec<String> {
    let script = format!("set -euo pipefail; source \"$1\"; {expr}");
    let output = Command::new("bash")
        .arg("-c")
        .arg(&script)
        .arg("--")
        .arg(pkgbuild_path)
        .output()
        .expect("source PKGBUILD in bash");
    assert!(
        output.status.success(),
        "bash evaluation of {} failed: {}",
        pkgbuild_path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("utf8 output")
        .lines()
        .map(str::to_owned)
        .collect()
}

fn list_tar_members(tarball: &Path) -> Vec<String> {
    let output = Command::new("tar")
        .arg("--force-local")
        .arg("-tzf")
        .arg(tarball)
        .output()
        .expect("list tarball members");
    assert!(
        output.status.success(),
        "tar -tzf failed for {}: {}",
        tarball.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("utf8 tar listing")
        .lines()
        .map(str::to_owned)
        .collect()
}

#[derive(Default)]
struct NoopSystemctl;

impl SystemctlRunner for NoopSystemctl {
    fn run_user(&mut self, _args: &[&str]) -> Result<CommandOutcome> {
        Ok(CommandOutcome::ok())
    }
}

#[derive(Default)]
struct NoopBuilder;

impl BuildRunner for NoopBuilder {
    fn build_release(&mut self, _repo_root: &Path, _packages: &[&str]) -> Result<()> {
        Ok(())
    }
}

fn write_executable(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent directory");
    }
    fs::write(path, content).expect("write executable");
    fs::set_permissions(path, fs::Permissions::from_mode(MODE_EXECUTABLE))
        .expect("set executable mode");
}

/// Builds a valid synthetic Arch `.pkg.tar.gz` archive containing the real staged FHS tree,
/// `.PKGINFO`, and optional `.INSTALL` so `verify::run_verify_arch_pkg` exercises real verification.
fn build_synthetic_arch_pkg(dest_archive: &Path, pkgver: &str, pkgrel: u32, include_install: bool) {
    let temp = tempfile::tempdir().expect("tempdir for synthetic pkg");
    let source_bin_dir = temp.path().join("release-bins");
    let stage_dir = temp.path().join("pkgroot");
    fs::create_dir_all(&source_bin_dir).expect("create source bin dir");
    fs::create_dir_all(&stage_dir).expect("create pkgroot");

    for bin in BINARIES {
        write_executable(
            &source_bin_dir.join(bin),
            &format!("#!/usr/bin/env sh\necho '{bin}'\n"),
        );
    }

    let env_paths = EnvPaths::default();
    let mut systemctl = NoopSystemctl;
    let mut builder = NoopBuilder;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut ctx = TaskContext {
        env_paths: &env_paths,
        systemctl: &mut systemctl,
        builder: &mut builder,
        stdout: &mut stdout,
        stderr: &mut stderr,
    };

    run_install(
        &InstallArgs {
            local: false,
            destdir: Some(stage_dir.clone()),
            prefix: Some(PathBuf::from("/usr")),
            dry_run: false,
            skip_build: true,
            bin_dir: None,
            enable_systemd: false,
            source_bin_dir: Some(source_bin_dir),
            repo_root: Some(repo_root()),
        },
        &mut ctx,
    )
    .expect("stage FHS tree for synthetic arch pkg");

    let mut pkginfo = format!(
        "# Generated by arch_pkg_test\n\
         pkgname = {ARCH_PKGNAME}\n\
         pkgbase = {ARCH_PKGNAME}\n\
         pkgver = {pkgver}-{pkgrel}\n\
         pkgdesc = Kylver Wayland Desktop Environment\n\
         arch = x86_64\n\
         license = MIT\n\
         backup = {ARCH_PAM_BACKUP_PATH}\n"
    );
    for dep in ARCH_DEPENDS {
        pkginfo.push_str(&format!("depend = {dep}\n"));
    }
    let pkginfo_path = stage_dir.join(".PKGINFO");
    fs::write(&pkginfo_path, pkginfo).expect("write .PKGINFO");
    fs::set_permissions(&pkginfo_path, fs::Permissions::from_mode(MODE_DATA_FILE))
        .expect("set .PKGINFO mode");

    let mut members = vec![".PKGINFO", "etc", "usr"];
    if include_install {
        let install_src = repo_root()
            .join("packaging/arch")
            .join(ARCH_INSTALL_SCRIPTLET);
        let install_dst = stage_dir.join(".INSTALL");
        fs::copy(&install_src, &install_dst).expect("copy .INSTALL");
        fs::set_permissions(&install_dst, fs::Permissions::from_mode(MODE_DATA_FILE))
            .expect("set .INSTALL mode");
        members.insert(1, ".INSTALL");
    }

    let output = Command::new("tar")
        .arg("--force-local")
        .arg("-czf")
        .arg(dest_archive)
        .arg("-C")
        .arg(&stage_dir)
        .args(&members)
        .output()
        .expect("pack synthetic Arch package");
    assert!(
        output.status.success(),
        "failed packing synthetic Arch package: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[derive(Default)]
struct RecordingArchRunner {
    makepkg_calls: Vec<(PathBuf, Vec<String>)>,
    repo_add_calls: Vec<(PathBuf, Vec<PathBuf>)>,
    emit_pkg_spec: Option<(String, u32, bool)>,
}

impl ArchToolRunner for RecordingArchRunner {
    fn run_makepkg(&mut self, work_dir: &Path, args: &[&str]) -> Result<()> {
        self.makepkg_calls.push((
            work_dir.to_path_buf(),
            args.iter().map(|arg| (*arg).to_owned()).collect(),
        ));
        if let Some((pkgver, pkgrel, include_install)) = &self.emit_pkg_spec {
            let pkg_path = work_dir.join(format!(
                "{ARCH_PKGNAME}-{pkgver}-{pkgrel}-x86_64.pkg.tar.gz"
            ));
            build_synthetic_arch_pkg(&pkg_path, pkgver, *pkgrel, *include_install);
        }
        Ok(())
    }

    fn run_repo_add(&mut self, db_path: &Path, packages: &[PathBuf]) -> Result<()> {
        self.repo_add_calls
            .push((db_path.to_path_buf(), packages.to_vec()));
        Ok(())
    }
}

#[test]
fn canonical_pkgbuild_srcinfo_and_install_scriptlet_have_exact_parity_and_valid_syntax() {
    let root = repo_root();
    let pkgbuild_path = root.join("packaging/arch/PKGBUILD");
    let srcinfo_path = root.join("packaging/arch/.SRCINFO");
    let install_path = root.join("packaging/arch").join(ARCH_INSTALL_SCRIPTLET);

    // 1. Valid bash syntax on both shell files.
    assert_bash_syntax_ok(&pkgbuild_path);
    assert_bash_syntax_ok(&install_path);

    // 2. Checked-in files match ArchPackageSpec::canonical() byte-for-byte.
    let canonical = ArchPackageSpec::canonical();
    let actual_pkgbuild = fs::read_to_string(&pkgbuild_path).expect("read packaging/arch/PKGBUILD");
    let actual_srcinfo = fs::read_to_string(&srcinfo_path).expect("read packaging/arch/.SRCINFO");
    assert_eq!(
        actual_pkgbuild,
        canonical.render_pkgbuild(),
        "packaging/arch/PKGBUILD drifted from ArchPackageSpec::canonical()"
    );
    assert_eq!(
        actual_srcinfo,
        canonical.render_srcinfo(),
        "packaging/arch/.SRCINFO drifted from ArchPackageSpec::canonical()"
    );

    // 3. Canonical pkgver matches root Cargo.toml workspace version.
    let workspace_ver = read_workspace_version(&root).expect("read workspace version");
    assert_eq!(canonical.pkgver, workspace_ver);

    // 4. Bash-evaluated PKGBUILD variables match parsed .SRCINFO 1:1.
    let srcinfo = parse_srcinfo(&actual_srcinfo);
    assert_eq!(
        bash_eval_pkgbuild_values(&pkgbuild_path, "printf '%s\\n' \"$pkgname\""),
        srcinfo["pkgname"]
    );
    assert_eq!(
        bash_eval_pkgbuild_values(&pkgbuild_path, "printf '%s\\n' \"$pkgver\""),
        srcinfo["pkgver"]
    );
    assert_eq!(
        bash_eval_pkgbuild_values(&pkgbuild_path, "printf '%s\\n' \"$pkgrel\""),
        srcinfo["pkgrel"]
    );
    assert_eq!(
        bash_eval_pkgbuild_values(&pkgbuild_path, "printf '%s\\n' \"$pkgdesc\""),
        srcinfo["pkgdesc"]
    );
    assert_eq!(
        bash_eval_pkgbuild_values(&pkgbuild_path, "printf '%s\\n' \"$url\""),
        srcinfo["url"]
    );
    assert_eq!(
        bash_eval_pkgbuild_values(&pkgbuild_path, "printf '%s\\n' \"$install\""),
        srcinfo["install"]
    );
    assert_eq!(
        bash_eval_pkgbuild_values(&pkgbuild_path, "printf '%s\\n' \"${arch[@]}\""),
        srcinfo["arch"]
    );
    assert_eq!(
        bash_eval_pkgbuild_values(&pkgbuild_path, "printf '%s\\n' \"${license[@]}\""),
        srcinfo["license"]
    );
    assert_eq!(
        bash_eval_pkgbuild_values(&pkgbuild_path, "printf '%s\\n' \"${backup[@]}\""),
        srcinfo["backup"]
    );
    assert_eq!(
        bash_eval_pkgbuild_values(&pkgbuild_path, "printf '%s\\n' \"${options[@]}\""),
        srcinfo["options"]
    );
    assert_eq!(
        bash_eval_pkgbuild_values(&pkgbuild_path, "printf '%s\\n' \"${provides[@]}\""),
        srcinfo["provides"]
    );
    assert_eq!(
        bash_eval_pkgbuild_values(&pkgbuild_path, "printf '%s\\n' \"${conflicts[@]}\""),
        srcinfo["conflicts"]
    );
    assert_eq!(
        bash_eval_pkgbuild_values(&pkgbuild_path, "printf '%s\\n' \"${depends[@]}\""),
        srcinfo["depends"]
    );
    assert_eq!(
        bash_eval_pkgbuild_values(&pkgbuild_path, "printf '%s\\n' \"${makedepends[@]}\""),
        srcinfo["makedepends"]
    );
    assert_eq!(
        bash_eval_pkgbuild_values(&pkgbuild_path, "printf '%s\\n' \"${optdepends[@]}\""),
        srcinfo["optdepends"]
    );
    assert_eq!(
        bash_eval_pkgbuild_values(&pkgbuild_path, "printf '%s\\n' \"${source[@]}\""),
        srcinfo["source"]
    );
    assert_eq!(
        bash_eval_pkgbuild_values(&pkgbuild_path, "printf '%s\\n' \"${sha256sums[@]}\""),
        srcinfo["sha256sums"]
    );

    // 5. Every REQUIRED_ARCH_DEPENDS from verify.rs is declared in both PKGBUILD & .SRCINFO.
    for dep in REQUIRED_ARCH_DEPENDS {
        assert!(
            srcinfo["depends"].iter().any(|entry| entry == dep),
            "REQUIRED_ARCH_DEPENDS entry `{dep}` missing from packaging/arch/.SRCINFO"
        );
    }
    assert_eq!(srcinfo["backup"], vec![ARCH_PAM_BACKUP_PATH.to_owned()]);
    assert_eq!(srcinfo["install"], vec![ARCH_INSTALL_SCRIPTLET.to_owned()]);

    // 6. Verify kylver-de.install defines post_install, post_upgrade, post_remove and runs cleanly.
    let scriptlet_check = Command::new("bash")
        .arg("-c")
        .arg(
            "set -euo pipefail; source \"$1\"; \
             post_install 0.1.0-1; \
             post_upgrade 0.1.0-2 0.1.0-1; \
             post_remove 0.1.0-2",
        )
        .arg("--")
        .arg(&install_path)
        .output()
        .expect("run kylver-de.install scriptlet functions");
    assert!(
        scriptlet_check.status.success(),
        "kylver-de.install execution failed: {}",
        String::from_utf8_lossy(&scriptlet_check.stderr)
    );
    let notice = String::from_utf8(scriptlet_check.stdout).expect("utf8 notice");
    for expected_snippet in [
        "kylver --session",
        "seat,video,input",
        "i2c",
        "seatd.service",
        "systemctl --user daemon-reload",
        "/etc/pam.d/kylver-lock",
        "vulkan-virtio",
        "vulkan-swrast",
    ] {
        assert!(
            notice.contains(expected_snippet),
            "kylver-de.install output missing `{expected_snippet}`:\n{notice}"
        );
    }
}

#[test]
fn pkg_arch_dry_run_performs_zero_filesystem_mutations_or_tool_calls() {
    let temp = TempDir::new().expect("tempdir");
    let out_dir = temp.path().join("never-created-stage");
    let mut runner = RecordingArchRunner::default();
    let mut stdout = Vec::new();

    let args = PkgArchArgs {
        out_dir: Some(out_dir.clone()),
        source_mode: ArchSourceMode::Worktree,
        pkgver: Some("0.1.0.r42.g1234abc".to_owned()),
        pkgrel: 1,
        stage_only: false,
        makepkg: true,
        nocheck: true,
        cleanbuild: true,
        syncdeps: true,
        repo_name: Some("kylver-local".to_owned()),
        dry_run: true,
        repo_root: Some(repo_root()),
    };

    run_pkg_arch_with_runner(&args, &EnvPaths::default(), &mut runner, &mut stdout)
        .expect("dry-run must succeed");

    assert!(
        !out_dir.exists(),
        "--dry-run must not create out_dir {}",
        out_dir.display()
    );
    assert!(
        runner.makepkg_calls.is_empty(),
        "--dry-run must not call makepkg"
    );
    assert!(
        runner.repo_add_calls.is_empty(),
        "--dry-run must not call repo-add"
    );

    let text = String::from_utf8(stdout).expect("utf8 dry-run stdout");
    assert!(text.contains("[dry-run]"), "stdout: {text}");
    assert!(text.contains("makepkg --force --noconfirm --syncdeps --nocheck --cleanbuild"));
    assert!(text.contains("verify-arch-pkg"));
    assert!(text.contains("kylver-local.db.tar.gz"));
    assert!(text.contains("no changes were made"));
}

#[test]
fn pkg_arch_rejects_invalid_arguments_before_mutating_disk() {
    let temp = TempDir::new().expect("tempdir");
    let out_dir = temp.path().join("stage");
    let mut runner = RecordingArchRunner::default();

    // Invalid pkgver containing hyphen
    let mut out = Vec::new();
    let err = run_pkg_arch_with_runner(
        &PkgArchArgs {
            out_dir: Some(out_dir.clone()),
            source_mode: ArchSourceMode::Worktree,
            pkgver: Some("0.1.0-alpha".to_owned()),
            pkgrel: 1,
            stage_only: true,
            makepkg: false,
            nocheck: false,
            cleanbuild: false,
            syncdeps: false,
            repo_name: None,
            dry_run: false,
            repo_root: Some(repo_root()),
        },
        &EnvPaths::default(),
        &mut runner,
        &mut out,
    )
    .expect_err("hyphen in pkgver must be rejected");
    assert!(
        err.to_string().contains("invalid Arch pkgver"),
        "err: {err}"
    );
    assert!(!out_dir.exists());

    // Zero pkgrel
    let err = run_pkg_arch_with_runner(
        &PkgArchArgs {
            out_dir: Some(out_dir.clone()),
            source_mode: ArchSourceMode::Worktree,
            pkgver: Some("0.1.0".to_owned()),
            pkgrel: 0,
            stage_only: true,
            makepkg: false,
            nocheck: false,
            cleanbuild: false,
            syncdeps: false,
            repo_name: None,
            dry_run: false,
            repo_root: Some(repo_root()),
        },
        &EnvPaths::default(),
        &mut runner,
        &mut out,
    )
    .expect_err("pkgrel 0 must be rejected");
    assert!(err.to_string().contains("--pkgrel"), "err: {err}");
    assert!(!out_dir.exists());

    // Unsafe repo name
    let err = run_pkg_arch_with_runner(
        &PkgArchArgs {
            out_dir: Some(out_dir.clone()),
            source_mode: ArchSourceMode::Worktree,
            pkgver: Some("0.1.0".to_owned()),
            pkgrel: 1,
            stage_only: true,
            makepkg: false,
            nocheck: false,
            cleanbuild: false,
            syncdeps: false,
            repo_name: Some("../escape".to_owned()),
            dry_run: false,
            repo_root: Some(repo_root()),
        },
        &EnvPaths::default(),
        &mut runner,
        &mut out,
    )
    .expect_err("path traversal repo_name must be rejected");
    assert!(err.to_string().contains("--repo-name"), "err: {err}");
    assert!(!out_dir.exists());

    // out_dir equal to repo_root
    let err = run_pkg_arch_with_runner(
        &PkgArchArgs {
            out_dir: Some(repo_root()),
            source_mode: ArchSourceMode::Worktree,
            pkgver: Some("0.1.0".to_owned()),
            pkgrel: 1,
            stage_only: true,
            makepkg: false,
            nocheck: false,
            cleanbuild: false,
            syncdeps: false,
            repo_name: None,
            dry_run: false,
            repo_root: Some(repo_root()),
        },
        &EnvPaths::default(),
        &mut runner,
        &mut out,
    )
    .expect_err("out_dir == repo_root must be rejected");
    assert!(err.to_string().contains("repository root"), "err: {err}");
}

#[test]
fn pkg_arch_stage_only_real_repo_produces_deterministic_tarball_and_verified_sha256() {
    let root = repo_root();
    if !has_git_checkout(&root) || !git_available() {
        // Inside an extracted release tarball (`makepkg`'s `check()`), `.git` is absent.
        return;
    }

    let derived_ver = derive_arch_pkgver(&root).expect("derive_arch_pkgver on real repo");
    assert!(
        derived_ver.starts_with("0.1.0.r") && derived_ver.contains(".g"),
        "unexpected derived pkgver: {derived_ver}"
    );

    let temp1 = TempDir::new().expect("tempdir 1");
    let out1 = temp1.path().join("arch-stage-1");
    let mut runner1 = RecordingArchRunner::default();
    let mut stdout1 = Vec::new();

    run_pkg_arch_with_runner(
        &PkgArchArgs {
            out_dir: Some(out1.clone()),
            source_mode: ArchSourceMode::Worktree,
            pkgver: None,
            pkgrel: 1,
            stage_only: true,
            makepkg: false,
            nocheck: false,
            cleanbuild: false,
            syncdeps: false,
            repo_name: None,
            dry_run: false,
            repo_root: Some(root.clone()),
        },
        &EnvPaths::default(),
        &mut runner1,
        &mut stdout1,
    )
    .expect("stage-only on real repo must succeed");

    let tarball = out1.join(format!("{ARCH_PKGNAME}-{derived_ver}.tar.gz"));
    let pkgbuild = out1.join("PKGBUILD");
    let srcinfo = out1.join(".SRCINFO");
    let install_scriptlet = out1.join(ARCH_INSTALL_SCRIPTLET);

    assert!(
        tarball.is_file(),
        "tarball must exist: {}",
        tarball.display()
    );
    assert!(pkgbuild.is_file(), "PKGBUILD must exist");
    assert!(srcinfo.is_file(), ".SRCINFO must exist");
    assert!(install_scriptlet.is_file(), "kylver-de.install must exist");

    // Verify tarball contents and exclusions.
    let members = list_tar_members(&tarball);
    let prefix = format!("{ARCH_PKGNAME}-{derived_ver}/");
    assert!(
        members.iter().any(|m| m == &format!("{prefix}Cargo.toml")),
        "tarball must contain {prefix}Cargo.toml"
    );
    assert!(
        members
            .iter()
            .any(|m| m == &format!("{prefix}data/pam/kylver-lock")),
        "tarball must contain {prefix}data/pam/kylver-lock"
    );
    assert!(
        !members
            .iter()
            .any(|m| m.starts_with(&format!("{prefix}.git/")) || m == &format!("{prefix}.git")),
        "tarball must exclude .git/"
    );
    assert!(
        !members
            .iter()
            .any(|m| m.starts_with(&format!("{prefix}target/")) || m == &format!("{prefix}target")),
        "tarball must exclude target/"
    );

    // Verify pure-Rust SHA-256 matches both staged PKGBUILD and .SRCINFO (and system sha256sum).
    let actual_sha = sha256_file(&tarball).expect("compute tarball sha256");
    let pkgbuild_sums = bash_eval_pkgbuild_values(&pkgbuild, "printf '%s\\n' \"${sha256sums[@]}\"");
    assert_eq!(pkgbuild_sums, vec![actual_sha.clone()]);

    let parsed_srcinfo =
        parse_srcinfo(&fs::read_to_string(&srcinfo).expect("read staged .SRCINFO"));
    assert_eq!(parsed_srcinfo["sha256sums"], vec![actual_sha.clone()]);
    assert_eq!(
        parsed_srcinfo["source"],
        vec![format!("{ARCH_PKGNAME}-{derived_ver}.tar.gz")]
    );
    assert_eq!(parsed_srcinfo["pkgver"], vec![derived_ver.clone()]);

    if let Ok(sum_out) = Command::new("sha256sum").arg(&tarball).output()
        && sum_out.status.success()
    {
        let sys_hex = String::from_utf8_lossy(&sum_out.stdout)
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_owned();
        assert_eq!(
            actual_sha, sys_hex,
            "pure-Rust SHA-256 must match system sha256sum"
        );
    }

    // Valid bash syntax on staged PKGBUILD & install scriptlet.
    assert_bash_syntax_ok(&pkgbuild);
    assert_bash_syntax_ok(&install_scriptlet);

    // Determinism check: staging again into a fresh directory yields the exact same SHA-256.
    let temp2 = TempDir::new().expect("tempdir 2");
    let out2 = temp2.path().join("arch-stage-2");
    let mut runner2 = RecordingArchRunner::default();
    let mut stdout2 = Vec::new();
    run_pkg_arch_with_runner(
        &PkgArchArgs {
            out_dir: Some(out2.clone()),
            source_mode: ArchSourceMode::Worktree,
            pkgver: Some(derived_ver.clone()),
            pkgrel: 1,
            stage_only: true,
            makepkg: false,
            nocheck: false,
            cleanbuild: false,
            syncdeps: false,
            repo_name: None,
            dry_run: false,
            repo_root: Some(root.clone()),
        },
        &EnvPaths::default(),
        &mut runner2,
        &mut stdout2,
    )
    .expect("second stage-only run must succeed");
    let second_sha = sha256_file(&out2.join(format!("{ARCH_PKGNAME}-{derived_ver}.tar.gz")))
        .expect("compute second tarball sha256");
    assert_eq!(
        actual_sha, second_sha,
        "worktree tarball must be deterministic"
    );

    // Also smoke-test `--source-mode git-archive`.
    let temp3 = TempDir::new().expect("tempdir 3");
    let out3 = temp3.path().join("arch-stage-git-archive");
    let mut runner3 = RecordingArchRunner::default();
    let mut stdout3 = Vec::new();
    run_pkg_arch_with_runner(
        &PkgArchArgs {
            out_dir: Some(out3.clone()),
            source_mode: ArchSourceMode::GitArchive,
            pkgver: Some("0.1.0.r1.gabcdef1".to_owned()),
            pkgrel: 2,
            stage_only: true,
            makepkg: false,
            nocheck: false,
            cleanbuild: false,
            syncdeps: false,
            repo_name: None,
            dry_run: false,
            repo_root: Some(root),
        },
        &EnvPaths::default(),
        &mut runner3,
        &mut stdout3,
    )
    .expect("git-archive stage-only must succeed");
    let git_tarball = out3.join(format!("{ARCH_PKGNAME}-0.1.0.r1.gabcdef1.tar.gz"));
    let git_members = list_tar_members(&git_tarball);
    assert!(
        git_members
            .iter()
            .any(|m| m == &format!("{ARCH_PKGNAME}-0.1.0.r1.gabcdef1/Cargo.toml"))
    );
}

#[test]
fn pkg_arch_mocked_makepkg_verifies_emitted_archive_and_runs_repo_add() {
    let root = repo_root();
    if !has_git_checkout(&root) || !git_available() {
        return;
    }

    let temp = TempDir::new().expect("tempdir");
    let out_dir = temp.path().join("arch-build");
    let pkgver = "0.1.0.r77.gdeadbee".to_owned();
    let pkgrel = 1;

    let mut runner = RecordingArchRunner {
        emit_pkg_spec: Some((pkgver.clone(), pkgrel, true)),
        ..RecordingArchRunner::default()
    };
    let mut stdout = Vec::new();

    run_pkg_arch_with_runner(
        &PkgArchArgs {
            out_dir: Some(out_dir.clone()),
            source_mode: ArchSourceMode::Worktree,
            pkgver: Some(pkgver.clone()),
            pkgrel,
            stage_only: false,
            makepkg: true,
            nocheck: true,
            cleanbuild: true,
            syncdeps: false,
            repo_name: Some("kylver-local".to_owned()),
            dry_run: false,
            repo_root: Some(root.clone()),
        },
        &EnvPaths::default(),
        &mut runner,
        &mut stdout,
    )
    .expect("mocked makepkg + verify_arch_pkg + repo-add flow must pass");

    assert_eq!(runner.makepkg_calls.len(), 1);
    assert_eq!(runner.makepkg_calls[0].0, out_dir);
    assert_eq!(
        runner.makepkg_calls[0].1,
        vec![
            "--force".to_owned(),
            "--noconfirm".to_owned(),
            "--nocheck".to_owned(),
            "--cleanbuild".to_owned(),
        ]
    );

    let expected_pkg = out_dir.join(format!(
        "{ARCH_PKGNAME}-{pkgver}-{pkgrel}-x86_64.pkg.tar.gz"
    ));
    let expected_db = out_dir.join("kylver-local.db.tar.gz");
    assert_eq!(runner.repo_add_calls.len(), 1);
    assert_eq!(runner.repo_add_calls[0].0, expected_db);
    assert_eq!(runner.repo_add_calls[0].1, vec![expected_pkg.clone()]);

    let log = String::from_utf8(stdout).expect("utf8 stdout");
    assert!(
        log.contains("Arch package verification passed"),
        "expected verify_arch_pkg summary in stdout:\n{log}"
    );

    // Calling again with `--repo-name` WITHOUT `--makepkg` picks up the existing built archive.
    let mut repo_only_runner = RecordingArchRunner::default();
    let mut repo_only_out = Vec::new();
    run_pkg_arch_with_runner(
        &PkgArchArgs {
            out_dir: Some(out_dir.clone()),
            source_mode: ArchSourceMode::Worktree,
            pkgver: Some(pkgver.clone()),
            pkgrel,
            stage_only: true,
            makepkg: false,
            nocheck: false,
            cleanbuild: false,
            syncdeps: false,
            repo_name: Some("kylver-local".to_owned()),
            dry_run: false,
            repo_root: Some(root.clone()),
        },
        &EnvPaths::default(),
        &mut repo_only_runner,
        &mut repo_only_out,
    )
    .expect("--repo-name with existing package in out_dir must invoke repo-add");
    assert!(repo_only_runner.makepkg_calls.is_empty());
    assert_eq!(repo_only_runner.repo_add_calls.len(), 1);
    assert_eq!(repo_only_runner.repo_add_calls[0].0, expected_db);
    assert_eq!(repo_only_runner.repo_add_calls[0].1, vec![expected_pkg]);

    // Defective package (missing `.INSTALL`) must fail verification BEFORE `repo-add` runs!
    let bad_dir = temp.path().join("arch-build-bad");
    let mut bad_runner = RecordingArchRunner {
        emit_pkg_spec: Some((pkgver.clone(), pkgrel, false)),
        ..RecordingArchRunner::default()
    };
    let mut bad_out = Vec::new();
    let err = run_pkg_arch_with_runner(
        &PkgArchArgs {
            out_dir: Some(bad_dir),
            source_mode: ArchSourceMode::Worktree,
            pkgver: Some(pkgver),
            pkgrel,
            stage_only: false,
            makepkg: true,
            nocheck: false,
            cleanbuild: false,
            syncdeps: false,
            repo_name: Some("kylver-local".to_owned()),
            dry_run: false,
            repo_root: Some(root),
        },
        &EnvPaths::default(),
        &mut bad_runner,
        &mut bad_out,
    )
    .expect_err("defective package missing .INSTALL must fail verification");
    assert!(err.to_string().contains(".INSTALL"), "err: {err}");
    assert!(
        bad_runner.repo_add_calls.is_empty(),
        "repo-add must not be called when verify_arch_pkg fails"
    );
}

#[test]
fn pkg_arch_worktree_excludes_nested_out_dir_even_when_unignored_and_rerun() {
    if !git_available() {
        return;
    }

    let temp = TempDir::new().expect("tempdir");
    let fake_repo = temp.path().join("repo");
    fs::create_dir_all(fake_repo.join("packaging/arch")).expect("create packaging/arch");
    fs::create_dir_all(fake_repo.join("target/debug")).expect("create target/debug");
    fs::write(
        fake_repo.join("Cargo.toml"),
        "[workspace.package]\nversion = \"0.1.0\"\n",
    )
    .expect("write Cargo.toml");
    fs::write(fake_repo.join(".gitignore"), "ignored.log\n").expect("write .gitignore");
    fs::write(fake_repo.join("ignored.log"), "secret\n").expect("write ignored.log");
    fs::write(fake_repo.join("target/debug/bin"), "bin\n").expect("write target file");
    fs::write(
        fake_repo
            .join("packaging/arch")
            .join(ARCH_INSTALL_SCRIPTLET),
        "post_install() { :; }\n",
    )
    .expect("write install scriptlet");

    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .arg("-C")
            .arg(&fake_repo)
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init", "-q"]);
    run_git(&["config", "user.email", "test@example.com"]);
    run_git(&["config", "user.name", "Test"]);
    run_git(&[
        "add",
        "Cargo.toml",
        ".gitignore",
        "packaging/arch/kylver-de.install",
    ]);
    run_git(&["commit", "-q", "-m", "initial"]);

    // Add a non-ignored untracked file that MUST be included in worktree mode.
    fs::write(fake_repo.join("extra.txt"), "hello\n").expect("write untracked file");

    // Stage into an UNIGNORED directory inside the repo twice; the second run must still exclude
    // `custom-stage/` and produce the exact same tarball SHA-256!
    let nested_out = fake_repo.join("custom-stage");
    let mut runner = RecordingArchRunner::default();
    let mut out = Vec::new();
    let args = PkgArchArgs {
        out_dir: Some(nested_out.clone()),
        source_mode: ArchSourceMode::Worktree,
        pkgver: None,
        pkgrel: 1,
        stage_only: true,
        makepkg: false,
        nocheck: false,
        cleanbuild: false,
        syncdeps: false,
        repo_name: None,
        dry_run: false,
        repo_root: Some(fake_repo.clone()),
    };

    run_pkg_arch_with_runner(&args, &EnvPaths::default(), &mut runner, &mut out)
        .expect("first nested stage");
    let pkgver = derive_arch_pkgver(&fake_repo).expect("derive pkgver");
    let tarball = nested_out.join(format!("{ARCH_PKGNAME}-{pkgver}.tar.gz"));
    let first_sha = sha256_file(&tarball).expect("first sha");

    run_pkg_arch_with_runner(&args, &EnvPaths::default(), &mut runner, &mut out)
        .expect("second nested stage");
    let second_sha = sha256_file(&tarball).expect("second sha");
    assert_eq!(
        first_sha, second_sha,
        "nested out_dir must be excluded on rerun"
    );

    let members = list_tar_members(&tarball);
    let prefix = format!("{ARCH_PKGNAME}-{pkgver}/");
    assert!(members.iter().any(|m| m == &format!("{prefix}extra.txt")));
    assert!(members.iter().any(|m| m == &format!("{prefix}.gitignore")));
    assert!(!members.iter().any(|m| m.contains("ignored.log")));
    assert!(
        !members
            .iter()
            .any(|m| m.starts_with(&format!("{prefix}target/")))
    );
    assert!(
        !members
            .iter()
            .any(|m| m.starts_with(&format!("{prefix}custom-stage")))
    );
    assert!(
        !members
            .iter()
            .any(|m| m == &format!("{prefix}.git") || m.starts_with(&format!("{prefix}.git/")))
    );
}

#[test]
fn pkg_arch_repo_name_without_makepkg_rejects_broken_existing_pkg_and_ignores_unrelated_files() {
    let root = repo_root();
    if !has_git_checkout(&root) || !git_available() {
        return;
    }

    let temp = TempDir::new().expect("tempdir");
    let out_dir = temp.path().join("repo-only-verify");
    fs::create_dir_all(&out_dir).expect("create out_dir");

    let pkgver = "0.1.0.r88.g1234567".to_owned();
    let pkgrel = 1;

    // Place a broken `kylver-de` archive (missing `.INSTALL`) into `out_dir`; `--repo-name`
    // without `--makepkg` MUST reject it via `verify_arch_pkg` before `repo-add` is invoked.
    let broken_pkg = out_dir.join(format!(
        "{ARCH_PKGNAME}-{pkgver}-{pkgrel}-x86_64.pkg.tar.gz"
    ));
    build_synthetic_arch_pkg(&broken_pkg, &pkgver, pkgrel, false);

    let mut runner = RecordingArchRunner::default();
    let mut out = Vec::new();
    let err = run_pkg_arch_with_runner(
        &PkgArchArgs {
            out_dir: Some(out_dir.clone()),
            source_mode: ArchSourceMode::Worktree,
            pkgver: Some(pkgver.clone()),
            pkgrel,
            stage_only: true,
            makepkg: false,
            nocheck: false,
            cleanbuild: false,
            syncdeps: false,
            repo_name: Some("kylver-local".to_owned()),
            dry_run: false,
            repo_root: Some(root.clone()),
        },
        &EnvPaths::default(),
        &mut runner,
        &mut out,
    )
    .expect_err("broken existing package must fail verify_arch_pkg before repo-add");
    assert!(err.to_string().contains(".INSTALL"), "err: {err}");
    assert!(
        runner.repo_add_calls.is_empty(),
        "repo-add must not be called for an unverified/broken existing package"
    );

    // Replace with a valid package alongside unrelated/decoy files (`kylver-de-git-*`,
    // `kylver-de-debug-*`, `.sig`, malformed `-x86_64-extra.pkg.tar.gz`) AND a stale different
    // PKGEXT archive (`*.pkg.tar.zst`) for the same version-release.
    fs::remove_file(&broken_pkg).expect("remove broken pkg");
    let stale_zst = out_dir.join(format!(
        "{ARCH_PKGNAME}-{pkgver}-{pkgrel}-x86_64.pkg.tar.zst"
    ));
    fs::write(&stale_zst, b"stale-corrupt-zst").expect("write stale zst");

    let decoys = [
        out_dir.join(format!(
            "{ARCH_PKGNAME}-git-{pkgver}-{pkgrel}-x86_64.pkg.tar.gz"
        )),
        out_dir.join(format!(
            "{ARCH_PKGNAME}-debug-{pkgver}-{pkgrel}-x86_64.pkg.tar.gz"
        )),
        out_dir.join(format!(
            "{ARCH_PKGNAME}-{pkgver}-{pkgrel}-x86_64.pkg.tar.gz.sig"
        )),
        out_dir.join(format!(
            "{ARCH_PKGNAME}-{pkgver}-{pkgrel}-x86_64-extra.pkg.tar.gz"
        )),
    ];
    for decoy in &decoys {
        fs::write(decoy, b"not-a-valid-kylver-de-pkg").expect("write decoy file");
    }

    // Running `--makepkg --repo-name kylver-local` must clean up `stale_zst` before invoking
    // `makepkg`, ignore all 4 decoy files, verify the single freshly built `.pkg.tar.gz`, and
    // pass ONLY that archive to `repo-add`.
    let mut build_runner = RecordingArchRunner {
        emit_pkg_spec: Some((pkgver.clone(), pkgrel, true)),
        ..RecordingArchRunner::default()
    };
    let mut build_out = Vec::new();
    run_pkg_arch_with_runner(
        &PkgArchArgs {
            out_dir: Some(out_dir.clone()),
            source_mode: ArchSourceMode::Worktree,
            pkgver: Some(pkgver.clone()),
            pkgrel,
            stage_only: false,
            makepkg: true,
            nocheck: false,
            cleanbuild: false,
            syncdeps: false,
            repo_name: Some("kylver-local".to_owned()),
            dry_run: false,
            repo_root: Some(root),
        },
        &EnvPaths::default(),
        &mut build_runner,
        &mut build_out,
    )
    .expect("makepkg must clean stale PKGEXT archive and ignore decoy filenames");

    assert!(
        !stale_zst.exists(),
        "stale different-PKGEXT archive must be removed before makepkg"
    );
    let expected_pkg = out_dir.join(format!(
        "{ARCH_PKGNAME}-{pkgver}-{pkgrel}-x86_64.pkg.tar.gz"
    ));
    assert_eq!(build_runner.repo_add_calls.len(), 1);
    assert_eq!(build_runner.repo_add_calls[0].1, vec![expected_pkg]);
    for decoy in &decoys {
        assert!(decoy.exists(), "unrelated decoy files must not be deleted");
    }
}

#[test]
fn xtask_cli_git_archive_with_relative_out_dir_from_different_cwd_writes_to_caller_cwd() {
    let root = repo_root();
    if !has_git_checkout(&root) || !git_available() {
        return;
    }

    let caller_temp = TempDir::new().expect("caller cwd tempdir");
    let rel_out = Path::new("rel-arch-stage");
    let expected_out = caller_temp.path().join(rel_out);
    let pkgver = "0.1.0.r12.gabcdef1";

    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .current_dir(caller_temp.path())
        .args([
            "pkg-arch",
            "--stage-only",
            "--source-mode",
            "git-archive",
            "--pkgver",
            pkgver,
            "--out-dir",
        ])
        .arg(rel_out)
        .arg("--repo-root")
        .arg(&root)
        .output()
        .expect("run xtask pkg-arch --source-mode git-archive with relative --out-dir");

    assert!(
        output.status.success(),
        "CLI git-archive with relative --out-dir failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let tarball = expected_out.join(format!("{ARCH_PKGNAME}-{pkgver}.tar.gz"));
    assert!(
        tarball.is_file(),
        "expected tarball under caller cwd at {}",
        tarball.display()
    );
    assert!(expected_out.join("PKGBUILD").is_file());
    assert!(expected_out.join(".SRCINFO").is_file());
    assert!(expected_out.join(ARCH_INSTALL_SCRIPTLET).is_file());
    assert!(
        !root.join(rel_out).exists(),
        "relative --out-dir must not be resolved inside repo_root"
    );

    let members = list_tar_members(&tarball);
    assert!(
        members
            .iter()
            .any(|m| m == &format!("{ARCH_PKGNAME}-{pkgver}/Cargo.toml"))
    );
}

#[test]
fn xtask_cli_pkg_arch_dry_run_and_help_succeed() {
    let temp = TempDir::new().expect("tempdir");
    let out_dir = temp.path().join("cli-dry-run");

    let help = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .args(["pkg-arch", "--help"])
        .output()
        .expect("run xtask pkg-arch --help");
    assert!(
        help.status.success(),
        "xtask pkg-arch --help failed: {}",
        String::from_utf8_lossy(&help.stderr)
    );
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("--stage-only"));
    assert!(help_text.contains("--makepkg"));
    assert!(help_text.contains("--repo-name"));
    assert!(help_text.contains("--source-mode"));

    let dry = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .args([
            "pkg-arch",
            "--stage-only",
            "--dry-run",
            "--pkgver",
            "0.1.0.r10.gabcdef1",
            "--out-dir",
        ])
        .arg(&out_dir)
        .arg("--repo-root")
        .arg(repo_root())
        .output()
        .expect("run xtask pkg-arch --dry-run");
    assert!(
        dry.status.success(),
        "xtask pkg-arch --dry-run failed: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    assert!(!out_dir.exists(), "CLI --dry-run must not create out_dir");
}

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

#[test]
fn arch_container_and_qemu_scripts_are_executable_valid_bash_and_safe_in_dry_run() {
    let root = repo_root();
    let arch_dir = root.join("packaging/arch");

    let mut discovered_scripts = Vec::new();
    collect_shell_scripts_recursively(&arch_dir, &mut discovered_scripts);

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

    // Dry-run checks with zero filesystem side effects.
    let temp = TempDir::new().expect("tempdir for script dry-runs");

    let dry_out_dir = temp.path().join("container-dry-out");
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

    let fake_image = temp.path().join("arch-test.qcow2");
    let fake_repo = temp.path().join("repo");
    let fake_serial = temp.path().join("serial.log");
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

    // Regression: relative CARGO_TARGET_DIR must resolve to an absolute `/work` bind-mount path.
    let rel_target_dry = Command::new(arch_dir.join("build-arch-pkg.sh"))
        .current_dir(temp.path())
        .env("CARGO_TARGET_DIR", "rel-target")
        .arg("--dry-run")
        .output()
        .expect("run build-arch-pkg.sh with relative CARGO_TARGET_DIR");
    assert!(
        rel_target_dry.status.success(),
        "build-arch-pkg.sh --dry-run with relative CARGO_TARGET_DIR failed: {}",
        String::from_utf8_lossy(&rel_target_dry.stderr)
    );
    let expected_abs_mount = format!("-v {}/rel-target/arch-pkg:/work:", temp.path().display());
    let rel_target_stdout = String::from_utf8_lossy(&rel_target_dry.stdout);
    assert!(
        rel_target_stdout.contains(&expected_abs_mount),
        "expected absolute /work bind-mount `{expected_abs_mount}` in:\n{rel_target_stdout}"
    );
    assert!(
        rel_target_stdout.contains("verify-arch-pkg"),
        "expected verify-arch-pkg before repo-add in:\n{rel_target_stdout}"
    );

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

#[test]
fn arch_dockerfile_qemu_templates_and_mise_container_task_stay_in_sync() {
    let root = repo_root();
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
    assert!(
        !dockerfile.contains("groupmod -n"),
        "Dockerfile.arch-builder must never rename an existing system group"
    );
    assert!(
        !dockerfile.contains("rust_pkgs=(rust cargo)"),
        "Dockerfile.arch-builder should install `rust` directly without virtual `cargo`"
    );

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

    let launcher = root.join("packaging/arch/qemu/launch-arch-vm.py");
    assert!(launcher.is_file(), "missing {}", launcher.display());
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
