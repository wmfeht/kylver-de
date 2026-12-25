// SPDX-License-Identifier: MIT

use std::process::Command;

fn driver() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kylver-dev-driver"));
    command
        .env("KYLVER_BROKER_SOCKET", "/nonexistent")
        .env("WAYLAND_DISPLAY", "test-parent")
        .arg("--list")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/scenarios/audio/mute-preserves-volume.jsonl"
        ));
    command
}

#[test]
fn child_isolated_from_parent_and_selection_is_explicit() {
    let output = driver()
        .args(["--select", "mute-preserves-volume/compact"])
        .output()
        .expect("driver");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"mute-preserves-volume/compact\n");
    let output = driver()
        .args(["--select", "unknown"])
        .output()
        .expect("driver");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
}

#[test]
fn refuses_to_run_as_worker_in_parent_environment() {
    let output = driver()
        .env("KYLVER_DRIVER_PRIVATE_HOME", "/tmp")
        .output()
        .expect("driver");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
}
