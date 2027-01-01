// SPDX-License-Identifier: MIT

mod install_checks;

use fixture::{RecordingBuilder, RecordingSystemctl, Sandbox, write_executable, write_file};
use install_checks::{
    assert_absent, assert_contains, assert_files, fixture, local, package, repo_root, snapshot_tree,
};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use xtask::InstallArgs;

#[test]
fn dry_run_install_and_uninstall_make_zero_fs_changes_and_zero_systemctl_calls() {
    let sb = Sandbox::new();
    write_file(&sb.config_home.join("kylver/shell.toml"), "# user config\n");
    write_file(
        &sb.data_home.join("kylver/extensions/stale.ext/init.luau"),
        "-- stale\n",
    );

    let before = snapshot_tree(&sb.root);
    let mut systemctl = RecordingSystemctl::default();
    let mut builder = RecordingBuilder::default();

    let check_dry_run = |stderr: &str, systemctl: &RecordingSystemctl| {
        assert!(stderr.is_empty());
        assert_eq!(snapshot_tree(&sb.root), before);
        assert!(systemctl.calls.is_empty());
    };
    // 1. Local install --dry-run (even without --skip-build, builder must not run)
    let mut local_args = sb.local_install_args();
    local_args.dry_run = true;
    local_args.skip_build = false;
    local_args.enable_systemd = true;
    let (stdout, stderr) = sb
        .run_install_captured(&local_args, &mut systemctl, &mut builder)
        .expect("local install --dry-run");
    local::install_preview(&stdout);
    check_dry_run(&stderr, &systemctl);
    assert!(builder.calls.is_empty());

    // 2. Destdir install --dry-run
    let destdir_args = InstallArgs {
        destdir: Some(sb.root.join("pkgdir")),
        prefix: Some(PathBuf::from("/usr")),
        dry_run: true,
        skip_build: true,
        source_bin_dir: Some(sb.source_bin_dir.clone()),
        repo_root: Some(repo_root()),
        ..InstallArgs::default()
    };
    let (stdout, stderr) = sb
        .run_install_captured(&destdir_args, &mut systemctl, &mut builder)
        .expect("destdir install --dry-run");
    package::install_preview(&stdout);
    check_dry_run(&stderr, &systemctl);
    assert!(builder.calls.is_empty());

    // 3. Uninstall --dry-run --purge-config
    let mut uninstall_args = sb.local_uninstall_args();
    uninstall_args.dry_run = true;
    uninstall_args.purge_config = true;
    let (stdout, stderr) = sb
        .run_uninstall_captured(&uninstall_args, &mut systemctl)
        .expect("uninstall --dry-run");
    local::uninstall_preview(&stdout);
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    assert_eq!(systemctl.calls, vec![vec!["is-active", "kylver.service"]]);
}

#[test]
fn local_install_is_idempotent_cleans_stale_assets_and_preserves_user_config() {
    let sb = Sandbox::new();

    // Seed stale bundled extension & layout that must vanish after atomic swap.
    write_file(
        &sb.data_home
            .join("kylver/extensions/stale.removed/init.luau"),
        "-- stale extension\n",
    );
    write_file(
        &sb.data_home.join("kylver/layouts/stale.layout/layout.luau"),
        "-- stale layout\n",
    );

    // Seed user config & user override extension under `~/.config/kylver/` that must NEVER be touched.
    let user_theme = sb.config_home.join("kylver/theme.toml");
    let user_input = sb.config_home.join("kylver/input.toml");
    let user_ext = sb
        .config_home
        .join("kylver/extensions/user.custom/init.luau");
    write_file(&user_theme, "name = \"user-custom\"\n");
    write_file(&user_input, "[keyboard]\nlayout = \"de\"\n");
    write_file(&user_ext, "-- user override\nreturn {}\n");

    let mut systemctl = RecordingSystemctl::default();
    let mut builder = RecordingBuilder::default();
    let mut args = sb.local_install_args();
    args.enable_systemd = true;

    // First install
    let (stdout, stderr) = sb
        .run_install_captured(&args, &mut systemctl, &mut builder)
        .expect("first local install");
    assert_contains(
        &stdout,
        &[
            "/usr/share/wayland-sessions/kylver.desktop",
            "/etc/pam.d/kylver-lock",
            "/etc/pam.d/login",
        ],
    );
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");

    local::binaries(&sb);
    local::assets(&sb);
    local::desktop(&sb);
    local::units(&sb);
    local::activation(&sb);
    local::portal(&sb);
    // User config completely untouched (including user input.toml)
    assert_eq!(
        fs::read_to_string(&user_theme).expect("read user theme"),
        "name = \"user-custom\"\n"
    );
    assert_eq!(
        fs::read_to_string(&user_input).expect("read user input.toml"),
        "[keyboard]\nlayout = \"de\"\n"
    );
    assert_eq!(
        fs::read_to_string(&user_ext).expect("read user ext"),
        "-- user override\nreturn {}\n"
    );

    local::enabled(&systemctl);

    // Idempotent second run produces identical filesystem state
    let after_first = snapshot_tree(&sb.root);
    systemctl.calls.clear();
    let (_stdout2, stderr2) = sb
        .run_install_captured(&args, &mut systemctl, &mut builder)
        .expect("second idempotent local install");
    assert!(
        stderr2.is_empty(),
        "unexpected stderr on second run: {stderr2}"
    );
    assert_eq!(snapshot_tree(&sb.root), after_first);
}

#[test]
fn spaces_percent_quotes_and_unmanaged_file_protection_work_correctly() {
    let sb = Sandbox::with_dir_names(r#"my o'brien "bin" 100%"#, "my share data %dir");

    // Seed unmanaged user unit (regular file), unmanaged D-Bus file (regular file), unmanaged
    // portal config file, and unmanaged symlink at another unit path — all must survive install
    // AND uninstall untouched.
    let unit_dir = sb.config_home.join("systemd/user");
    let assert_unmanaged_preserved = fixture::seed_unmanaged(&sb, &unit_dir);
    let mut systemctl = RecordingSystemctl::default();
    let mut builder = RecordingBuilder::default();
    let args = sb.local_install_args();

    let (_stdout, stderr) = sb
        .run_install_captured(&args, &mut systemctl, &mut builder)
        .expect("install with special chars and unmanaged files");

    // Warnings emitted for all unmanaged paths
    assert!(
        stderr.contains("refusing to overwrite unmanaged user file"),
        "expected unmanaged-file warning in stderr, got: {stderr}"
    );
    assert!(
        stderr.contains("kylver-portals.conf"),
        "expected unmanaged portal config warning in stderr, got: {stderr}"
    );

    assert_unmanaged_preserved();
    local::quoted_units(&sb, &unit_dir);
    let (notif_dbus, portal_dbus) = local::quoted_activation(&sb);
    // Managed kylver.portal installed alongside preserved unmanaged kylver-portals.conf
    let managed_portal_desc = sb
        .data_home
        .join("xdg-desktop-portal/portals/kylver.portal");
    assert!(managed_portal_desc.is_file());

    local::quoted_desktop(&sb);
    // Uninstall removes managed files while leaving all four unmanaged files untouched!
    let (_u_stdout, u_stderr) = sb
        .run_uninstall_captured(&sb.local_uninstall_args(), &mut systemctl)
        .expect("uninstall preserving unmanaged files");
    assert!(u_stderr.contains("preserving unmanaged user file"));
    assert_unmanaged_preserved();
    assert_absent(
        &unit_dir,
        &["kylver-shell.service", "xdg-desktop-portal-kylver.service"],
    );
    assert!(!notif_dbus.exists());
    assert!(!portal_dbus.exists());
    assert!(!managed_portal_desc.exists());
}

#[test]
fn destdir_packaging_installs_exact_fhs_tree_without_touching_systemd_or_leaking_destdir() {
    let sb = Sandbox::new();
    let pkgdir = sb.root.join("pkgdir");
    let mut systemctl = RecordingSystemctl::default();
    let mut builder = RecordingBuilder::default();

    let args = InstallArgs {
        destdir: Some(pkgdir.clone()),
        prefix: Some(PathBuf::from("/usr")),
        skip_build: true,
        source_bin_dir: Some(sb.source_bin_dir.clone()),
        repo_root: Some(repo_root()),
        ..InstallArgs::default()
    };

    let (_stdout, stderr) = sb
        .run_install_captured(&args, &mut systemctl, &mut builder)
        .expect("destdir install");
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    assert!(
        systemctl.calls.is_empty(),
        "--destdir must never invoke systemctl, got: {:?}",
        systemctl.calls
    );

    package::binaries(&pkgdir);
    package::assets(&pkgdir);
    package::extensions(&pkgdir);
    package::desktop(&pkgdir);
    package::units(&pkgdir);
    package::activation(&pkgdir);
    package::portal(&pkgdir);
    package::pam(&pkgdir);
    // 8. Custom prefix (/usr/local) renders /usr/local/bin/* runtime paths while keeping
    //    /etc/pam.d/kylver-lock under <destdir>/etc/pam.d/
    let pkgdir_local = sb.root.join("pkgdir-local");
    let custom_args = InstallArgs {
        destdir: Some(pkgdir_local.clone()),
        prefix: Some(PathBuf::from("/usr/local")),
        ..args
    };
    sb.run_install_captured(&custom_args, &mut systemctl, &mut builder)
        .expect("destdir install with /usr/local prefix");
    package::custom_prefix(&pkgdir_local);
}

#[test]
fn uninstall_preserves_user_config_by_default_and_purges_only_with_flag() {
    let sb = Sandbox::new();
    let user_config_file = sb.config_home.join("kylver/shell.toml");
    write_file(&user_config_file, "[bar]\nposition = \"top\"\n");

    let mut systemctl = RecordingSystemctl::default();
    let mut builder = RecordingBuilder::default();
    sb.run_install_captured(&sb.local_install_args(), &mut systemctl, &mut builder)
        .expect("install before uninstall");

    // 1. Default uninstall preserves ~/.config/kylver/
    systemctl.calls.clear();
    let (stdout, stderr) = sb
        .run_uninstall_captured(&sb.local_uninstall_args(), &mut systemctl)
        .expect("default uninstall");
    assert!(stdout.contains("Preserving user config directory"));
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");

    local::removed(&sb);
    assert!(
        user_config_file.is_file(),
        "default uninstall must preserve user config"
    );
    local::stopped_checked(&systemctl);

    // 2. Re-install then uninstall --purge-config removes ~/.config/kylver/
    sb.run_install_captured(&sb.local_install_args(), &mut systemctl, &mut builder)
        .expect("re-install before purge");
    let mut purge_args = sb.local_uninstall_args();
    purge_args.purge_config = true;
    sb.run_uninstall_captured(&purge_args, &mut systemctl)
        .expect("uninstall --purge-config");
    assert!(
        !sb.config_home.join("kylver").exists(),
        "--purge-config must remove user config directory"
    );
}

#[test]
fn preflight_validation_fails_without_mutating_disk_when_binary_is_missing() {
    let sb = Sandbox::new();
    fs::remove_file(sb.source_bin_dir.join("kylver-portal")).expect("remove kylver-portal dummy");

    let before = snapshot_tree(&sb.root);
    let mut systemctl = RecordingSystemctl::default();
    let mut builder = RecordingBuilder::default();

    let err = sb
        .run_install_captured(&sb.local_install_args(), &mut systemctl, &mut builder)
        .expect_err("missing binary should fail preflight");
    assert!(err.to_string().contains("kylver-portal"));
    assert_eq!(
        snapshot_tree(&sb.root),
        before,
        "preflight failure must leave filesystem completely untouched"
    );
    assert!(systemctl.calls.is_empty());
}

#[test]
fn cli_binary_end_to_end_local_install_and_uninstall_with_hermetic_systemctl_stub() {
    let sb = Sandbox::new();
    let fake_path = sb.root.join("fake-path");
    let log_file = sb.root.join("systemctl.log");
    write_executable(
        &fake_path.join("systemctl"),
        &format!(
            "#!/bin/sh\nprintf 'systemctl %s\\n' \"$*\" >> '{}'\nexit 0\n",
            log_file.display()
        ),
    );

    let xtask_bin = env!("CARGO_BIN_EXE_xtask");

    // 1. CLI install --local --skip-build
    let install_out = Command::new(xtask_bin)
        .args([
            "install",
            "--local",
            "--skip-build",
            "--bin-dir",
            sb.bin_dir.to_str().expect("utf8 bin_dir"),
        ])
        .env("PATH", &fake_path)
        .env("HOME", &sb.home)
        .env("XDG_CONFIG_HOME", &sb.config_home)
        .env("XDG_DATA_HOME", &sb.data_home)
        .env("CARGO_TARGET_DIR", &sb.target_dir)
        .output()
        .expect("run xtask install CLI");
    assert!(
        install_out.status.success(),
        "xtask install failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&install_out.stdout),
        String::from_utf8_lossy(&install_out.stderr)
    );
    local::cli_paths(&sb, assert_files);
    assert_files(&sb.data_home, &["kylver/input.toml"]);

    // 2. CLI uninstall --local
    let uninstall_out = Command::new(xtask_bin)
        .args([
            "uninstall",
            "--local",
            "--bin-dir",
            sb.bin_dir.to_str().expect("utf8 bin_dir"),
        ])
        .env("PATH", &fake_path)
        .env("HOME", &sb.home)
        .env("XDG_CONFIG_HOME", &sb.config_home)
        .env("XDG_DATA_HOME", &sb.data_home)
        .env_remove("KYLVER_SOCKET")
        .env_remove("XDG_CURRENT_DESKTOP")
        .env_remove("XDG_SESSION_DESKTOP")
        .output()
        .expect("run xtask uninstall CLI");
    assert!(
        uninstall_out.status.success(),
        "xtask uninstall failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&uninstall_out.stdout),
        String::from_utf8_lossy(&uninstall_out.stderr)
    );
    local::cli_paths(&sb, assert_absent);

    let log = fs::read_to_string(&log_file).expect("read systemctl stub log");
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(
        lines,
        vec![
            "systemctl --user daemon-reload",
            "systemctl --user is-active kylver.service",
            "systemctl --user stop kylver-session.target kylver-shell.service xdg-desktop-portal-kylver.service kylver.service",
            "systemctl --user disable kylver-shell.service kylver.service",
            "systemctl --user daemon-reload",
        ]
    );
}

#[test]
fn arch_pkgbuild_and_mise_tasks_match_packaging_contract() {
    let root = repo_root();
    let pkgbuild = fs::read_to_string(root.join("packaging/arch/PKGBUILD")).expect("read PKGBUILD");
    for dep in [
        "vulkan-icd-loader",
        "mesa",
        "libinput",
        "seatd",
        "systemd",
        "xorg-xwayland",
        "pipewire",
        "wireplumber",
        "wl-clipboard",
        "polkit",
        "gnome-keyring",
        "ffmpeg",
        "fcitx5",
    ] {
        assert!(
            pkgbuild.contains(dep),
            "PKGBUILD missing expected dependency/optdepend `{dep}`"
        );
    }
    assert_contains(
        &pkgbuild,
        &[
            "-p xtask",
            "--profile dev",
            "debug/xtask",
            "KYLVER_CARGO_PROFILE",
            "verify-staging",
            "--destdir \"$pkgdir\"",
            "--prefix /usr",
            "--skip-build",
        ],
    );

    let mise = fs::read_to_string(root.join("mise.toml")).expect("read mise.toml");
    assert_contains(
        &mise,
        &[
            "[tasks.install-local]",
            "[tasks.uninstall-local]",
            "[tasks.install-destdir]",
            "[tasks.\"pkg:arch:stage\"]",
            "[tasks.\"pkg:arch\"]",
            "[tasks.\"pkg:arch:fast\"]",
            "[tasks.\"pkg:arch:container\"]",
            "[tasks.\"pkg:arch:verify\"]",
        ],
    );
}

#[test]
fn destdir_packaging_succeeds_in_clean_chroot_without_home() {
    let sb = Sandbox::new();
    let pkgdir = sb.root.join("chroot-pkgdir");
    let xtask_bin = env!("CARGO_BIN_EXE_xtask");

    let without_home = || {
        let mut command = Command::new(xtask_bin);
        command
            .env_remove("HOME")
            .env_remove("BIN_DIR")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env("CARGO_TARGET_DIR", &sb.target_dir);
        command
    };
    let stage = || {
        let mut command = without_home();
        command.args([
            "install",
            "--destdir",
            pkgdir.to_str().expect("utf8 pkgdir"),
            "--prefix",
            "/usr",
            "--skip-build",
        ]);
        command
    };
    // 1. CLI `--destdir --dry-run` with HOME/XDG_* completely unset succeeds and never prints
    //    `(preserving ...)`.
    let dry_out = stage()
        .arg("--dry-run")
        .output()
        .expect("run xtask destdir dry-run without HOME");
    assert!(
        dry_out.status.success(),
        "destdir --dry-run without HOME failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&dry_out.stdout),
        String::from_utf8_lossy(&dry_out.stderr)
    );
    let dry_stdout = String::from_utf8_lossy(&dry_out.stdout);
    assert!(
        !dry_stdout.contains("(preserving "),
        "--destdir dry-run must not mention user config preservation:\n{dry_stdout}"
    );
    assert!(!pkgdir.exists());

    // 2. CLI `--destdir` real install with HOME/XDG_* completely unset succeeds.
    let inst_out = stage()
        .output()
        .expect("run xtask destdir install without HOME");
    assert!(
        inst_out.status.success(),
        "destdir install without HOME failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&inst_out.stdout),
        String::from_utf8_lossy(&inst_out.stderr)
    );
    package::chroot_files(&pkgdir);

    // 3. `--local` without HOME (and without XDG_*/BIN_DIR overrides) still fails with a clear error.
    let local_out = without_home()
        .args(["install", "--local", "--skip-build", "--dry-run"])
        .output()
        .expect("run xtask local install without HOME");
    assert!(
        !local_out.status.success(),
        "--local without HOME should fail"
    );
    assert!(
        String::from_utf8_lossy(&local_out.stderr).contains("HOME"),
        "expected HOME error message, got: {}",
        String::from_utf8_lossy(&local_out.stderr)
    );
}

#[test]
fn local_install_warns_when_shadowing_system_install() {
    let sb = Sandbox::new();
    write_file(&sb.system_prefix.join("bin/kylver"), "sys");

    let mut systemctl = RecordingSystemctl::default();
    let mut builder = RecordingBuilder::default();

    let mut dry_args = sb.local_install_args();
    dry_args.dry_run = true;
    let (_dry_stdout, dry_stderr) = sb
        .run_install_captured(&dry_args, &mut systemctl, &mut builder)
        .expect("dry-run install");
    assert_contains(
        &dry_stderr,
        &[
            "existing system installation detected",
            "install-local -- --status",
            "uninstall-local",
        ],
    );

    let (_stdout, stderr) = sb
        .run_install_captured(&sb.local_install_args(), &mut systemctl, &mut builder)
        .expect("real install");
    assert_contains(
        &stderr,
        &[
            "existing system installation detected",
            "install-local -- --status",
            "uninstall-local",
        ],
    );
}

#[test]
fn uninstall_local_refuses_in_live_kylver_session_unless_forced_or_component_scoped() {
    let mut sb = Sandbox::new();
    write_file(&sb.system_prefix.join("bin/kylver"), "sys");
    let mut systemctl = RecordingSystemctl::default();
    let mut builder = RecordingBuilder::default();
    sb.run_install_captured(&sb.local_install_args(), &mut systemctl, &mut builder)
        .expect("install before live uninstall checks");

    // 1. Live session via XDG_CURRENT_DESKTOP, XDG_SESSION_DESKTOP, or KYLVER_SOCKET refuses.
    for case in ["current_desktop", "session_desktop", "socket"] {
        sb.xdg_current_desktop = (case == "current_desktop").then(|| "KDE:kylver".to_owned());
        sb.xdg_session_desktop = (case == "session_desktop").then(|| "kylver".to_owned());
        sb.kylver_socket = (case == "socket").then(|| sb.root.join("kylver.sock"));
        systemctl.calls.clear();

        let err = sb
            .run_uninstall_captured(&sb.local_uninstall_args(), &mut systemctl)
            .expect_err("live session uninstall must fail");
        assert_contains(
            &err.to_string(),
            &["active Kylver session", "--stop-live-session", "--only"],
        );
        assert!(
            systemctl.calls.is_empty(),
            "must not touch systemctl: {case}"
        );
        assert!(sb.bin_dir.join("kylver").is_file());
    }

    // Dry-run warns instead of erroring.
    let mut dry_args = sb.local_uninstall_args();
    dry_args.dry_run = true;
    let (_dry_out, dry_err) = sb
        .run_uninstall_captured(&dry_args, &mut systemctl)
        .expect("dry-run in live session succeeds with warning");
    assert_contains(&dry_err, &["active Kylver session", "--stop-live-session"]);

    // Component-scoped uninstall remains allowed inside a live session.
    let mut only_args = sb.local_uninstall_args();
    only_args.only = vec![xtask::Component::Compositor];
    sb.run_uninstall_captured(&only_args, &mut systemctl)
        .expect("component uninstall inside live session succeeds");
    assert!(!sb.bin_dir.join("kylver").exists());

    // 2. Active kylver.service detected via systemctl also refuses without --stop-live-session.
    sb.xdg_current_desktop = None;
    sb.xdg_session_desktop = None;
    sb.kylver_socket = None;
    let mut active_systemctl = RecordingSystemctl {
        responses: vec![(
            vec!["is-active".to_owned(), "kylver.service".to_owned()],
            xtask::runner::CommandOutcome {
                success: true,
                stdout: "active\n".to_owned(),
                stderr: String::new(),
            },
        )],
        ..RecordingSystemctl::default()
    };
    let mut dry_args = sb.local_uninstall_args();
    dry_args.dry_run = true;
    let (_dry_stdout, dry_stderr) = sb
        .run_uninstall_captured(&dry_args, &mut active_systemctl)
        .expect("dry-run succeeds with warning");
    assert_contains(&dry_stderr, &["kylver.service", "--stop-live-session"]);
    active_systemctl.calls.clear();

    let err = sb
        .run_uninstall_captured(&sb.local_uninstall_args(), &mut active_systemctl)
        .expect_err("active kylver.service must refuse full uninstall");
    assert_contains(&err.to_string(), &["kylver.service", "--stop-live-session"]);
    assert_eq!(
        active_systemctl.calls,
        vec![vec!["is-active", "kylver.service"]]
    );

    // 3. Explicit --stop-live-session proceeds and notes the remaining system installation.
    sb.kylver_socket = Some(sb.root.join("kylver.sock"));
    let mut force_args = sb.local_uninstall_args();
    force_args.stop_live_session = true;
    active_systemctl.calls.clear();
    let (stdout, _stderr) = sb
        .run_uninstall_captured(&force_args, &mut active_systemctl)
        .expect("--stop-live-session uninstall succeeds");
    local::stopped(&active_systemctl);
    assert_contains(&stdout, &["System installation under", "next login"]);
}
