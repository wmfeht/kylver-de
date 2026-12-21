// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{
    CompositorSnapshot, DpmsAction, LockAction, NightLightCommand, NightLightSnapshot,
};
use serde_json::json;

use super::{ControlRequest, ControlResponse, assert_contains, format_response};

#[test]
fn formats_night_light_status_and_actions() {
    let snap = NightLightSnapshot {
        enabled: true,
        active: true,
        mode: "auto-solar".to_owned(),
        effective_kelvin: 3400,
        target_night_kelvin: 3400,
        hardware_ctm_active: true,
        yielded_outputs: vec!["DP-1".to_owned()],
        next_transition_unix: Some(1_742_500_000),
    };
    let resp = ControlResponse::ok_data(
        "night-light",
        serde_json::to_value(&snap).expect("serialize night light snapshot"),
    );
    let req = ControlRequest::NightLight {
        command: NightLightCommand::Get,
    };
    let human = format_response(&req, &resp, false).expect("human night-light status");
    assert_contains(
        &human,
        &[
            "State:       on (active)",
            "Mode:        auto-solar",
            "Temperature: 3400K (target: 3400K)",
            "Backend:     hardware CTM",
            "Yielded:     DP-1",
            "Next Change: unix 1742500000",
        ],
    );

    let json_out = format_response(&req, &resp, true).expect("json night-light status");
    let parsed: ControlResponse = serde_json::from_str(&json_out).expect("valid json");
    assert_eq!(parsed, resp);

    check_night_light_actions();
}

fn check_night_light_actions() {
    let empty_ok = ControlResponse::Ok {
        message: None,
        data: None,
    };
    assert_eq!(
        format_response(
            &ControlRequest::NightLight {
                command: NightLightCommand::On,
            },
            &empty_ok,
            false
        )
        .expect("night-light on"),
        "Night Light enabled"
    );
    assert_eq!(
        format_response(
            &ControlRequest::NightLight {
                command: NightLightCommand::Off,
            },
            &empty_ok,
            false
        )
        .expect("night-light off"),
        "Night Light disabled"
    );
    assert_eq!(
        format_response(
            &ControlRequest::NightLight {
                command: NightLightCommand::Toggle,
            },
            &empty_ok,
            false
        )
        .expect("night-light toggle"),
        "Toggled Night Light"
    );
}

#[test]
fn formats_lock_dpms_and_status_session_state() {
    let status_snap = CompositorSnapshot {
        wayland_display: "wayland-2".to_owned(),
        outputs: vec![kylver_protocol::ipc::OutputSummary {
            name: "DP-1".to_owned(),
            focused: true,
            active_workspace: 1,
            active_layout: "master".to_owned(),
            ..kylver_protocol::ipc::OutputSummary::default()
        }],
        theme_name: "kylver-dark".to_owned(),
        roundness_percent: 100,
        locked: true,
        dpms_on: false,
        ..CompositorSnapshot::default()
    };
    let status_resp = ControlResponse::ok_data(
        "status",
        serde_json::to_value(&status_snap).expect("serialize snapshot"),
    );
    let rendered_status =
        format_response(&ControlRequest::Status, &status_resp, false).expect("format status");
    assert!(rendered_status.contains("Session:    locked (DPMS: off)"));

    check_lock_status();
    check_dpms_status();
}

fn check_lock_status() {
    let lock_req = ControlRequest::Lock {
        action: LockAction::Status,
    };
    let lock_resp = ControlResponse::ok_data(
        "lock-status",
        json!({
            "locked": true,
            "phase": "locked",
            "secure": true,
            "dpms_on": true,
        }),
    );
    let rendered_lock = format_response(&lock_req, &lock_resp, false).expect("format lock status");
    assert!(rendered_lock.contains("Locked:     yes (phase: locked, secure: yes)"));
    assert!(rendered_lock.contains("DPMS:       on"));

    let unlocked_resp = ControlResponse::ok_data(
        "lock-status",
        json!({
            "locked": false,
            "phase": "unlocked",
            "secure": false,
            "dpms_on": true,
        }),
    );
    let rendered_unlocked =
        format_response(&lock_req, &unlocked_resp, false).expect("format unlocked status");
    assert!(rendered_unlocked.contains("Locked:     no (phase: unlocked)"));
}

fn check_dpms_status() {
    let dpms_req = ControlRequest::Dpms {
        action: DpmsAction::Status,
        output: Some("DP-2".to_owned()),
    };
    let dpms_resp = ControlResponse::ok_data(
        "dpms-status",
        json!({
            "dpms_on": false,
            "output": "DP-2",
        }),
    );
    let rendered_dpms = format_response(&dpms_req, &dpms_resp, false).expect("format dpms status");
    assert_eq!(rendered_dpms, "DPMS:       off (output: DP-2)");

    let dpms_global = ControlResponse::ok_data("dpms-status", json!({ "dpms_on": true }));
    let rendered_global = format_response(
        &ControlRequest::Dpms {
            action: DpmsAction::Status,
            output: None,
        },
        &dpms_global,
        false,
    )
    .expect("format global dpms status");
    assert_eq!(rendered_global, "DPMS:       on");
}
