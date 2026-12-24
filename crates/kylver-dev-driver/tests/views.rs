// SPDX-License-Identifier: MIT

use serde_json::Value;
use std::process::Command;

#[test]
fn production_view_checks_preserve_window_target_and_hdr_draft() {
    let output = Command::new(env!("CARGO_BIN_EXE_kylver-dev-driver"))
        .arg("--check-views")
        .output()
        .expect("driver");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("check report");
    assert_eq!(
        report["launcher"]["selected_item"],
        report["launcher"]["focus_window"]
    );
    assert_ne!(
        report["launcher"]["removed_window"],
        report["launcher"]["selected_item"]
    );
    for step in ["initial", "staged", "reset"] {
        assert_eq!(report["settings"][step]["ref"], "DP-1");
    }
    assert_eq!(
        report["settings"]["staged"]["focused_control"],
        "displays-hdr-toggle-DP-1"
    );
    assert_eq!(report["settings"]["hdr_commands"], serde_json::json!([]));
    assert_eq!(report["settings"]["staged"]["hdr"], true);
    assert_eq!(report["settings"]["staged"]["pending"], true);
    assert_eq!(report["settings"]["reset"]["pending"], false);
    assert_eq!(report["settings"]["reset"]["hdr"], false);
    assert_eq!(
        report["settings"]["monitor_commands"],
        serde_json::json!([])
    );
}

#[test]
fn offline_launcher_and_settings_scenarios_pass() {
    let launcher = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/scenarios/launcher/selection-survives-removal-and-jitter.jsonl"
    );
    let settings = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/scenarios/settings/stage-and-reset-hdr.jsonl"
    );
    let output = Command::new(env!("CARGO_BIN_EXE_kylver-dev-driver"))
        .args([launcher, settings])
        .output()
        .expect("run view scenarios");
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("selection-survives-removal-and-jitter/list passed"));
    assert!(stdout.contains("selection-survives-removal-and-jitter/grid passed"));
    assert!(stdout.contains("stage-and-reset-hdr/default passed"));
}

fn open_offline_snapshot(args: &[&str]) -> Value {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;

    let mut child = Command::new(env!("CARGO_BIN_EXE_kylver-dev-driver"))
        .arg("--stdio")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn driver");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"id":1,"op":"hello","version":1,"request":["inspect"]})
    )
    .expect("hello");
    let mut line = String::new();
    stdout.read_line(&mut line).expect("hello reply");
    let hello: Value = serde_json::from_str(&line).expect("json");
    assert_eq!(hello["ok"], true, "{hello}");
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"id":2,"op":"desktop.snapshot"})
    )
    .expect("snapshot");
    line.clear();
    stdout.read_line(&mut line).expect("snapshot reply");
    let snap: Value = serde_json::from_str(&line).expect("json");
    drop(stdin);
    assert!(child.wait().expect("exit").success());
    snap
}

#[test]
fn offline_sessions_expose_launcher_settings_and_ordinary_modals() {
    let launcher = open_offline_snapshot(&[
        "--view",
        "launcher",
        "--launcher-pins",
        "list",
        "--theme",
        "tokyo-night",
    ]);
    assert_eq!(launcher["surface"], "launcher", "{launcher}");
    assert_eq!(launcher["launcher"]["pins"], "list", "{launcher}");
    assert_eq!(launcher["focus_key"], "startmenu-query", "{launcher}");
    assert_eq!(launcher["exclusive"], true, "{launcher}");

    let settings = open_offline_snapshot(&[
        "--view",
        "settings",
        "--settings-target",
        "displays#hdr:DP-1",
    ]);
    assert_eq!(settings["surface"], "settings", "{settings}");
    assert_eq!(settings["settings"]["display"], "DP-1", "{settings}");
    assert_eq!(settings["settings"]["hardware_writes"], 0, "{settings}");
    assert_eq!(settings["window_focused"], true, "{settings}");

    for modal_id in ["kylver.clipboard", "kylver.emojis"] {
        let modal = open_offline_snapshot(&["--view", "modal", "--modal-id", modal_id]);
        let expected_surface = modal_id.trim_start_matches("kylver.");
        assert_eq!(modal["surface"], expected_surface, "{modal}");
        assert_eq!(modal["exclusive"], true, "{modal}");
    }
}

#[test]
fn offline_sessions_reject_invalid_and_protected_view_options() {
    for bad_args in [
        &["--view", "modal", "--modal-id", "kylver.polkit"][..],
        &["--view", "modal", "--modal-id", "kylver.portal-picker"],
        &["--view", "modal", "--modal-id", "kylver.agent-consent"],
        &["--view", "modal"],
        &["--view", "bar", "--modal-id", "kylver.clipboard"],
        &["--view", "bar", "--settings-target", "displays"],
        &["--view", "bar", "--launcher-pins", "grid"],
        &["--view", "launcher", "--theme", "nonexistent"],
        &["--view", "settings", "--settings-target", "invalid-page"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_kylver-dev-driver"))
            .arg("--stdio")
            .args(bad_args)
            .output()
            .expect("invalid options");
        assert!(!output.status.success(), "accepted {bad_args:?}");
    }
}

#[test]
fn offline_view_fault_assertions_fail_with_diagnostics() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bad_settings = dir.path().join("bad-settings.jsonl");
    std::fs::write(
        &bad_settings,
        r#"{"version":1,"scenario":"bad-hdr","host":"offline","fixture":"rich","view":{"kind":"settings","target":"displays#hdr:DP-1"}}
{"expect":{"settings":{"display":"DP-1","hdr":true,"hardware_writes":0}},"message":"hdr unexpectedly staged"}"#,
    )
    .expect("write bad settings");
    let output = Command::new(env!("CARGO_BIN_EXE_kylver-dev-driver"))
        .current_dir(dir.path())
        .arg(&bad_settings)
        .output()
        .expect("run bad settings");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("hdr unexpectedly staged"), "{stderr}");

    let bad_launcher = dir.path().join("bad-launcher.jsonl");
    std::fs::write(
        &bad_launcher,
        r#"{"version":1,"scenario":"bad-launcher","host":"offline","fixture":"rich","view":{"kind":"launcher"},"launcher_pins":"list"}
{"key":{"text":"fjord"}}
{"fault":"remove_preceding_result"}"#,
    )
    .expect("write bad launcher");
    let output = Command::new(env!("CARGO_BIN_EXE_kylver-dev-driver"))
        .current_dir(dir.path())
        .arg(&bad_launcher)
        .output()
        .expect("run bad launcher");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no preceding search result to remove"),
        "{stderr}"
    );
}
