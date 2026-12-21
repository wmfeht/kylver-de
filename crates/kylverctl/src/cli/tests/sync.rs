// SPDX-License-Identifier: MIT

use serde_json::json;

use super::*;

#[track_caller]
fn assert_sync(args: &[&str], command: SyncCommand) {
    assert_request(args, ControlRequest::Sync { command });
}

#[test]
fn list_status_and_reload() {
    assert_sync(&["sync", "list"], SyncCommand::List);
    assert_sync(&["sync", "status"], SyncCommand::Status);
    assert_sync(&["sync", "reload"], SyncCommand::Reload);
}

#[test]
fn global_tones() {
    for (arg, expected) in [
        ("default", SyncToneOverride::Default),
        ("darker", SyncToneOverride::Darker),
        ("lighter", SyncToneOverride::Lighter),
        ("contrast", SyncToneOverride::Contrast),
    ] {
        assert_sync(
            &["sync", "tone", arg],
            SyncCommand::SetTone {
                target: None,
                tone: expected,
            },
        );
    }
}

#[test]
fn target_tones_include_inherit() {
    assert_sync(
        &["sync", "tone", "inherit", "--target", "kylver.kitty"],
        SyncCommand::SetTone {
            target: Some("kylver.kitty".to_owned()),
            tone: SyncToneOverride::Inherit,
        },
    );
    assert_sync(
        &["sync", "tone", "darker", "--target", "kylver.ghostty"],
        SyncCommand::SetTone {
            target: Some("kylver.ghostty".to_owned()),
            tone: SyncToneOverride::Darker,
        },
    );
}

#[test]
fn preview_all_or_one_target() {
    assert_sync(&["sync", "preview"], SyncCommand::Preview { target: None });
    assert_sync(
        &["sync", "preview", "kylver.kitty"],
        SyncCommand::Preview {
            target: Some("kylver.kitty".to_owned()),
        },
    );
}

#[test]
fn run_with_optional_target_and_force() {
    assert_sync(
        &["sync", "run"],
        SyncCommand::Run {
            target: None,
            force: false,
        },
    );
    assert_sync(
        &["sync", "run", "--force"],
        SyncCommand::Run {
            target: None,
            force: true,
        },
    );
    assert_sync(
        &["sync", "run", "kylver.kitty", "--force"],
        SyncCommand::Run {
            target: Some("kylver.kitty".to_owned()),
            force: true,
        },
    );
}

#[test]
fn target_modes() {
    assert_sync(
        &["sync", "enable", "kylver.kitty"],
        SyncCommand::SetMode {
            target: "kylver.kitty".to_owned(),
            mode: SyncTargetMode::Enabled,
        },
    );
    assert_sync(
        &["sync", "disable", "kylver.zed"],
        SyncCommand::SetMode {
            target: "kylver.zed".to_owned(),
            mode: SyncTargetMode::Disabled,
        },
    );
    assert_sync(
        &["sync", "auto", "kylver.kitty"],
        SyncCommand::SetMode {
            target: "kylver.kitty".to_owned(),
            mode: SyncTargetMode::Auto,
        },
    );
}

#[test]
fn reset_and_revert() {
    assert_sync(
        &["sync", "reset", "kylver.kitty"],
        SyncCommand::ResetSettings {
            target: "kylver.kitty".to_owned(),
        },
    );
    assert_sync(
        &["sync", "revert", "kylver.kitty"],
        SyncCommand::Revert {
            target: "kylver.kitty".to_owned(),
            mode: kylver_protocol::ipc::SyncRevertMode::Safe,
        },
    );
    assert_sync(
        &["sync", "revert", "--force", "kylver.kitty"],
        SyncCommand::Revert {
            target: "kylver.kitty".to_owned(),
            mode: kylver_protocol::ipc::SyncRevertMode::Force,
        },
    );
    assert_sync(
        &["sync", "revert", "--keep", "kylver.kitty"],
        SyncCommand::Revert {
            target: "kylver.kitty".to_owned(),
            mode: kylver_protocol::ipc::SyncRevertMode::Keep,
        },
    );
}

#[test]
fn setting_values_use_json_or_fall_back_to_strings() {
    for (raw, expected) in [
        ("true", json!(true)),
        ("false", json!(false)),
        ("0.85", json!(0.85)),
        ("42", json!(42)),
        ("-5", json!(-5)),
        (r#"["a","b"]"#, json!(["a", "b"])),
        (r#"{"k":1}"#, json!({"k": 1})),
        ("semantic", json!("semantic")),
        ("JetBrains Mono", json!("JetBrains Mono")),
        ("", json!("")),
    ] {
        assert_sync(
            &["sync", "set", "kylver.kitty", "some_key", raw],
            SyncCommand::SetSetting {
                target: "kylver.kitty".to_owned(),
                key: "some_key".to_owned(),
                value: expected,
            },
        );
    }
}

#[test]
fn rejects_invalid_sync_cli_arguments() {
    assert_rejected(&[
        &["sync"],
        &["sync", "tone"],
        &["sync", "tone", "inherit"],
        &["sync", "tone", "bogus"],
        &["sync", "tone", "darker", "--target", "   "],
        &["sync", "preview", "   "],
        &["sync", "run", "   "],
        &["sync", "enable"],
        &["sync", "enable", "   "],
        &["sync", "disable"],
        &["sync", "auto"],
        &["sync", "set", "kylver.kitty", "key"],
        &["sync", "set", "kylver.kitty", "   ", "true"],
        &["sync", "reset"],
        &["sync", "revert"],
    ]);
}
