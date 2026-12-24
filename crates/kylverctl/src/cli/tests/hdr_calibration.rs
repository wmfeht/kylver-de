// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{CalibrationPatchEncoding, ControlResponse, HdrCommand};

use super::*;
use crate::format::format_response;

fn patch_spec(
    encoding: CalibrationPatchEncoding,
    rgb: [f32; 3],
    surround: [f32; 3],
) -> PatchSetSpec {
    PatchSetSpec {
        encoding,
        rgb,
        surround_rgb: surround,
        window_area_fraction: 0.1,
        apply_calibration_lut: false,
        ttl_secs: 10,
    }
}

#[test]
fn parses_calibration_status_reload_and_clear_requests() {
    assert_request(
        &["hdr", "calibration", "status"],
        ControlRequest::Hdr {
            command: HdrCommand::CalibrationStatus { output: None },
        },
    );
    assert_request(
        &["hdr", "calibration", "status", "--output", "DP-1", "--json"],
        ControlRequest::Hdr {
            command: HdrCommand::CalibrationStatus {
                output: Some("DP-1".to_owned()),
            },
        },
    );
    assert_request(
        &["hdr", "calibration", "reload", "--output", "DP-1"],
        ControlRequest::Hdr {
            command: HdrCommand::CalibrationReload {
                output: Some("DP-1".to_owned()),
            },
        },
    );
    assert_request(
        &["hdr", "calibration", "clear", "--output", "DP-1"],
        ControlRequest::Hdr {
            command: HdrCommand::CalibrationPatchClear {
                output: "DP-1".to_owned(),
                session_id: 0,
            },
        },
    );
    assert_request(
        &[
            "hdr",
            "calibration",
            "clear",
            "--output",
            "DP-1",
            "--session-id",
            "7",
        ],
        ControlRequest::Hdr {
            command: HdrCommand::CalibrationPatchClear {
                output: "DP-1".to_owned(),
                session_id: 7,
            },
        },
    );
}

#[test]
fn parses_patch_and_local_runner_commands() {
    assert_request(
        &[
            "hdr",
            "calibration",
            "patch",
            "--output",
            "DP-1",
            "--session-id",
            "7",
            "--encoding",
            "pq-bt2020",
            "--rgb",
            "0.5,0.5,0.5",
            "--surround",
            "0.1,0.1,0.1",
            "--area",
            "0.18",
            "--ttl-secs",
            "15",
            "--apply-lut",
        ],
        ControlRequest::Hdr {
            command: HdrCommand::CalibrationPatchSet {
                output: "DP-1".to_owned(),
                session_id: 7,
                encoding: CalibrationPatchEncoding::PqBt2020,
                rgb: [0.5, 0.5, 0.5],
                surround_rgb: [0.1, 0.1, 0.1],
                window_area_fraction: 0.18,
                apply_calibration_lut: true,
                ttl_secs: 15,
            },
        },
    );
    assert_eq!(
        (
            parse(&[
                "hdr",
                "calibrate",
                "--output",
                "DP-1",
                "--out-base",
                "/tmp/panel.v2",
            ])
            .expect("calibrate parse")
            .to_request(),
            parse(&["hdr", "verify", "--output", "DP-1"])
                .expect("verify parse")
                .to_request(),
        ),
        (None, None)
    );
}

fn patch_with<'a>(flag: &'a str, value: &'a str) -> Vec<&'a str> {
    vec![
        "hdr",
        "calibration",
        "patch",
        "--output",
        "DP-1",
        "--session-id",
        "1",
        "--encoding",
        "pq-bt2020",
        "--rgb",
        "0.5,0.5,0.5",
        flag,
        value,
    ]
}

#[test]
fn rejects_invalid_calibration_cli_flags() {
    assert_rejected(&[
        &["hdr", "calibration", "status", "--output", "   "],
        &[
            "hdr",
            "calibrate",
            "--output",
            "DP-1",
            "--out-base",
            "/tmp/x",
            "--lut-size",
            "17",
        ],
        &[
            "hdr",
            "verify",
            "--output",
            "DP-1",
            "--reading-timeout-secs",
            "0",
        ],
        &["hdr", "verify", "--output", "DP-1", "--settle-ms", "6000"],
    ]);
    for bad in [
        patch_with("--area", "0.01"),
        patch_with("--area", "1.2"),
        patch_with("--ttl-secs", "0"),
        patch_with("--ttl-secs", "61"),
        vec![
            "hdr",
            "calibration",
            "patch",
            "--output",
            "DP-1",
            "--session-id",
            "1",
            "--encoding",
            "pq-bt2020",
            "--rgb",
            "NaN,0,0",
        ],
        vec![
            "hdr",
            "calibration",
            "patch",
            "--output",
            "DP-1",
            "--session-id",
            "1",
            "--encoding",
            "pq-bt2020",
            "--rgb",
            "0.5,0.5",
        ],
    ] {
        assert!(parse(&bad).is_err(), "expected parse failure for {bad:?}");
    }
}

#[test]
fn validates_patch_encoding_bounds() {
    let valid = [
        patch_spec(
            CalibrationPatchEncoding::PqBt2020,
            [0.5, 0.5, 0.5],
            [0.0; 3],
        ),
        patch_spec(
            CalibrationPatchEncoding::LinearBt2020Nits,
            [1000.0, 500.0, 200.0],
            [0.0; 3],
        ),
    ];
    let invalid = [
        patch_spec(
            CalibrationPatchEncoding::PqBt2020,
            [1.1, 0.0, 0.0],
            [0.0; 3],
        ),
        patch_spec(CalibrationPatchEncoding::SdrRgb, [0.5; 3], [-0.1, 0.0, 0.0]),
        patch_spec(
            CalibrationPatchEncoding::LinearBt2020Nits,
            [10_001.0, 0.0, 0.0],
            [0.0; 3],
        ),
    ];
    assert!(valid.iter().all(|s| validate_patch_spec(s).is_ok()));
    assert!(invalid.iter().all(|s| validate_patch_spec(s).is_err()));
}

#[test]
fn validates_patch_spec_rejects_non_finite_surround_and_area() {
    let mut nan_area = patch_spec(CalibrationPatchEncoding::PqBt2020, [0.5; 3], [0.0; 3]);
    nan_area.window_area_fraction = f32::NAN;
    let mut inf_area = nan_area;
    inf_area.window_area_fraction = f32::INFINITY;
    let mut neg_inf_area = nan_area;
    neg_inf_area.window_area_fraction = f32::NEG_INFINITY;
    let cases = [
        patch_spec(
            CalibrationPatchEncoding::PqBt2020,
            [0.5; 3],
            [f32::NAN, 0.0, 0.0],
        ),
        patch_spec(
            CalibrationPatchEncoding::PqBt2020,
            [0.5; 3],
            [0.0, f32::INFINITY, 0.0],
        ),
        patch_spec(
            CalibrationPatchEncoding::LinearBt2020Nits,
            [100.0; 3],
            [0.0, 0.0, f32::NEG_INFINITY],
        ),
        nan_area,
        inf_area,
        neg_inf_area,
    ];
    assert!(cases.iter().all(|s| validate_patch_spec(s).is_err()));
}

#[test]
fn validate_request_formats_json_error_when_requested() {
    let cli = parse(&[
        "--json",
        "hdr",
        "calibration",
        "patch",
        "--output",
        "DP-1",
        "--session-id",
        "1",
        "--encoding",
        "pq-bt2020",
        "--rgb",
        "2.0,0.0,0.0",
    ])
    .expect("parse out-of-range patch");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = crate::execute(&cli, &mut out, &mut err);
    assert_eq!(code, std::process::ExitCode::FAILURE);
    assert!(out.is_empty());
    let parsed: ControlResponse = serde_json::from_slice(&err).expect("json error response");
    assert!(matches!(
        parsed,
        ControlResponse::Err { ref message } if message.contains("rgb components")
    ));
}

#[test]
fn formats_calibration_status_and_reload_responses() {
    let status_resp = ControlResponse::ok_data(
        "hdr-calibration-status",
        serde_json::json!({
            "outputs": [{
                "output": "DP-1",
                "hdr_enabled": true,
                "calibration_enabled": true,
                "active_lut": {
                    "profile": "panel-hdr.cube",
                    "lut_3d_size": 33,
                    "shaper_mode": "pq",
                    "tetrahedral": true
                },
                "active_patch": {
                    "session_id": 9,
                    "encoding": "pq-bt2020",
                    "remaining_ms": 8200
                }
            }]
        }),
    );
    let status_req = ControlRequest::Hdr {
        command: HdrCommand::CalibrationStatus { output: None },
    };
    let table = format_response(&status_req, &status_resp, false).expect("status table");
    let status_json = format_response(&status_req, &status_resp, true).expect("status json");
    let expected = [
        "DP-1",
        "panel-hdr.cube (33^3)",
        "pq (tetra)",
        "pq-bt2020 s=9 (8200ms)",
    ];
    assert!(expected.iter().all(|needle| table.contains(needle)));
    assert_eq!(
        serde_json::from_str::<ControlResponse>(&status_json).expect("json round-trip"),
        status_resp
    );

    let reload_resp = ControlResponse::ok_data(
        "reload",
        serde_json::json!({
            "outputs": [{ "output": "DP-1", "hdr_enabled": true, "calibration_enabled": true }],
            "errors": ["DP-1: bad cube"]
        }),
    );
    let reload_text = format_response(
        &ControlRequest::Hdr {
            command: HdrCommand::CalibrationReload { output: None },
        },
        &reload_resp,
        false,
    )
    .expect("reload human");
    assert!(reload_text.contains("Errors:") && reload_text.contains("DP-1: bad cube"));
}

#[test]
fn formats_calibration_patch_set_and_clear_responses() {
    let patch_resp = ControlResponse::ok_data(
        "patch",
        serde_json::json!({
            "output": "DP-1",
            "session_id": 9,
            "revision": 3,
            "encoding": "pq-bt2020",
            "rgb": [0.5, 0.25, 0.0],
            "apply_calibration_lut": true,
            "remaining_ms": 9500
        }),
    );
    let patch_text = format_response(
        &ControlRequest::Hdr {
            command: HdrCommand::CalibrationPatchSet {
                output: "DP-1".to_owned(),
                session_id: 9,
                encoding: CalibrationPatchEncoding::PqBt2020,
                rgb: [0.5, 0.25, 0.0],
                surround_rgb: [0.0; 3],
                window_area_fraction: 0.1,
                apply_calibration_lut: true,
                ttl_secs: 10,
            },
        },
        &patch_resp,
        false,
    )
    .expect("patch human");
    assert!(patch_text.contains("Patch set on DP-1") && patch_text.contains("lut=on"));

    let clear_resp = ControlResponse::ok_data(
        "clear",
        serde_json::json!({ "output": "DP-1", "session_id": 9, "cleared": true }),
    );
    let clear_text = format_response(
        &ControlRequest::Hdr {
            command: HdrCommand::CalibrationPatchClear {
                output: "DP-1".to_owned(),
                session_id: 9,
            },
        },
        &clear_resp,
        false,
    )
    .expect("clear human");
    assert!(clear_text.contains("Calibration patch cleared on DP-1 (session 9)"));
}
