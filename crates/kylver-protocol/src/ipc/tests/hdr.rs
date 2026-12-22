// SPDX-License-Identifier: MIT

//! Unit tests for HDR IPC commands, JSON `ClearableF32` semantics, and snapshot schemas.

use kylver_tokens::hdr::{
    CaptureHdrPatch, ClearableF32, HdrContentPatch, HdrPatchField, MatchPattern, OutputHdrPatch,
    OutputPatchField, RecordingColorMode, SaveScopeAvailability, ScreenshotColorMode,
    SdrPatchField, SdrToHdrPatch, WindowHdrMatcher, WindowHdrRule, builtin_hdr_presets,
};

use super::*;

#[test]
fn clearable_f32_json_distinguishes_absent_null_auto_int_and_float() {
    let absent: HdrContentPatch =
        serde_json::from_str(r#"{}"#).expect("empty HdrContentPatch should parse");
    assert_eq!(absent.target_peak_nits, None);

    let null_val: HdrContentPatch = serde_json::from_str(r#"{"target_peak_nits":null}"#)
        .expect("null ClearableF32 should decode as Some(Auto)");
    assert_eq!(null_val.target_peak_nits, Some(ClearableF32::Auto));

    let auto_val: HdrContentPatch = serde_json::from_str(r#"{"target_peak_nits":"auto"}"#)
        .expect("\"auto\" ClearableF32 should decode as Some(Auto)");
    assert_eq!(auto_val.target_peak_nits, Some(ClearableF32::Auto));

    let int_val: HdrContentPatch = serde_json::from_str(r#"{"target_peak_nits":1000}"#)
        .expect("integer ClearableF32 should decode as Some(Value)");
    assert_eq!(int_val.target_peak_nits, Some(ClearableF32::Value(1000.0)));

    let float_val: CaptureHdrPatch = serde_json::from_str(r#"{"sdr_tonemap_white_nits":250.5}"#)
        .expect("float CaptureHdrPatch ClearableF32 should decode");
    assert_eq!(
        float_val.sdr_tonemap_white_nits,
        Some(ClearableF32::Value(250.5))
    );

    let capture_null: CaptureHdrPatch = serde_json::from_str(r#"{"sdr_tonemap_white_nits":null}"#)
        .expect("null CaptureHdrPatch ClearableF32 should decode as Some(Auto)");
    assert_eq!(
        capture_null.sdr_tonemap_white_nits,
        Some(ClearableF32::Auto)
    );
}

#[test]
fn all_eighteen_hdr_commands_round_trip() {
    let commands = [
        HdrCommand::Status,
        HdrCommand::Reload,
        HdrCommand::Popover {
            action: HdrPopoverAction::Toggle,
            window_id: Some(7),
        },
        HdrCommand::OutputGet {
            output: "DP-1".to_owned(),
        },
        HdrCommand::OutputSet {
            output: "DP-1".to_owned(),
            patch: OutputHdrPatch {
                peak_luminance_nits: Some(ClearableF32::Value(1000.0)),
                global_hdr_luminance_scale: Some(0.75),
                clear_fields: vec![OutputPatchField::MinLuminanceNits],
                ..OutputHdrPatch::default()
            },
        },
        HdrCommand::DefaultsSet {
            sdr: Some(SdrToHdrPatch {
                clear_fields: vec![SdrPatchField::Contrast],
                ..SdrToHdrPatch::default()
            }),
            hdr: Some(HdrContentPatch {
                clear_fields: vec![HdrPatchField::MidtoneGamma],
                ..HdrContentPatch::default()
            }),
        },
        HdrCommand::CaptureGet,
        HdrCommand::CaptureSet {
            patch: CaptureHdrPatch {
                screenshot_mode: Some(ScreenshotColorMode::Both),
                recording_color_mode: Some(RecordingColorMode::Hdr10),
                sdr_tonemap_white_nits: Some(ClearableF32::Auto),
                bypass_sdr_to_hdr_on_window_capture: Some(true),
            },
        },
        HdrCommand::WindowGet {
            window_id: Some(12),
        },
        HdrCommand::WindowSet {
            window_id: None,
            sdr: Some(SdrToHdrPatch {
                sdr_white_nits: Some(240.0),
                ..SdrToHdrPatch::default()
            }),
            hdr: None,
        },
        HdrCommand::WindowSave {
            window_id: Some(12),
            scope: HdrSaveScope::Window,
            label: Some("Game".to_owned()),
            output_scoped: true,
        },
        HdrCommand::WindowReset {
            window_id: Some(12),
            delete_saved: true,
        },
        HdrCommand::RuleList,
        HdrCommand::RuleUpsert {
            rule: WindowHdrRule {
                id: "app:mpv".to_owned(),
                label: "mpv".to_owned(),
                enabled: true,
                matcher: WindowHdrMatcher {
                    app_id: MatchPattern::Exact("mpv".to_owned()),
                    title: None,
                    output_name: None,
                    output_serial: None,
                },
                sdr: SdrToHdrPatch::default(),
                hdr: HdrContentPatch::default(),
                session_gen: 0,
            },
        },
        HdrCommand::RuleDelete {
            id: "app:mpv".to_owned(),
        },
        HdrCommand::PresetList,
        HdrCommand::PresetApply {
            target: HdrPresetTarget::Window { window_id: 12 },
            slug: "cinema".to_owned(),
        },
        HdrCommand::SimulateNested { enabled: true },
    ];

    assert_eq!(commands.len(), 18);
    for command in commands {
        assert_round_trip(&ControlRequest::Hdr { command });
    }
}

#[test]
fn calibration_hdr_commands_round_trip() {
    let commands = [
        HdrCommand::CalibrationStatus { output: None },
        HdrCommand::CalibrationStatus {
            output: Some("DP-1".to_owned()),
        },
        HdrCommand::CalibrationReload {
            output: Some("DP-1".to_owned()),
        },
        HdrCommand::CalibrationPatchSet {
            output: "DP-1".to_owned(),
            session_id: 42,
            encoding: CalibrationPatchEncoding::PqBt2020,
            rgb: [0.5807, 0.5807, 0.5807],
            surround_rgb: [0.0, 0.0, 0.0],
            window_area_fraction: 0.10,
            apply_calibration_lut: false,
            ttl_secs: 15,
        },
        HdrCommand::CalibrationPatchClear {
            output: "DP-1".to_owned(),
            session_id: 42,
        },
    ];
    for command in commands {
        assert_round_trip(&ControlRequest::Hdr { command });
    }
}

#[test]
fn calibration_patch_encoding_and_defaults_round_trip() {
    for (enc, expected) in [
        (CalibrationPatchEncoding::PqBt2020, "\"pq-bt2020\""),
        (
            CalibrationPatchEncoding::LinearBt2020Nits,
            "\"linear-bt2020-nits\"",
        ),
        (CalibrationPatchEncoding::SdrRgb, "\"sdr-rgb\""),
    ] {
        let json = serde_json::to_string(&enc).expect("encode");
        assert_eq!(json, expected);
        let decoded: CalibrationPatchEncoding = serde_json::from_str(&json).expect("decode");
        assert_eq!(decoded, enc);
    }

    let raw = r#"{
        "op": "calibration-patch-set",
        "output": "DP-1",
        "session_id": 7,
        "encoding": "sdr-rgb",
        "rgb": [0.5, 0.5, 0.5]
    }"#;
    let parsed: HdrCommand = serde_json::from_str(raw).expect("defaults should apply");
    assert_eq!(
        parsed,
        HdrCommand::CalibrationPatchSet {
            output: "DP-1".to_owned(),
            session_id: 7,
            encoding: CalibrationPatchEncoding::SdrRgb,
            rgb: [0.5, 0.5, 0.5],
            surround_rgb: [0.0, 0.0, 0.0],
            window_area_fraction: 0.10,
            apply_calibration_lut: false,
            ttl_secs: 10,
        }
    );
}

#[test]
fn hdr_popover_snapshot_and_screenshot_saved_hdr_path_round_trip() {
    let snap = HdrPopoverStateSnapshot {
        target_window_id: Some(99),
        target_window_title: "Dialog".to_owned(),
        target_app_id: "game".to_owned(),
        target_content_is_hdr: true,
        target_content_transfer: "PQ".to_owned(),
        target_content_primaries: "BT.2020".to_owned(),
        target_content_max_nits: Some(1000),
        output_name: "DP-1".to_owned(),
        output_hdr_capable: true,
        output_hdr_enabled: true,
        output_hdr_active: true,
        output_effective_peak_nits: 1000,
        inherited_from_window_title: Some("Main Game".to_owned()),
        save_scope_availability: SaveScopeAvailability {
            app_global: false,
            app_output: false,
            window_global: true,
            window_output: true,
        },
        can_delete_saved_rule: false,
        revert_pending: Some(HdrRevertPendingSnapshot {
            output_name: "DP-1".to_owned(),
            remaining_secs: 15,
            error_message: None,
        }),
        ab_bypass: true,
        presets: builtin_hdr_presets(),
        ..HdrPopoverStateSnapshot::default()
    };
    assert_round_trip(&snap);

    let event = CaptureEventPayload::ScreenshotSaved {
        path: "/tmp/shot.png".to_owned(),
        hdr_path: Some("/tmp/shot-hdr.png".to_owned()),
        width: 3840,
        height: 2160,
        copied_to_clipboard: true,
        annotate: true,
    };
    assert_round_trip(&event);

    // Legacy payloads without hdr_path still deserialize cleanly.
    let legacy: CaptureEventPayload = serde_json::from_str(
        r#"{"kind":"screenshot-saved","path":"/tmp/old.png","width":800,"height":600,"copied_to_clipboard":false}"#,
    )
    .expect("legacy ScreenshotSaved should parse");
    assert_eq!(
        legacy,
        CaptureEventPayload::ScreenshotSaved {
            path: "/tmp/old.png".to_owned(),
            hdr_path: None,
            width: 800,
            height: 600,
            copied_to_clipboard: false,
            annotate: false,
        }
    );
}

#[test]
fn output_and_window_summaries_preserve_eq_and_default_hdr_fields() {
    fn assert_eq_bound<T: Eq>() {}
    assert_eq_bound::<OutputSummary>();
    assert_eq_bound::<WindowSummary>();

    let out = OutputSummary {
        name: "DP-1".to_owned(),
        hdr_capable: true,
        hdr_enabled: true,
        hdr_active: true,
        edid_max_luminance_nits: Some(1000),
        edid_max_fall_nits: Some(260),
        edid_min_luminance_10000th_nits: Some(1),
        effective_peak_nits: 1000,
        output_bpc: 10,
        hdr_revert_remaining_secs: Some(12),
        ..OutputSummary::default()
    };
    assert_round_trip(&out);

    let win = WindowSummary {
        id: 7,
        output_name: "DP-1".to_owned(),
        content_is_hdr: true,
        content_transfer: "PQ".to_owned(),
        content_primaries: "BT.2020".to_owned(),
        content_max_nits: Some(1000),
        hdr_override_source: "saved-rule".to_owned(),
        has_hdr_override: true,
        ..WindowSummary::default()
    };
    assert_round_trip(&win);
}
