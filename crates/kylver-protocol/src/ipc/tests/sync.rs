// SPDX-License-Identifier: MIT

use serde_json::json;

use super::*;

#[test]
fn sync_mode_wire_strings_round_trip() {
    let modes = [
        (SyncTargetMode::Auto, "auto"),
        (SyncTargetMode::Enabled, "enabled"),
        (SyncTargetMode::Disabled, "disabled"),
    ];
    assert_eq!(SyncTargetMode::default(), SyncTargetMode::Auto);
    for (mode, expected) in modes {
        assert_eq!(mode.as_str(), expected);
        assert_eq!(mode.to_string(), expected);
        assert_wire_string(mode, expected);
    }
}

fn assert_tone_conversions(override_val: SyncToneOverride, expected_tone: Option<ThemeTone>) {
    assert_eq!(override_val.as_tone(), expected_tone);
    assert_eq!(SyncToneOverride::from_option(expected_tone), override_val);
    assert_eq!(SyncToneOverride::from(expected_tone), override_val);
    if let Some(tone) = expected_tone {
        assert_eq!(SyncToneOverride::from(tone), override_val);
    }
}

#[test]
fn sync_tone_wire_strings_and_conversions_round_trip() {
    let tones = [
        (SyncToneOverride::Inherit, "inherit", None),
        (
            SyncToneOverride::Default,
            "default",
            Some(ThemeTone::Default),
        ),
        (SyncToneOverride::Darker, "darker", Some(ThemeTone::Darker)),
        (
            SyncToneOverride::Lighter,
            "lighter",
            Some(ThemeTone::Lighter),
        ),
        (
            SyncToneOverride::Contrast,
            "contrast",
            Some(ThemeTone::Contrast),
        ),
    ];
    assert_eq!(SyncToneOverride::default(), SyncToneOverride::Inherit);
    for (override_val, expected, expected_tone) in tones {
        assert_eq!(override_val.as_str(), expected);
        assert_eq!(override_val.to_string(), expected);
        assert_tone_conversions(override_val, expected_tone);
        assert_wire_string(override_val, expected);
    }
    assert!(serde_json::from_str::<SyncToneOverride>(r#""neon""#).is_err());
}

#[test]
fn sync_state_wire_strings_round_trip() {
    let states = [
        (SyncTargetState::Ok, "ok"),
        (SyncTargetState::Skipped, "skipped"),
        (SyncTargetState::Conflict, "conflict"),
        (SyncTargetState::Error, "error"),
        (SyncTargetState::NotDetected, "not-detected"),
        (SyncTargetState::Disabled, "disabled"),
        (SyncTargetState::NeverRun, "never-run"),
    ];
    assert_eq!(SyncTargetState::default(), SyncTargetState::NeverRun);
    for (state, expected) in states {
        assert_eq!(state.as_str(), expected);
        assert_eq!(state.to_string(), expected);
        assert_wire_string(state, expected);
    }
}

#[track_caller]
fn assert_sync_round_trip(command: SyncCommand) {
    assert!(
        command.validate().is_ok(),
        "valid SyncCommand must pass validate(): {command:?}"
    );
    assert_round_trip(&command);
    assert_round_trip(&ControlRequest::Sync { command });
}

#[test]
fn sync_queries_and_runs_round_trip() {
    for command in [
        SyncCommand::List,
        SyncCommand::Status,
        SyncCommand::Preview { target: None },
        SyncCommand::Preview {
            target: Some("kylver.kitty".to_owned()),
        },
        SyncCommand::Run {
            target: None,
            force: false,
        },
        SyncCommand::Run {
            target: Some("kylver.gtk".to_owned()),
            force: true,
        },
    ] {
        assert_sync_round_trip(command);
    }
}

#[test]
fn sync_mode_and_tone_commands_round_trip() {
    for (target, mode) in [
        ("kylver.kitty", SyncTargetMode::Auto),
        ("kylver.zed", SyncTargetMode::Disabled),
        ("kylver.ghostty", SyncTargetMode::Enabled),
    ] {
        assert_sync_round_trip(SyncCommand::SetMode {
            target: target.to_owned(),
            mode,
        });
    }
    for tone in [
        SyncToneOverride::Default,
        SyncToneOverride::Darker,
        SyncToneOverride::Lighter,
        SyncToneOverride::Contrast,
    ] {
        assert_sync_round_trip(SyncCommand::SetTone { target: None, tone });
    }
    assert_sync_round_trip(SyncCommand::SetTone {
        target: Some("kylver.kitty".to_owned()),
        tone: SyncToneOverride::Inherit,
    });
}

#[test]
fn sync_settings_and_reset_commands_round_trip() {
    for (target, key, value) in [
        ("kylver.kitty", "sync_font", json!(true)),
        ("kylver.kitty", "opacity_override", json!(0.85)),
        ("kylver.kitty", "palette_style", json!("muted")),
        ("kylver.zed", "extra_keys", json!(["a", "b"])),
        ("kylver.zed", "overrides", json!({ "nested": 42 })),
    ] {
        assert_sync_round_trip(SyncCommand::SetSetting {
            target: target.to_owned(),
            key: key.to_owned(),
            value,
        });
    }
    for command in [
        SyncCommand::ResetSettings {
            target: "kylver.kitty".to_owned(),
        },
        SyncCommand::Revert {
            target: "kylver.kitty".to_owned(),
            mode: SyncRevertMode::Safe,
        },
        SyncCommand::Revert {
            target: "kylver.kitty".to_owned(),
            mode: SyncRevertMode::Force,
        },
        SyncCommand::Revert {
            target: "kylver.kitty".to_owned(),
            mode: SyncRevertMode::Keep,
        },
        SyncCommand::Reload,
    ] {
        assert_sync_round_trip(command);
    }
}

#[test]
fn inherit_requires_a_target() {
    let invalid_global_inherit = SyncCommand::SetTone {
        target: None,
        tone: SyncToneOverride::Inherit,
    };
    assert!(
        invalid_global_inherit.validate().is_err(),
        "global SetTone with Inherit must fail validate()"
    );
    let valid_target_inherit = SyncCommand::SetTone {
        target: Some("kylver.kitty".to_owned()),
        tone: SyncToneOverride::Inherit,
    };
    assert!(
        valid_target_inherit.validate().is_ok(),
        "per-target SetTone with Inherit must pass validate()"
    );
}

#[test]
fn sync_list_and_preview_omit_absent_target() {
    assert_eq!(
        serde_json::to_string(&ControlRequest::Sync {
            command: SyncCommand::List,
        })
        .expect("serialize sync list"),
        r#"{"cmd":"sync","command":{"op":"list"}}"#
    );
    assert_eq!(
        serde_json::to_string(&ControlRequest::Sync {
            command: SyncCommand::Preview { target: None },
        })
        .expect("serialize sync preview"),
        r#"{"cmd":"sync","command":{"op":"preview"}}"#
    );
}

#[test]
fn sync_set_tone_wire_format_distinguishes_global_and_target() {
    assert_eq!(
        serde_json::to_string(&ControlRequest::Sync {
            command: SyncCommand::SetTone {
                target: None,
                tone: SyncToneOverride::Contrast,
            },
        })
        .expect("serialize global set-tone"),
        r#"{"cmd":"sync","command":{"op":"set-tone","tone":"contrast"}}"#
    );
    assert_eq!(
        serde_json::to_string(&ControlRequest::Sync {
            command: SyncCommand::SetTone {
                target: Some("kylver.kitty".to_owned()),
                tone: SyncToneOverride::Inherit,
            },
        })
        .expect("serialize per-target inherit set-tone"),
        r#"{"cmd":"sync","command":{"op":"set-tone","target":"kylver.kitty","tone":"inherit"}}"#
    );
}

#[test]
fn sync_run_defaults_to_all_targets_without_force() {
    assert_eq!(
        serde_json::from_str::<ControlRequest>(r#"{"cmd":"sync","command":{"op":"run"}}"#)
            .expect("deserialize sync run with omitted defaults"),
        ControlRequest::Sync {
            command: SyncCommand::Run {
                target: None,
                force: false,
            },
        }
    );
}

#[test]
fn sync_status_round_trips_and_omits_absent_fields() {
    let status_snapshot = SyncStatusSnapshot {
        enabled: true,
        auto_sync_on_change: true,
        global_tone: ThemeTone::Darker,
        last_context_hash: Some("sha256:abcdef0123456789".to_owned()),
        targets: vec![
            SyncTargetSummary {
                id: "kylver.kitty".to_owned(),
                name: "Kitty Terminal".to_owned(),
                category: "terminal".to_owned(),
                source: "bundled".to_owned(),
                mode: SyncTargetMode::Auto,
                tone_override: Some(ThemeTone::Contrast),
                effective_tone: ThemeTone::Contrast,
                detected: true,
                active: true,
                status: SyncTargetState::Ok,
                last_run_unix: Some(1_797_200_000),
                last_error: None,
                conflict_paths: Vec::new(),
                owned_file_count: 2,
            },
            SyncTargetSummary {
                id: "kylver.zed".to_owned(),
                name: "Zed Editor".to_owned(),
                category: "editor".to_owned(),
                source: "user".to_owned(),
                mode: SyncTargetMode::Enabled,
                tone_override: None,
                effective_tone: ThemeTone::Darker,
                detected: true,
                active: true,
                status: SyncTargetState::Conflict,
                last_run_unix: Some(1_797_200_050),
                last_error: Some("manual edit detected".to_owned()),
                conflict_paths: vec!["/home/user/.config/zed/settings.json".to_owned()],
                owned_file_count: 1,
            },
        ],
    };

    assert_round_trip(&status_snapshot);
    assert!(
        !serde_json::to_string(&status_snapshot.targets[0])
            .expect("serialize first target")
            .contains("\"last_error\""),
        "None last_error must be omitted from JSON"
    );
    assert!(
        !serde_json::to_string(&status_snapshot.targets[1])
            .expect("serialize second target")
            .contains("\"tone_override\""),
        "None tone_override must be omitted from JSON"
    );
}

#[test]
fn empty_sync_status_uses_defaults() {
    let empty_status: SyncStatusSnapshot =
        serde_json::from_str("{}").expect("empty SyncStatusSnapshot defaults cleanly");
    assert_eq!(empty_status, SyncStatusSnapshot::default());
}

#[test]
fn sync_preview_report_round_trips() {
    let preview_report = SyncPreviewReport {
        global_tone: ThemeTone::Lighter,
        targets: vec![
            SyncTargetPreview {
                target_id: "kylver.kitty".to_owned(),
                detected: true,
                active: true,
                effective_tone: ThemeTone::Lighter,
                files: vec![SyncFileDiff {
                    path: "/home/user/.config/kitty/kylver-theme.conf".to_owned(),
                    op_kind: "write".to_owned(),
                    changed: true,
                    conflict: false,
                    unified_diff: "--- a\n+++ b\n@@ -1 +1 @@\n-old\n+new\n".to_owned(),
                }],
                gsettings: Vec::new(),
                reloads: vec!["signal:kitty:USR1".to_owned()],
                error: None,
            },
            SyncTargetPreview {
                target_id: "kylver.gtk".to_owned(),
                detected: true,
                active: true,
                effective_tone: ThemeTone::Contrast,
                files: Vec::new(),
                gsettings: vec!["org.gnome.desktop.interface color-scheme=prefer-dark".to_owned()],
                reloads: Vec::new(),
                error: Some("sandbox validation failed".to_owned()),
            },
        ],
    };

    assert_round_trip(&preview_report);
}

#[test]
fn sync_run_report_round_trips_standalone_and_as_response_data() {
    let run_report = SyncRunReport {
        targets: vec![
            SyncTargetRunOutcome {
                target_id: "kylver.kitty".to_owned(),
                status: SyncTargetState::Ok,
                files_written: 1,
                files_unchanged: 1,
                gsettings_changed: 0,
                reloads_fired: 1,
                conflicts: Vec::new(),
                error: None,
            },
            SyncTargetRunOutcome {
                target_id: "kylver.zed".to_owned(),
                status: SyncTargetState::Conflict,
                files_written: 0,
                files_unchanged: 0,
                gsettings_changed: 0,
                reloads_fired: 0,
                conflicts: vec!["/home/user/.config/zed/settings.json".to_owned()],
                error: None,
            },
        ],
    };

    assert_round_trip(&run_report);

    // Verify wrapping DTOs inside ControlResponse::ok_data round-trips cleanly.
    let resp = ControlResponse::ok_data(
        "sync run complete",
        serde_json::to_value(&run_report).expect("run report to Value"),
    );
    let resp_json = serde_json::to_string(&resp).expect("serialize ControlResponse");
    let decoded_resp: ControlResponse =
        serde_json::from_str(&resp_json).expect("deserialize ControlResponse");
    assert_eq!(decoded_resp, resp);
    if let ControlResponse::Ok {
        data: Some(value), ..
    } = decoded_resp
    {
        let round_tripped: SyncRunReport =
            serde_json::from_value(value).expect("decode SyncRunReport from response data");
        assert_eq!(round_tripped, run_report);
    } else {
        panic!("expected ControlResponse::Ok with data");
    }
}
