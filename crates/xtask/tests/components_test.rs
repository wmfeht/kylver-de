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
    ASSET_COMPONENT_DIRS, BuildProfile, Cli, Command, Component, InstallArgs, StatusPaths,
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
        ]
    );
    assert_eq!(control.calls, vec![vec!["shell", "restart"]]);
    assert_contains(stdout, &["kylverctl shell restart"]);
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
    for (_, subdir) in ASSET_COMPONENT_DIRS {
        assert!(kylver_data.join(subdir).is_dir(), "missing {subdir}");
    }
    assert_absent(&kylver_data, &["wallpapers", "emojis", "input.toml"]);

    let mut systemctl = RecordingSystemctl::default();
    let mut control = RecordingControl::default();
    let mut uninstall = sb.local_uninstall_args();
    uninstall.only = vec![Component::Assets];
    sb.run_uninstall_with_control(&uninstall, &mut systemctl, &mut control)
        .expect("uninstall --only assets");
    for (_, subdir) in ASSET_COMPONENT_DIRS {
        assert!(!kylver_data.join(subdir).exists(), "leftover {subdir}");
    }
    assert_eq!(control.calls, expected_reloads);
}

#[test]
fn install_only_portal_and_broker_refresh_units_and_restart() {
    let sb = Sandbox::new();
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
            vec!["restart", "kylver-broker.service"],
        ]
    );
}

#[test]
fn install_only_compositor_and_dry_run_settings_ctl_do_not_restart_services() {
    let sb = Sandbox::new();
    let mut comp_args = sb.local_install_args();
    comp_args.only = vec![Component::Compositor];
    let comp = run_install_recorded(&sb, &comp_args);
    assert!(comp.stderr.is_empty());
    assert!(sb.bin_dir.join("kylver").is_file());
    assert!(comp.systemctl.calls.is_empty());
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
        ],
    );
}
