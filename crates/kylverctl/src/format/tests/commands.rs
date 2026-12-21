// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{
    MonitorCommand, OutputSummary, PanelSummary, ThemeCommand, WindowSummary,
};
use serde_json::{Value, json};

use super::{ControlRequest, ControlResponse, assert_contains, format_response};
use crate::doctor::{CheckStatus, DoctorReport};
use crate::format::{format_doctor_report, format_error_response};

#[test]
fn formats_window_layout_and_shell_tables() {
    let windows = vec![
        WindowSummary {
            id: 10,
            app_id: "foot".to_owned(),
            title: "Shell".to_owned(),
            workspace_id: 1,
            focused: true,
            floating: false,
            fullscreen: false,
            maximized: false,
            urgent: false,
            geometry: [0, 0, 800, 600],
            ..WindowSummary::default()
        },
        WindowSummary {
            id: 22,
            app_id: "firefox".to_owned(),
            title: "Docs".to_owned(),
            workspace_id: 2,
            focused: false,
            floating: true,
            fullscreen: false,
            maximized: false,
            urgent: false,
            geometry: [100, 100, 900, 700],
            ..WindowSummary::default()
        },
    ];
    let win_resp = ControlResponse::ok_data(
        "windows",
        serde_json::to_value(&windows).expect("serialize windows"),
    );
    let win_table =
        format_response(&ControlRequest::WindowList, &win_resp, false).expect("window table");
    assert!(win_table.starts_with("ID  WS  APP_ID   STATE     TITLE\n"));
    assert!(win_table.contains("10  1   foot     focused   Shell"));
    assert!(win_table.contains("22  2   firefox  floating  Docs"));

    let empty_win = ControlResponse::ok_data("windows", json!([]));
    assert_eq!(
        format_response(&ControlRequest::WindowList, &empty_win, false).expect("empty windows"),
        "No open windows."
    );

    let layout_resp = ControlResponse::ok_data(
        "layouts",
        json!({ "layouts": ["master", "dwindle", "floating"], "active": "dwindle" }),
    );
    let layout_table =
        format_response(&ControlRequest::LayoutList, &layout_resp, false).expect("layout list");
    assert!(layout_table.contains("LAYOUT    STATE"));
    assert!(layout_table.contains("dwindle   active"));

    let panels = vec![PanelSummary {
        panel_id: "launcher".to_owned(),
        role: "launcher".to_owned(),
        layer: "overlay".to_owned(),
        output_name: None,
        visible: false,
        width: 640,
        height: 520,
    }];
    let shell_resp = ControlResponse::ok_data("panels", json!({ "panels": panels }));
    let shell_table =
        format_response(&ControlRequest::ShellList, &shell_resp, false).expect("shell list");
    assert!(shell_table.contains("ID        ROLE      LAYER    OUTPUT  VISIBLE  SIZE"));
    assert!(shell_table.contains("launcher  launcher  overlay  -       no       640x520"));
}

#[test]
fn formats_theme_get_from_tokens_and_summary() {
    let tokens = kylver_tokens::tokyo_night();
    let req = ControlRequest::Theme {
        command: ThemeCommand::Get,
    };
    let resp = ControlResponse::ok_data(
        "theme",
        json!({
            "active_preset": "tokyo-night",
            "revision": 4,
            "tokens": tokens,
        }),
    );
    let rendered = format_response(&req, &resp, false).expect("theme get");
    assert_contains(
        &rendered,
        &[
            "Theme:       tokyo-night (dark)",
            "Revision:    4",
            "Roundness:   100% (1.00x, base radius",
            "Surfaces:",
            "Typography:",
        ],
    );

    let direct_resp = ControlResponse::ok_data(
        "theme",
        serde_json::to_value(&tokens).expect("serialize tokens directly"),
    );
    let rendered_direct = format_response(&req, &direct_resp, false).expect("direct theme");
    assert!(rendered_direct.contains("Theme:       tokyo-night (dark)"));
    assert!(rendered_direct.contains("Glass:       frosted"));

    let summary_resp = ControlResponse::ok_data(
        "theme",
        json!({ "name": "nord", "is_light": false, "roundness_percent": 150 }),
    );
    let rendered_summary = format_response(&req, &summary_resp, false).expect("theme summary");
    assert!(rendered_summary.contains("Theme:       nord (dark)"));
    assert!(rendered_summary.contains("Roundness:   150% (1.50x)"));
}

#[test]
fn formats_action_confirmations_and_errors() {
    let ping_resp = ControlResponse::ok("pong");
    assert_eq!(
        format_response(&ControlRequest::Ping, &ping_resp, false).expect("ping"),
        "pong"
    );

    let empty_msg = ControlResponse::Ok {
        message: None,
        data: None,
    };
    assert_eq!(
        format_response(
            &ControlRequest::SwitchWorkspace {
                id: 5,
                output: None,
            },
            &empty_msg,
            false
        )
        .expect("workspace confirmation"),
        "Switched to workspace 5"
    );

    let err_resp = ControlResponse::err("unknown layout `grid`");
    assert_eq!(
        format_error_response(&err_resp, false),
        "error: unknown layout `grid`"
    );
    let err_json = format_error_response(&err_resp, true);
    let parsed: ControlResponse =
        serde_json::from_str(&err_json).expect("valid error response JSON");
    assert_eq!(parsed, err_resp);
}

#[test]
fn formats_doctor_report_human_and_json() {
    use crate::doctor::DoctorCheck;

    let report = DoctorReport::from_checks(vec![
        DoctorCheck {
            id: "binaries.required",
            category: "binaries",
            status: CheckStatus::Pass,
            summary: "All 4 required Kylver binaries found and executable".to_owned(),
            detail: Some("kylver=/usr/bin/kylver".to_owned()),
            remediation: None,
        },
        DoctorCheck {
            id: "systemd_dbus.compositor_service",
            category: "systemd_dbus",
            status: CheckStatus::Warn,
            summary: "kylver.service omits --external-shell".to_owned(),
            detail: Some("double-spawn risk".to_owned()),
            remediation: Some("Add --external-shell to ExecStart=".to_owned()),
        },
    ]);

    let human = format_doctor_report(&report, false).expect("human doctor report");

    assert_contains(
        &human,
        &[
            "Kylver Doctor: WARN (1 pass, 1 warn, 0 fail)",
            "[binaries]",
            "PASS  binaries.required",
            "[systemd_dbus]",
            "WARN  systemd_dbus.compositor_service",
            "detail: double-spawn risk",
            "fix:    Add --external-shell to ExecStart=",
        ],
    );

    let json_out = format_doctor_report(&report, true).expect("json doctor report");
    let parsed: Value = serde_json::from_str(&json_out).expect("valid doctor json");
    assert_eq!(parsed["overall"], "warn");
    assert_eq!(parsed["checks"][0]["status"], "pass");
    assert_eq!(parsed["checks"][1]["status"], "warn");
    assert_eq!(
        parsed["checks"][1]["remediation"],
        "Add --external-shell to ExecStart="
    );
}

#[test]
fn monitor_list_and_get_format_tearing_policy_and_capability() {
    let capable = OutputSummary {
        name: "DP-1".to_owned(),
        width: 2560,
        height: 1440,
        refresh_mhz: 144_000,
        scale_120: 120,
        focused: true,
        tearing: kylver_protocol::ipc::TearingPolicy::Fullscreen,
        async_flip_capable: true,
        ..OutputSummary::default()
    };
    let unsupported = OutputSummary {
        name: "eDP-1".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        tearing: kylver_protocol::ipc::TearingPolicy::Off,
        async_flip_capable: false,
        ..OutputSummary::default()
    };

    let list_out = format_response(
        &ControlRequest::Monitor {
            command: MonitorCommand::List,
        },
        &ControlResponse::ok_data(
            "ok",
            serde_json::to_value(vec![capable.clone(), unsupported.clone()])
                .expect("serialize outputs"),
        ),
        false,
    )
    .expect("format monitor list");
    assert!(list_out.contains("TEARING"));
    assert!(list_out.contains("fullscreen"));
    assert!(list_out.contains("off (unsupported)"));

    let get_capable = format_response(
        &ControlRequest::Monitor {
            command: MonitorCommand::Get {
                name: Some("DP-1".to_owned()),
            },
        },
        &ControlResponse::ok_data("ok", serde_json::to_value(&capable).expect("ser")),
        false,
    )
    .expect("format monitor get capable");
    assert!(get_capable.contains("tearing fullscreen"));
    assert!(!get_capable.contains("(unsupported)"));

    let get_unsupported = format_response(
        &ControlRequest::Monitor {
            command: MonitorCommand::Get {
                name: Some("eDP-1".to_owned()),
            },
        },
        &ControlResponse::ok_data("ok", serde_json::to_value(&unsupported).expect("ser")),
        false,
    )
    .expect("format monitor get unsupported");
    assert!(get_unsupported.contains("tearing off (unsupported)"));
}
