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
