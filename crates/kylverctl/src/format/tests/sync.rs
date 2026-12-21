// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{
    SyncCommand, SyncFileDiff, SyncPreviewReport, SyncRunReport, SyncStatusSnapshot,
    SyncTargetMode, SyncTargetPreview, SyncTargetRunOutcome, SyncTargetState, SyncTargetSummary,
    SyncToneOverride,
};
use kylver_tokens::ThemeTone;
use serde_json::json;

use super::{ControlRequest, ControlResponse, assert_contains, format_response};

fn sync_snapshot() -> SyncStatusSnapshot {
    SyncStatusSnapshot {
        enabled: true,
        auto_sync_on_change: true,
        global_tone: ThemeTone::Darker,
        last_context_hash: Some("sha256:deadbeef".to_owned()),
        targets: vec![
            SyncTargetSummary {
                id: "kylver.kitty".to_owned(),
                name: "Kitty Terminal".to_owned(),
                category: "terminal".to_owned(),
                source: "bundled".to_owned(),
                mode: SyncTargetMode::Auto,
                tone_override: None,
                effective_tone: ThemeTone::Darker,
                detected: true,
                active: true,
                status: SyncTargetState::Ok,
                last_run_unix: Some(1_797_200_000),
                last_error: None,
                conflict_paths: Vec::new(),
                owned_file_count: 2,
            },
            SyncTargetSummary {
                id: "kylver.ghostty".to_owned(),
                name: "Ghostty".to_owned(),
                category: "terminal".to_owned(),
                source: "user".to_owned(),
                mode: SyncTargetMode::Enabled,
                tone_override: Some(ThemeTone::Contrast),
                effective_tone: ThemeTone::Contrast,
                detected: true,
                active: true,
                status: SyncTargetState::Conflict,
                last_run_unix: Some(1_797_200_000),
                last_error: None,
                conflict_paths: vec!["/home/u/.config/ghostty/kylver-theme".to_owned()],
                owned_file_count: 1,
            },
            SyncTargetSummary {
                id: "kylver.zed".to_owned(),
                name: "Zed".to_owned(),
                category: "editor".to_owned(),
                source: "bundled".to_owned(),
                mode: SyncTargetMode::Auto,
                tone_override: None,
                effective_tone: ThemeTone::Darker,
                detected: false,
                active: false,
                status: SyncTargetState::Error,
                last_run_unix: None,
                last_error: Some("bad json".to_owned()),
                conflict_paths: Vec::new(),
                owned_file_count: 0,
            },
        ],
    }
}

#[test]
fn formats_sync_list_status_reload_and_set_mode_responses() {
    let snapshot = sync_snapshot();

    let resp = ControlResponse::ok_data(
        "ok",
        serde_json::to_value(&snapshot).expect("serialize SyncStatusSnapshot"),
    );

    let list_human = format_response(
        &ControlRequest::Sync {
            command: SyncCommand::List,
        },
        &resp,
        false,
    )
    .expect("format sync list");
    assert_contains(
        &list_human,
        &[
            "ID",
            "kylver.kitty",
            "contrast (override)",
            "1 conflict: /home/u/.config/ghostty/kylver-theme",
            "error: bad json",
        ],
    );

    check_status(&resp);
    check_mode_and_reload(&resp);
}

fn check_status(resp: &ControlResponse) {
    let status_human = format_response(
        &ControlRequest::Sync {
            command: SyncCommand::Status,
        },
        resp,
        false,
    )
    .expect("format sync status");
    assert_contains(
        &status_human,
        &[
            "Sync:       enabled (auto-sync: on)",
            "Tone:       darker",
            "Context:    sha256:deadbeef",
            "Targets:    3 (2 active, 1 conflict, 1 error)",
            "kylver.kitty",
        ],
    );

    let status_json = format_response(
        &ControlRequest::Sync {
            command: SyncCommand::Status,
        },
        resp,
        true,
    )
    .expect("format sync status json");
    let parsed: ControlResponse = serde_json::from_str(&status_json).expect("valid json");
    assert_eq!(&parsed, resp);
}

fn check_mode_and_reload(resp: &ControlResponse) {
    let set_mode_human = format_response(
        &ControlRequest::Sync {
            command: SyncCommand::SetMode {
                target: "kylver.ghostty".to_owned(),
                mode: SyncTargetMode::Enabled,
            },
        },
        resp,
        false,
    )
    .expect("format set mode");
    assert!(set_mode_human.contains(
        "Set kylver.ghostty mode to enabled (detected: yes, active: yes, status: conflict)"
    ));
    assert!(set_mode_human.contains("Conflicts: /home/u/.config/ghostty/kylver-theme"));

    let reload_human = format_response(
        &ControlRequest::Sync {
            command: SyncCommand::Reload,
        },
        resp,
        false,
    )
    .expect("format reload");
    assert!(reload_human.contains("Reloaded sync plugins (3 targets, 2 active, tone: darker)"));
}

fn preview() -> SyncPreviewReport {
    SyncPreviewReport {
        global_tone: ThemeTone::Contrast,
        targets: vec![
            SyncTargetPreview {
                target_id: "kylver.kitty".to_owned(),
                detected: true,
                active: true,
                effective_tone: ThemeTone::Contrast,
                files: vec![
                    SyncFileDiff {
                        path: "/home/u/.config/kitty/kylver-theme.conf".to_owned(),
                        op_kind: "write".to_owned(),
                        changed: true,
                        conflict: true,
                        unified_diff: "--- a\n+++ b\n@@ -1 +1 @@\n-bg #000\n+bg #111\n".to_owned(),
                    },
                    SyncFileDiff {
                        path: "/home/u/.config/kitty/kitty.conf".to_owned(),
                        op_kind: "managed_block".to_owned(),
                        changed: false,
                        conflict: false,
                        unified_diff: String::new(),
                    },
                ],
                gsettings: vec![
                    "org.gnome.desktop.interface color-scheme = 'prefer-dark'".to_owned(),
                ],
                reloads: vec!["signal USR1 -> kitty".to_owned()],
                error: None,
            },
            SyncTargetPreview {
                target_id: "kylver.foot".to_owned(),
                detected: true,
                active: true,
                effective_tone: ThemeTone::Contrast,
                files: Vec::new(),
                gsettings: Vec::new(),
                reloads: Vec::new(),
                error: None,
            },
        ],
    }
}

#[test]
fn formats_sync_preview_run_tone_setting_reset_and_revert_responses() {
    check_preview();

    let run_report = SyncRunReport {
        targets: vec![SyncTargetRunOutcome {
            target_id: "kylver.kitty".to_owned(),
            status: SyncTargetState::Ok,
            files_written: 2,
            files_unchanged: 1,
            gsettings_changed: 0,
            reloads_fired: 1,
            conflicts: Vec::new(),
            error: None,
        }],
    };
    let run_resp = ControlResponse::ok_data(
        "ok",
        serde_json::to_value(&run_report).expect("serialize run report"),
    );
    let run_human = format_response(
        &ControlRequest::Sync {
            command: SyncCommand::Run {
                target: None,
                force: false,
            },
        },
        &run_resp,
        false,
    )
    .expect("format run");
    assert!(run_human.contains(
        "Synced 1 target: 2 written, 1 unchanged, 0 gsettings, 1 reload, 0 conflicts, 0 errors"
    ));
    assert!(run_human.contains("kylver.kitty"));

    check_tone(&run_resp);
    check_setting();
    check_reset(&run_resp);
    check_revert();
}

fn check_preview() {
    let preview_report = preview();

    let preview_resp = ControlResponse::ok_data(
        "ok",
        serde_json::to_value(&preview_report).expect("serialize preview"),
    );
    let preview_human = format_response(
        &ControlRequest::Sync {
            command: SyncCommand::Preview { target: None },
        },
        &preview_resp,
        false,
    )
    .expect("format preview");
    assert!(preview_human.contains("Global Tone: contrast"));
    assert!(preview_human.contains("[kylver.kitty] detected: yes, active: yes, tone: contrast"));
    assert_contains(
        &preview_human,
        &[
            "CONFLICT - requires --force",
            "+bg #111",
            "(1 unchanged file)",
            "GSettings:",
            "Reloads:",
            "signal USR1 -> kitty",
            "[kylver.foot]",
            "(no changes)",
        ],
    );
}

#[test]
fn preview_distinguishes_non_file_changes_from_errors() {
    let request = ControlRequest::Sync {
        command: SyncCommand::Preview { target: None },
    };
    let response = ControlResponse::ok_data(
        "ok",
        json!({
            "global_tone": "contrast",
            "targets": [
                {"target_id": "settings", "effective_tone": "contrast",
                 "files": [{}], "gsettings": ["set dark"], "reloads": ["reload"]},
                {"target_id": "broken", "effective_tone": "contrast",
                 "files": [{}, {}], "error": "  bad config  "}
            ]
        }),
    );
    assert_eq!(
        format_response(&request, &response, false).expect("preview"),
        concat!(
            "Global Tone: contrast\n\n",
            "[settings] detected: no, active: no, tone: contrast\n",
            "  (no file changes)\n",
            "  GSettings:\n    - set dark\n",
            "  Reloads:\n    - reload\n\n",
            "[broken] detected: no, active: no, tone: contrast\n",
            "  error: bad config\n",
            "  (2 unchanged files)"
        )
    );
}

fn check_tone(run_resp: &ControlResponse) {
    let tone_human = format_response(
        &ControlRequest::Sync {
            command: SyncCommand::SetTone {
                target: None,
                tone: SyncToneOverride::Darker,
            },
        },
        run_resp,
        false,
    )
    .expect("format set tone");
    assert!(tone_human.contains("Global sync tone set to darker."));
    assert!(tone_human.contains("Synced 1 target"));
}

fn check_setting() {
    let setting_human = format_response(
        &ControlRequest::Sync {
            command: SyncCommand::SetSetting {
                target: "kylver.kitty".to_owned(),
                key: "sync_font".to_owned(),
                value: json!(false),
            },
        },
        &ControlResponse::ok_data(
            "ok",
            serde_json::to_value(SyncRunReport::default()).expect("empty report"),
        ),
        false,
    )
    .expect("format set setting");
    assert!(setting_human.contains("Updated setting sync_font for kylver.kitty."));
    assert!(setting_human.contains("No active targets reconciled."));
}

fn check_reset(run_resp: &ControlResponse) {
    let reset_human = format_response(
        &ControlRequest::Sync {
            command: SyncCommand::ResetSettings {
                target: "kylver.kitty".to_owned(),
            },
        },
        run_resp,
        false,
    )
    .expect("format reset");
    assert!(reset_human.contains("Reset settings for kylver.kitty to defaults."));
}

fn check_revert() {
    let revert_outcome = SyncTargetRunOutcome {
        target_id: "kylver.kitty".to_owned(),
        status: SyncTargetState::Ok,
        files_written: 2,
        files_unchanged: 0,
        ..SyncTargetRunOutcome::default()
    };
    let revert_human = format_response(
        &ControlRequest::Sync {
            command: SyncCommand::Revert {
                target: "kylver.kitty".to_owned(),
                mode: kylver_protocol::ipc::SyncRevertMode::Safe,
            },
        },
        &ControlResponse::ok_data(
            "ok",
            serde_json::to_value(&revert_outcome).expect("serialize revert"),
        ),
        false,
    )
    .expect("format revert");
    assert_eq!(
        revert_human,
        "Reverted kylver.kitty: status=ok, 2 restored/removed, 0 unchanged"
    );

    let skipped_revert = SyncTargetRunOutcome {
        target_id: "kylver.zed".to_owned(),
        status: SyncTargetState::Skipped,
        ..SyncTargetRunOutcome::default()
    };
    let skipped_human = format_response(
        &ControlRequest::Sync {
            command: SyncCommand::Revert {
                target: "kylver.zed".to_owned(),
                mode: kylver_protocol::ipc::SyncRevertMode::Safe,
            },
        },
        &ControlResponse::ok_data(
            "ok",
            serde_json::to_value(&skipped_revert).expect("serialize skipped revert"),
        ),
        false,
    )
    .expect("format skipped revert");
    assert_eq!(
        skipped_human,
        "Nothing to revert for kylver.zed (status: skipped)."
    );
    check_revert_conflict_and_keep();
}

fn check_revert_conflict_and_keep() {
    let conflict_revert = SyncTargetRunOutcome {
        target_id: "kylver.vscode".to_owned(),
        status: SyncTargetState::Conflict,
        conflicts: vec!["/home/u/.config/Code/User/settings.json".to_owned()],
        ..SyncTargetRunOutcome::default()
    };
    let conflict_human = format_response(
        &ControlRequest::Sync {
            command: SyncCommand::Revert {
                target: "kylver.vscode".to_owned(),
                mode: kylver_protocol::ipc::SyncRevertMode::Safe,
            },
        },
        &ControlResponse::ok_data(
            "ok",
            serde_json::to_value(&conflict_revert).expect("serialize conflict revert"),
        ),
        false,
    )
    .expect("format conflict revert");
    assert!(conflict_human.contains("Revert paused for kylver.vscode"));
    assert!(conflict_human.contains("--force"));
    assert!(conflict_human.contains("--keep"));

    let keep_human = format_response(
        &ControlRequest::Sync {
            command: SyncCommand::Revert {
                target: "kylver.vscode".to_owned(),
                mode: kylver_protocol::ipc::SyncRevertMode::Keep,
            },
        },
        &ControlResponse::ok_data(
            "ok",
            serde_json::to_value(&SyncTargetRunOutcome {
                target_id: "kylver.vscode".to_owned(),
                status: SyncTargetState::Ok,
                ..SyncTargetRunOutcome::default()
            })
            .expect("serialize keep revert"),
        ),
        false,
    )
    .expect("format keep revert");
    assert_eq!(
        keep_human,
        "Untracked kylver.vscode without modifying files: status=ok"
    );
}
