// SPDX-License-Identifier: MIT

#[expect(dead_code, reason = "shared helpers are fully used by install_test")]
mod install_checks;

use clap::Parser;
use fixture::{
    RecordingBuilder, RecordingControl, RecordingSystemctl, Sandbox, TestRunners, write_file,
};
use install_checks::{assert_absent, assert_contains, fixture, snapshot_tree};
use std::fs;
use xtask::{
    BUNDLED_ASSET_DIRS, BuildProfile, Cli, Command, Component, InstallArgs, StatusPaths,
    normalize_components, packages_for_components, render_status,
};

struct RecordedInstall {
    stdout: String,
    stderr: String,
    systemctl: RecordingSystemctl,
    builder: RecordingBuilder,
    control: RecordingControl,
}

fn run_install_recorded(sb: &Sandbox, args: &InstallArgs) -> RecordedInstall {
    let mut systemctl = RecordingSystemctl::default();
    let mut builder = RecordingBuilder::default();
    let mut control = RecordingControl::default();
    let (stdout, stderr) = sb
        .run_install_with_runners(
            args,
            TestRunners {
                systemctl: &mut systemctl,
                builder: &mut builder,
                control: &mut control,
            },
        )
        .expect("install succeeded");
    RecordedInstall {
        stdout,
        stderr,
        systemctl,
        builder,
        control,
    }
}

#[test]
fn cli_parses_only_profiles_status_and_uninstall_flags() {
    let cli = Cli::try_parse_from([
        "xtask",
        "install",
        "--local",
        "--only",
        "shell,assets",
        "--only",
        "ctl",
        "--only",
        "shell",
    ])
    .expect("parse install --only");
    match cli.command {
        Command::Install(args) => {
            assert_eq!(
                normalize_components(&args.only),
                vec![Component::Shell, Component::Ctl, Component::Assets]
            );
            assert_eq!(
                packages_for_components(&normalize_components(&args.only)),
                vec!["kylver-shell", "kylverctl"]
            );
            assert!(args.profile.is_none());
            assert!(!args.debug);
            assert!(!args.release);
        }
        other => panic!("expected Install, got {other:?}"),
    }

    let cli = Cli::try_parse_from([
        "xtask",
        "install",
        "--local",
        "--only",
        "shell",
        "--profile",
        "release",
    ])
    .expect("parse install --profile release");
    match cli.command {
        Command::Install(args) => assert_eq!(args.profile, Some(BuildProfile::Release)),
        other => panic!("expected Install, got {other:?}"),
    }

    assert!(Cli::try_parse_from(["xtask", "install", "--local", "--debug", "--release"]).is_err());
    assert!(
        Cli::try_parse_from(["xtask", "install", "--local", "--status", "--only", "shell"])
            .is_err()
    );
    assert!(
        Cli::try_parse_from([
            "xtask",
            "uninstall",
            "--local",
            "--only",
            "shell",
            "--purge-config"
        ])
        .is_err()
    );
}

#[test]
fn install_and_uninstall_only_shell_restarts_systemd_or_falls_back_to_kylverctl() {
    let sb = Sandbox::new();
    let mut args = sb.local_install_args();
    args.skip_build = false;
    args.only = vec![Component::Shell];

    let install = run_install_recorded(&sb, &args);
    assert_shell_installed(&sb, &install);

    let mut inactive_systemctl = RecordingSystemctl {
        fail_on_subcommand: Some("is-active".to_owned()),
        ..RecordingSystemctl::default()
    };
    let mut control = RecordingControl::default();
    let mut uninstall = sb.local_uninstall_args();
    uninstall.only = vec![Component::Shell];
    let (stdout, stderr) = sb
        .run_uninstall_with_control(&uninstall, &mut inactive_systemctl, &mut control)
        .expect("uninstall --only shell");
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    assert_shell_uninstalled(&sb, &inactive_systemctl, &control, &stdout);
}

fn assert_shell_installed(sb: &Sandbox, install: &RecordedInstall) {
    assert!(install.stderr.is_empty(), "stderr: {}", install.stderr);
    assert_eq!(
        install.builder.calls,
        vec![(BuildProfile::ReleaseFast, vec!["kylver-shell".to_owned()])]
    );
    assert_paths_state(&[
        (sb.bin_dir.join("kylver-shell"), true),
        (sb.bin_dir.join("kylver-dock"), true),
        (sb.bin_dir.join("kylver"), false),
        (
            sb.config_home.join("systemd/user/kylver-shell.service"),
            true,
        ),
        (
            sb.data_home
                .join("dbus-1/services/org.kylver.Notifications.service"),
            true,
        ),
    ]);
    assert_eq!(
        install.systemctl.calls,
        vec![
            vec!["daemon-reload"],
            vec!["is-active", "kylver-shell.service"],
            vec!["restart", "kylver-shell.service"],
        ]
    );
    assert!(install.control.calls.is_empty());
    assert_contains(&install.stdout, &["Restarted kylver-shell.service."]);
}

fn assert_shell_uninstalled(
    sb: &Sandbox,
    systemctl: &RecordingSystemctl,
    control: &RecordingControl,
    stdout: &str,
) {
    assert_paths_state(&[
        (sb.bin_dir.join("kylver-shell"), false),
        (sb.bin_dir.join("kylver-dock"), false),
        (
            sb.config_home.join("systemd/user/kylver-shell.service"),
            false,
        ),
        (
            sb.data_home
                .join("dbus-1/services/org.kylver.Notifications.service"),
            false,
        ),
    ]);
    assert_eq!(
        systemctl.calls,
        vec![
            vec!["daemon-reload"],
            vec!["is-active", "kylver-shell.service"],
            vec!["is-enabled", "kylver-shell.service"],
        ]
    );
    assert_eq!(control.calls, vec![vec!["shell", "restart"]]);
    assert_contains(stdout, &["kylverctl shell restart"]);
}

fn outcome_with_stdout(success: bool, stdout: &str) -> xtask::runner::CommandOutcome {
    xtask::runner::CommandOutcome {
        success,
        stdout: stdout.to_owned(),
        stderr: String::new(),
    }
}

#[test]
fn install_only_shell_skips_restart_when_disabled_by_config_env_or_unit_state() {
    let sb = Sandbox::new();
    write_file(
        &sb.config_home.join("kylver/kylver.toml"),
        "[shell]\nenabled = false\n",
    );
    let mut dry_args = sb.local_install_args();
    dry_args.only = vec![Component::Shell];
    dry_args.dry_run = true;
    let dry = run_install_recorded(&sb, &dry_args);
    assert_contains(
        &dry.stdout,
        &["Would skip restarting kylver-shell (disabled via config)"],
    );

    let mut args = sb.local_install_args();
    args.only = vec![Component::Shell];
    let config_disabled = run_install_recorded(&sb, &args);
    assert_eq!(config_disabled.systemctl.calls, vec![vec!["daemon-reload"]]);
    assert!(config_disabled.control.calls.is_empty());
    assert_contains(
        &config_disabled.stdout,
        &["Skipping kylver-shell restart (disabled via config)"],
    );

    let mut env_sb = Sandbox::new();
    env_sb.no_shell = Some("1".to_owned());
    let mut env_args = env_sb.local_install_args();
    env_args.only = vec![Component::Shell];
    let env_disabled = run_install_recorded(&env_sb, &env_args);
    assert_eq!(env_disabled.systemctl.calls, vec![vec!["daemon-reload"]]);
    assert!(env_disabled.control.calls.is_empty());
    assert_contains(&env_disabled.stdout, &["disabled via env_var"]);

    let unit_sb = Sandbox::new();
    let mut unit_args = unit_sb.local_install_args();
    unit_args.only = vec![Component::Shell];
    let mut systemctl = RecordingSystemctl {
        responses: vec![
            (
                vec!["is-active".to_owned(), "kylver-shell.service".to_owned()],
                outcome_with_stdout(false, "inactive\n"),
            ),
            (
                vec!["is-enabled".to_owned(), "kylver-shell.service".to_owned()],
                outcome_with_stdout(false, "disabled\n"),
            ),
        ],
        ..RecordingSystemctl::default()
    };
    let mut builder = RecordingBuilder::default();
    let mut control = RecordingControl::default();
    let (stdout, _) = unit_sb
        .run_install_with_runners(
            &unit_args,
            TestRunners {
                systemctl: &mut systemctl,
                builder: &mut builder,
                control: &mut control,
            },
        )
        .expect("install --only shell with disabled unit");
    assert!(control.calls.is_empty());
    assert_contains(
        &stdout,
        &["Skipping kylver-shell restart (kylver-shell.service is disabled)"],
    );
}

#[test]
fn local_install_enable_systemd_skips_shell_when_disabled_or_masked() {
    let sb = Sandbox::new();
    write_file(
        &sb.config_home.join("kylver/kylver.toml"),
        "[shell]\nenabled = false\n",
    );
    let mut args = sb.local_install_args();
    args.enable_systemd = true;
    args.dry_run = true;
    let dry = run_install_recorded(&sb, &args);
    assert_contains(
        &dry.stdout,
        &[
            "systemctl --user enable kylver.service (skipping kylver-shell.service: disabled via config)",
        ],
    );

    args.dry_run = false;
    let cfg_install = run_install_recorded(&sb, &args);
    assert_eq!(
        cfg_install.systemctl.calls,
        vec![vec!["daemon-reload"], vec!["enable", "kylver.service"]]
    );

    let env_sb = Sandbox::new();
    let mut env_args = env_sb.local_install_args();
    env_args.enable_systemd = true;
    let mut reinstall_systemctl = RecordingSystemctl {
        responses: vec![
            (
                vec!["is-enabled".to_owned(), "kylver-shell.service".to_owned()],
                outcome_with_stdout(false, "disabled\n"),
            ),
            (
                vec!["is-enabled".to_owned(), "kylver.service".to_owned()],
                outcome_with_stdout(true, "enabled\n"),
            ),
        ],
        ..RecordingSystemctl::default()
    };
    let mut builder = RecordingBuilder::default();
    let mut control = RecordingControl::default();
    env_sb
        .run_install_with_runners(
            &env_args,
            TestRunners {
                systemctl: &mut reinstall_systemctl,
                builder: &mut builder,
                control: &mut control,
            },
        )
        .expect("reinstall with disabled shell unit");
    assert_eq!(
        reinstall_systemctl.calls,
        vec![
            vec!["daemon-reload"],
            vec!["is-enabled", "kylver-shell.service"],
            vec!["is-enabled", "kylver.service"],
            vec!["enable", "kylver.service"],
        ]
    );
}

fn assert_paths_state(checks: &[(std::path::PathBuf, bool)]) {
    for (path, should_exist) in checks {
        assert_eq!(
            path.exists(),
            *should_exist,
            "expected exists={should_exist} for {}",
            path.display()
        );
    }
}

#[test]
fn install_and_uninstall_only_assets_skips_cargo_and_reloads_all_subsystems() {
    let expected_reloads = vec![
        vec!["shell", "reload"],
        vec!["decoration", "reload"],
        vec!["layout", "reload"],
        vec!["theme", "reload"],
        vec!["workflow", "reload"],
        vec!["sync", "reload"],
        vec!["rules", "reload"],
    ];
    let sb = Sandbox::new();
    let mut dry_args = sb.local_install_args();
    dry_args.only = vec![Component::Assets];
    dry_args.dry_run = true;
    let dry = run_install_recorded(&sb, &dry_args);
    assert!(!dry.stdout.contains("kylverctl reload\n"));
    assert_contains(
        &dry.stdout,
        &[
            "kylverctl shell reload",
            "kylverctl decoration reload",
            "kylverctl layout reload",
            "kylverctl theme reload",
            "kylverctl workflow reload",
            "kylverctl sync reload",
            "kylverctl rules reload",
        ],
    );

    let mut args = sb.local_install_args();
    args.skip_build = false;
    args.only = vec![Component::Assets];

    let install = run_install_recorded(&sb, &args);
    assert!(install.stderr.is_empty(), "stderr: {}", install.stderr);
    assert!(install.builder.calls.is_empty());
    assert!(install.systemctl.calls.is_empty());
    assert_eq!(install.control.calls, expected_reloads);

    let kylver_data = sb.data_home.join("kylver");
    for (_, subdir) in BUNDLED_ASSET_DIRS {
        assert!(kylver_data.join(subdir).is_dir(), "missing {subdir}");
    }
    assert!(
        kylver_data.join("input.toml").is_file(),
        "missing input.toml"
    );
    assert!(
        kylver_data
            .join("licenses/THIRD_PARTY_LICENSES.md")
            .is_file(),
        "missing licenses"
    );
    assert!(
        kylver_data
            .join("search_providers/kylver.apps/manifest.toml")
            .is_file(),
        "missing search_providers/kylver.apps/manifest.toml"
    );

    let mut systemctl = RecordingSystemctl::default();
    let mut control = RecordingControl::default();
    let mut uninstall = sb.local_uninstall_args();
    uninstall.only = vec![Component::Assets];
    sb.run_uninstall_with_control(&uninstall, &mut systemctl, &mut control)
        .expect("uninstall --only assets");
    for (_, subdir) in BUNDLED_ASSET_DIRS {
        assert!(!kylver_data.join(subdir).exists(), "leftover {subdir}");
    }
    assert_absent(&kylver_data, &["input.toml", "licenses"]);
    assert_eq!(control.calls, expected_reloads);
}

#[test]
fn install_only_portal_and_broker_refresh_units_and_defer_broker_restart() {
    let sb = Sandbox::new();
    write_file(&sb.system_prefix.join("bin/kylver"), "sys");

    let mut dry_args = sb.local_install_args();
    dry_args.only = vec![Component::Broker];
    dry_args.dry_run = true;
    let dry = run_install_recorded(&sb, &dry_args);
    assert_contains(&dry.stdout, &["broker changes take effect on next login"]);
    assert!(!dry.stdout.contains("restart kylver-broker.service"));

    let mut portal_args = sb.local_install_args();
    portal_args.only = vec![Component::Portal, Component::Broker];

    let install = run_install_recorded(&sb, &portal_args);
    assert_paths_state(&[
        (
            sb.config_home
                .join("systemd/user/xdg-desktop-portal-kylver.service"),
            true,
        ),
        (
            sb.data_home
                .join("dbus-1/services/org.freedesktop.impl.portal.desktop.kylver.service"),
            true,
        ),
        (
            sb.config_home.join("systemd/user/kylver-broker.service"),
            true,
        ),
    ]);
    assert_eq!(
        install.systemctl.calls,
        vec![
            vec!["daemon-reload"],
            vec!["restart", "xdg-desktop-portal-kylver.service"],
        ]
    );
    assert_contains(
        &install.stdout,
        &["broker change takes effect on next login"],
    );
    assert_contains(
        &install.stderr,
        &["pins broker authentication", "--only compositor,broker"],
    );

    let mut paired_args = sb.local_install_args();
    paired_args.only = vec![Component::Compositor, Component::Broker];
    let paired = run_install_recorded(&sb, &paired_args);
    assert!(
        !paired.stderr.contains("pins broker authentication"),
        "paired compositor+broker install must not emit broker split warning: {}",
        paired.stderr
    );
    assert_contains(&paired.stderr, &["existing system installation detected"]);
    assert!(sb.config_home.join("systemd/user/kylver.service").is_file());
    assert!(paired.systemctl.calls == vec![vec!["daemon-reload"]]);

    let mut uninstall_systemctl = RecordingSystemctl::default();
    let mut uninstall_control = RecordingControl::default();
    let mut uninstall_args = sb.local_uninstall_args();
    uninstall_args.only = vec![Component::Broker];
    let (u_stdout, u_stderr) = sb
        .run_uninstall_with_control(
            &uninstall_args,
            &mut uninstall_systemctl,
            &mut uninstall_control,
        )
        .expect("uninstall --only broker");
    assert!(u_stderr.is_empty(), "unexpected stderr: {u_stderr}");
    assert_eq!(uninstall_systemctl.calls, vec![vec!["daemon-reload"]]);
    assert_contains(&u_stdout, &["broker revert takes effect on next login"]);
}

#[test]
fn broker_warning_checks_active_kylver_service_target_and_shadow_warns_on_wayland_session() {
    let sb = Sandbox::new();
    write_file(&sb.system_prefix.join("bin/kylver"), "sys");
    write_file(
        &sb.system_prefix
            .join("share/wayland-sessions/kylver.desktop"),
        "[Desktop Entry]\nExec=/usr/bin/kylver --session\n",
    );
    // Local kylver binary exists without a matching kylver.service override -> still warn!
    write_file(&sb.bin_dir.join("kylver"), "local");

    let mut broker_args = sb.local_install_args();
    broker_args.only = vec![Component::Broker];
    let install = run_install_recorded(&sb, &broker_args);
    assert_contains(
        &install.stderr,
        &[
            "pins broker authentication",
            "no local kylver.service override found",
            "wayland-sessions/kylver.desktop",
        ],
    );

    // Once kylver.service ExecStart points to local bin/kylver, broker warning clears.
    write_file(
        &sb.config_home.join("systemd/user/kylver.service"),
        &format!(
            "# managed-by: kylver\n[Service]\nExecStart={} --external-shell\n",
            sb.bin_dir.join("kylver").display()
        ),
    );
    let after = run_install_recorded(&sb, &broker_args);
    assert!(
        !after.stderr.contains("pins broker authentication"),
        "matching local kylver.service must suppress broker warning: {}",
        after.stderr
    );
    assert_contains(&after.stderr, &["wayland-sessions/kylver.desktop"]);
}

#[test]
fn install_only_compositor_and_dry_run_settings_ctl_do_not_restart_services() {
    let sb = Sandbox::new();
    let mut comp_args = sb.local_install_args();
    comp_args.only = vec![Component::Compositor];
    let comp = run_install_recorded(&sb, &comp_args);
    assert!(comp.stderr.is_empty());
    assert!(sb.bin_dir.join("kylver").is_file());
    assert!(sb.config_home.join("systemd/user/kylver.service").is_file());
    assert_eq!(comp.systemctl.calls, vec![vec!["daemon-reload"]]);
    assert_contains(&comp.stdout, &["next login"]);

    let mut dry_args = sb.local_install_args();
    dry_args.skip_build = false;
    dry_args.debug = true;
    dry_args.dry_run = true;
    dry_args.only = vec![Component::Settings, Component::Ctl];
    let before = snapshot_tree(&sb.root);
    let dry = run_install_recorded(&sb, &dry_args);
    assert_eq!(snapshot_tree(&sb.root), before);
    assert_contains(
        &dry.stdout,
        &[
            "cargo build -p kylver-settings -p kylverctl",
            "Dry run complete",
        ],
    );
}

#[test]
fn render_status_reports_local_overrides_managed_units_and_system_paths() {
    let sb = Sandbox::new();
    let fake_sys = sb.root.join("sys-usr");
    write_file(&fake_sys.join("bin/kylver"), "sys");
    write_file(&fake_sys.join("bin/kylver-shell"), "sys");
    fs::create_dir_all(fake_sys.join("share/kylver/extensions")).expect("mkdir sys ext");

    write_file(&sb.bin_dir.join("kylver-shell"), "local");
    write_file(
        &sb.config_home.join("systemd/user/kylver-shell.service"),
        "# managed-by: kylver\n[Unit]\n",
    );
    fs::create_dir_all(sb.data_home.join("kylver/extensions")).expect("mkdir local ext");

    let mut out = Vec::new();
    let local_data_dir = sb.data_home.join("kylver");
    let local_systemd_dir = sb.config_home.join("systemd/user");
    let paths = StatusPaths {
        bin_dir: &sb.bin_dir,
        kylver_data_dir: &local_data_dir,
        systemd_user_dir: &local_systemd_dir,
        system_prefix: &fake_sys,
    };
    render_status(&paths, &mut out).expect("render status");
    let text = String::from_utf8(out).expect("utf8 status");
    assert_contains(
        &text,
        &[
            "Component",
            "Local Override",
            "System",
            "kylver-shell",
            "(managed)",
            "extensions",
            "search_providers",
            "wallpapers",
            "emojis",
            "types",
        ],
    );
    let header = text.lines().next().expect("status header");
    let local_col = header
        .find("Local Override")
        .expect("Local Override column");
    let preview_line = text
        .lines()
        .find(|line| line.starts_with("plugin-preview"))
        .expect("plugin-preview row");
    assert_eq!(
        preview_line.get(local_col..).and_then(|s| s.chars().next()),
        Some('-'),
        "plugin-preview row must align with Local Override column:\n{header}\n{preview_line}"
    );
}

#[test]
fn recorder_dry_run_prints_require_libav_and_system_prefixes_include_usr_local() {
    let sb = Sandbox::new();
    let mut args = sb.local_install_args();
    args.skip_build = false;
    args.dry_run = true;
    args.only = vec![Component::Recorder];
    let dry = run_install_recorded(&sb, &args);
    assert_contains(
        &dry.stdout,
        &[
            "KYLVER_RECORDER_REQUIRE_LIBAV=",
            "cargo build --profile release-fast -p kylver-recorder",
        ],
    );

    let defaults = xtask::EnvPaths::default();
    assert_eq!(
        defaults.system_prefixes(),
        vec![
            std::path::Path::new("/usr"),
            std::path::Path::new("/usr/local"),
        ]
    );
}
