// SPDX-License-Identifier: MIT

//! Script for inspecting, previewing, changing, and reverting the Kitty sync target.

use kylver_protocol::ipc::{
    ControlRequest, ControlResponse, SyncCommand, SyncFileDiff, SyncPreviewReport, SyncRunReport,
    SyncStatusSnapshot, SyncTargetMode, SyncTargetPreview, SyncTargetRunOutcome, SyncTargetState,
    SyncTargetSummary, SyncToneOverride,
};
use kylver_tokens::ThemeTone;
use serde_json::json;

use super::Exchange;

fn status_reply() -> ControlResponse {
    let snapshot = SyncStatusSnapshot {
        enabled: true,
        auto_sync_on_change: true,
        global_tone: ThemeTone::Darker,
        last_context_hash: Some("sha256:cafe".to_owned()),
        targets: vec![SyncTargetSummary {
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
        }],
    };
    ControlResponse::ok_data(
        "ok",
        serde_json::to_value(&snapshot).expect("serialize status"),
    )
}

fn preview_reply() -> ControlResponse {
    let report = SyncPreviewReport {
        global_tone: ThemeTone::Darker,
        targets: vec![SyncTargetPreview {
            target_id: "kylver.kitty".to_owned(),
            detected: true,
            active: true,
            effective_tone: ThemeTone::Darker,
            files: vec![SyncFileDiff {
                path: "/home/u/.config/kitty/kylver-theme.conf".to_owned(),
                op_kind: "write".to_owned(),
                changed: true,
                conflict: false,
                unified_diff: "--- a\n+++ b\n@@ -1 +1 @@\n-bg #000\n+bg #111\n".to_owned(),
            }],
            gsettings: Vec::new(),
            reloads: vec!["signal USR1 -> kitty".to_owned()],
            error: None,
        }],
    };
    ControlResponse::ok_data(
        "ok",
        serde_json::to_value(&report).expect("serialize preview"),
    )
}

fn run_reply() -> ControlResponse {
    ControlResponse::ok_data(
        "ok",
        serde_json::to_value(SyncRunReport {
            targets: vec![SyncTargetRunOutcome {
                target_id: "kylver.kitty".to_owned(),
                status: SyncTargetState::Ok,
                files_written: 1,
                files_unchanged: 1,
                gsettings_changed: 0,
                reloads_fired: 1,
                conflicts: Vec::new(),
                error: None,
            }],
        })
        .expect("serialize run"),
    )
}

fn revert_reply() -> ControlResponse {
    ControlResponse::ok_data(
        "ok",
        serde_json::to_value(SyncTargetRunOutcome {
            target_id: "kylver.kitty".to_owned(),
            status: SyncTargetState::Ok,
            files_written: 2,
            files_unchanged: 0,
            ..SyncTargetRunOutcome::default()
        })
        .expect("serialize revert"),
    )
}

pub(super) fn requests() -> Vec<Exchange> {
    let status = status_reply();
    let preview = preview_reply();
    let run = run_reply();
    let revert = revert_reply();
    let sync = |command| ControlRequest::Sync { command };
    vec![
        (sync(SyncCommand::Status), status.clone()),
        (sync(SyncCommand::Status), status),
        (
            sync(SyncCommand::Preview {
                target: Some("kylver.kitty".to_owned()),
            }),
            preview,
        ),
        (
            sync(SyncCommand::SetTone {
                target: None,
                tone: SyncToneOverride::Darker,
            }),
            run.clone(),
        ),
        (
            sync(SyncCommand::SetSetting {
                target: "kylver.kitty".to_owned(),
                key: "opacity_override".to_owned(),
                value: json!(0.85),
            }),
            run,
        ),
        (
            sync(SyncCommand::Revert {
                target: "kylver.kitty".to_owned(),
                mode: kylver_protocol::ipc::SyncRevertMode::Safe,
            }),
            revert,
        ),
    ]
}
