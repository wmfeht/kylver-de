// SPDX-License-Identifier: MIT

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const DRIVER: &str = env!("CARGO_BIN_EXE_kylver-dev-driver");
const WORKSPACES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/scenarios/desktop/switch-workspace.jsonl"
);
const OFFLINE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/scenarios/audio/mute-preserves-volume.jsonl"
);
const HEADER: &str = r#"{"version":1,"scenario":"desktop","host":"isolated","backend":"headless"}"#;
const SETTLE: &str = r#"{"settle":{"timeout_ms":5000}}"#;

fn launch_probe() -> (tempfile::TempDir, Command) {
    let bin = Path::new(DRIVER).parent().expect("binary directory");
    let dir = tempfile::tempdir_in(bin).expect("probe directory");
    // The worker resolves both host executables beside its own binary.
    let driver = dir.path().join("driver");
    fs::hard_link(DRIVER, &driver).expect("link driver");
    for name in ["kylver-test-host", "kylver"] {
        let path = dir.path().join(name);
        fs::write(
            &path,
            "#!/bin/sh\n# SPDX-License-Identifier: MIT\n: > launched\nexit 1\n",
        )
        .expect("write host probe");
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).expect("executable");
    }
    let mut command = Command::new(driver);
    command.current_dir(dir.path());
    (dir, command)
}

#[test]
fn desktop_scenarios_preflight_before_launching_any_host() {
    let (dir, mut command) = launch_probe();
    let invalid = dir.path().join("invalid.jsonl");
    command.arg(WORKSPACES).arg(&invalid);
    let remember = r#"{"remember":{"output":0},"as":"screen"}"#;
    for tail in [
        "{",
        r#"{"window":{"ref":"screen","action":"focus"}}"#,
        r#"{"desktop":{"action":"launcher.open"}}"#,
    ] {
        fs::write(&invalid, format!("{HEADER}\n{remember}\n{SETTLE}\n{tail}"))
            .expect("invalid tail");
        let output = command.output().expect("preflight");
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("desktop:4"),
            "{output:?}"
        );
    }
    let variants = r#"{"version":1,"scenario":"desktop","host":"isolated","backend":"headless","variants":[{"id":"valid","clients":3},{"id":"invalid","clients":2}]}
{"remember":{"window":{"app_id":"org.kylver.Fixture3"}},"as":"third"}"#;
    fs::write(&invalid, variants).expect("invalid unselected variant");
    let output = command
        .args(["--select", "desktop/valid"])
        .output()
        .expect("select");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("desktop:2"),
        "{output:?}"
    );
    let marker = dir.path().join("launched");
    assert!(!marker.exists());

    fs::write(&invalid, variants.replace("Fixture3", "Fixture2")).expect("repair variant");
    let control = command.output().expect("probe valid scenario");
    assert!(!control.status.success() && marker.exists(), "{control:?}");
}

#[test]
fn desktop_scenarios_list_both_hosts_without_starting_the_compositor() {
    let (dir, mut command) = launch_probe();
    command.args(["--list", OFFLINE, WORKSPACES]);
    let listed = command.output().expect("list");
    assert!(listed.status.success(), "{listed:?}");
    assert_eq!(
        listed.stdout,
        b"mute-preserves-volume/wide\nmute-preserves-volume/compact\nmute-preserves-volume/left\nswitch-workspace/virtual\nswitch-workspace/realtime\n"
    );
    let selected = command
        .args(["--select", "switch-workspace/realtime"])
        .output()
        .expect("select");
    assert!(selected.status.success(), "{selected:?}");
    assert_eq!(selected.stdout, b"switch-workspace/realtime\n");
    assert!(!dir.path().join("launched").exists());
}

#[test]
fn desktop_scenarios_select_a_virtual_variant_and_report_failed_lines() {
    if !Path::new(DRIVER)
        .with_file_name("kylver-test-host")
        .is_file()
    {
        assert!(
            Command::new(env!("CARGO"))
                .args([
                    "build",
                    "-p",
                    "kylver-compositor",
                    "--bin",
                    "kylver-test-host"
                ])
                .status()
                .expect("build headless host")
                .success()
        );
    }
    let dir = tempfile::tempdir().expect("scenario directory");
    let output = Command::new(DRIVER)
        .current_dir(dir.path())
        .args(["--select", "switch-workspace/virtual", OFFLINE, WORKSPACES])
        .output()
        .expect("selected scenario");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"switch-workspace/virtual passed\n");
    let path = dir.path().join("failure.jsonl");
    let assertions = r#"{"remember":{"output":0},"as":"screen"}
{"expect":{"output":{"ref":"screen","workspace":2}},"message":"wrong workspace"}
{"expect":{"overview":{"active":true}},"message":"missing overview"}"#;
    fs::write(&path, format!("{HEADER}\n{SETTLE}\n{assertions}")).expect("failing scenario");
    let output = Command::new(DRIVER)
        .current_dir(dir.path())
        .arg(path)
        .output()
        .expect("failed assertions");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(
        errors.contains("desktop/default:4 wrong workspace"),
        "{errors}"
    );
    assert!(
        errors.contains("desktop/default:5 missing overview"),
        "{errors}"
    );
}
