// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn implicit_and_explicit_lock() {
    assert_request(
        &["lock"],
        ControlRequest::Lock {
            action: LockAction::Lock,
        },
    );
    assert_request(
        &["lock", "lock"],
        ControlRequest::Lock {
            action: LockAction::Lock,
        },
    );
}

#[test]
fn lock_status_and_wake() {
    let lock_status = parse(&["lock", "status", "--json"]).expect("lock status --json");
    assert!(lock_status.json);
    assert_eq!(
        lock_status.to_request().expect("ipc request"),
        ControlRequest::Lock {
            action: LockAction::Status,
        }
    );
    assert_request(
        &["lock", "wake"],
        ControlRequest::Lock {
            action: LockAction::Wake,
        },
    );
}

#[test]
fn dpms_switching_with_optional_output() {
    assert_request(
        &["dpms", "on"],
        ControlRequest::Dpms {
            action: DpmsAction::On,
            output: None,
        },
    );
    assert_request(
        &["dpms", "off", "--output", "DP-1"],
        ControlRequest::Dpms {
            action: DpmsAction::Off,
            output: Some("DP-1".to_owned()),
        },
    );
    assert_request(
        &["dpms", "--output", "eDP-1", "toggle"],
        ControlRequest::Dpms {
            action: DpmsAction::Toggle,
            output: Some("eDP-1".to_owned()),
        },
    );
}

#[test]
fn dpms_status_with_output_and_json() {
    let dpms_status =
        parse(&["dpms", "status", "--output", "HDMI-A-1", "--json"]).expect("dpms status");
    assert!(dpms_status.json);
    assert_eq!(
        dpms_status.to_request().expect("ipc request"),
        ControlRequest::Dpms {
            action: DpmsAction::Status,
            output: Some("HDMI-A-1".to_owned()),
        }
    );
}

#[test]
fn rejects_invalid_lock_and_dpms_commands() {
    assert_rejected(&[
        &["dpms"],
        &["dpms", "off", "--output", "   "],
        &["dpms", "invalid"],
        &["lock", "unlock"],
    ]);
}
