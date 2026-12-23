// SPDX-License-Identifier: MIT

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const DRIVER: &str = env!("CARGO_BIN_EXE_kylver-dev-driver");
const HEADER: &str = r#"{"version":1,"scenario":"display","host":"isolated","backend":"headless","variants":[{"id":"virtual"}]}"#;
const PLUG: &str = r#"{"fault":{"hotplug_output":true}}"#;
const UNPLUG: &str = r#"{"fault":{"hotplug_output":false}}"#;
const BIND: &str = r#"{"remember":{"output":1},"as":"old"}"#;

fn launch_probe() -> (tempfile::TempDir, Command) {
    let bin = Path::new(DRIVER).parent().expect("driver directory");
    let dir = tempfile::tempdir_in(bin).expect("probe directory");
    let driver = dir.path().join("driver");
    fs::hard_link(DRIVER, &driver).expect("link driver");
    let host = dir.path().join("kylver-test-host");
    fs::write(
        &host,
        "#!/bin/sh\n# SPDX-License-Identifier: MIT\n: > started\nexit 1\n",
    )
    .expect("write launch probe");
    fs::set_permissions(host, fs::Permissions::from_mode(0o700)).expect("make executable");
    let mut command = Command::new(driver);
    command
        .current_dir(dir.path())
        .args(["--select", "display/virtual", "test.jsonl"]);
    (dir, command)
}

fn invalid_scenarios() -> [(String, &'static str); 7] {
    let mixed = r#"{"version":1,"scenario":"display","host":"isolated","backend":"headless","variants":[{"id":"virtual"},{"id":"wall","timing":"realtime"}]}"#;
    let stale = r#"{"desktop":{"action":"switch_workspace","output":"old","workspace":2}}"#;
    let malformed = r#"{"fault":{"hotplug_output":false,"output":0}}"#;
    let window = r#"{"remember":{"window":{"app_id":"org.kylver.Fixture1"}},"as":"one"}"#;
    let move_output = r#"{"window":{"ref":"one","action":"move_output","output":"old"}}"#;
    let move_workspace = r#"{"window":{"ref":"one","action":"move_workspace","workspace":2}}"#;
    let expect = r#"{"expect":{"window":{"ref":"one","output":"old"}},"message":"old display"}"#;
    let reconnected = format!("{HEADER}\n{window}\n{PLUG}\n{BIND}\n{UNPLUG}\n{PLUG}");
    [
        (
            format!("{reconnected}\n{move_output}"),
            "stale output alias",
        ),
        (format!("{reconnected}\n{expect}"), "stale output alias"),
        (
            format!("{mixed}\n{window}\n{move_workspace}"),
            "window moves require virtual timing",
        ),
        (
            format!("{HEADER}\n{PLUG}\n{BIND}\n{UNPLUG}\n{PLUG}\n{stale}"),
            "stale output alias",
        ),
        (
            format!("{HEADER}\n{PLUG}\n{PLUG}"),
            "invalid or excessive output transitions",
        ),
        (
            format!("{mixed}\n{PLUG}"),
            "output hotplug requires virtual timing",
        ),
        (format!("{HEADER}\n{PLUG}\n{malformed}"), "display:3"),
    ]
}

#[test]
fn auxiliary_output_preflight_refuses_invalid_transitions_before_launch() {
    let (dir, mut command) = launch_probe();
    let path = dir.path().join("test.jsonl");
    let marker = dir.path().join("started");
    for (source, reason) in invalid_scenarios() {
        fs::write(&path, &source).expect("write invalid scenario");
        let output = command.output().expect("preflight");
        let errors = String::from_utf8_lossy(&output.stderr);
        let line = source.lines().count();
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{output:?}"
        );
        assert!(
            errors.contains(reason) && errors.contains(&format!("display:{line}")),
            "{errors}"
        );
        assert!(!marker.exists(), "host started before rejecting {source}");
    }

    fs::write(path, format!("{HEADER}\n{PLUG}")).expect("write valid scenario");
    let control = command.output().expect("valid case reaches probe");
    assert!(!control.status.success() && marker.exists(), "{control:?}");
}
