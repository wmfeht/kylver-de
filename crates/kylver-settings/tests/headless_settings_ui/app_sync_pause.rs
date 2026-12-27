// SPDX-License-Identifier: MIT

use super::*;
use kylver_protocol::ipc::{SyncTargetMode, SyncTargetState};
use kylver_settings::state::SyncPauseScope;

fn has_rendered_text(rt: &Panel, expected: &str) -> bool {
    rt.runtime()
        .elements()
        .iter()
        .any(|el| !el.exiting && el.text.as_deref() == Some(expected))
}

fn is_disabled(rt: &Panel, key: &str) -> bool {
    rt.runtime()
        .elements()
        .iter()
        .find(|el| el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element `{key}`"))
        .disabled
}

fn target_status(rt: &mut Panel, id: &str) -> Option<SyncTargetState> {
    rt.inspect_state(|s| s.sync_targets.iter().find(|t| t.id == id).map(|t| t.status))
}

fn assert_no_run_calls(host: &InMemorySettingsHost, context: &str) {
    assert!(host.sync_run_calls().is_empty(), "{context}");
}

fn preview_and_close(rt: &mut Panel, host: &InMemorySettingsHost, target: &str) {
    click_control(
        rt,
        &format!("app-sync-preview-{target}"),
        "preview without writing",
    );
    assert!(rt.inspect_state(|s| s.sync_preview_modal_open));
    assert_no_run_calls(host, "preview must not invoke sync_run");
    let _ = rt.update_state(|state, _| {
        state.close_sync_preview();
        true
    });
    settle_drawer(rt);
}

fn arm_and_cancel_escape(rt: &mut Panel, host: &InMemorySettingsHost) {
    click_control(rt, "app-sync-run-kylver.ghostty", "arm Sync Once");
    assert_no_run_calls(host, "arming Sync Once must not write");
    assert!(has_rendered_text(rt, "Sync Ghostty Terminal once?"));
    assert!(has_rendered_text(rt, "Files to write:"));
    assert!(has_rendered_text(
        rt,
        "2 managed file(s) for kylver.ghostty — run Preview Diff to inspect exact paths"
    ));
    assert!(has_rendered_text(rt, "Skipped conflicts:"));
    assert!(has_rendered_text(
        rt,
        "/virtual/config/ghostty/kylver-theme"
    ));

    let _ = rt.update_state(|state, tx| {
        assert!(state.handle_key(&KeyEvent::from(Key::Escape), tx));
        true
    });
    assert!(rt.inspect_state(|s| s.sync_write_confirm.is_none() && !s.should_close));
    assert_no_run_calls(host, "Escape cancel must not write");
}

fn assert_one_time_labels(rt: &Panel, state_label: &str) {
    for label in [state_label, "Sync Once", "Overwrite Once"] {
        assert!(has_rendered_text(rt, label), "missing label `{label}`");
    }
}

fn assert_feedback_contains(rt: &mut Panel, needle: &str) {
    assert!(rt.inspect_state(|s| {
        s.sync_feedback
            .as_deref()
            .is_some_and(|msg| msg.contains(needle))
    }));
}

#[test]
fn app_sync_global_pause_marks_state_and_allows_read_only_preview() {
    let (host, mut rt) = open_page_at_size(SettingsPage::AppSync, (SETTINGS_WIDTH, 1600.0));
    let _ = rt.update_state(|state, _| {
        state.set_sync_enabled(false);
        state.select_sync_target("kylver.ghostty");
        true
    });
    step_expect_frame(&mut rt, "global pause ghostty selected");

    assert!(is_disabled(&rt, "app-sync-run-all"));
    assert!(rt.runtime().find("app-sync-global-paused-badge").is_some());
    assert!(
        rt.runtime()
            .find("app-sync-pause-notice-kylver.ghostty")
            .is_some()
    );
    assert_one_time_labels(&rt, "Global sync paused");

    click_control(&mut rt, "app-sync-preview-kylver.ghostty", "preview paused");
    assert!(rt.inspect_state(|s| s.sync_preview_modal_open));
    assert!(has_rendered_text(&rt, "Target active"));
    assert_no_run_calls(&host, "target preview while paused");

    let _ = rt.update_state(|state, _| {
        state.preview_sync_target(None);
        true
    });
    step_expect_frame(&mut rt, "preview all while globally paused");
    assert!(has_rendered_text(
        &rt,
        "External app sync is paused — preview a specific target to inspect its diffs without writing."
    ));
}

#[test]
fn app_sync_global_pause_confirm_and_cancel_leave_global_sync_paused() {
    let (host, mut rt) = open_page_at_size(SettingsPage::AppSync, (SETTINGS_WIDTH, 1600.0));
    let _ = rt.update_state(|state, _| {
        state.set_sync_enabled(false);
        state.select_sync_target("kylver.ghostty");
        true
    });
    step_expect_frame(&mut rt, "global pause confirm flow");

    arm_and_cancel_escape(&mut rt, &host);

    click_control(
        &mut rt,
        "app-sync-force-kylver.ghostty",
        "arm Overwrite Once",
    );
    settle_drawer(&mut rt);
    assert_no_run_calls(&host, "arming Overwrite Once must not write");
    assert!(has_rendered_text(
        &rt,
        "Overwrite manual edits for Ghostty Terminal once?"
    ));

    click_control(
        &mut rt,
        "app-sync-write-cancel-kylver.ghostty",
        "cancel Overwrite Once",
    );
    assert!(rt.inspect_state(|s| s.sync_write_confirm.is_none()));
    assert_no_run_calls(&host, "Cancel button must not write");

    click_control(&mut rt, "app-sync-force-kylver.ghostty", "re-arm overwrite");
    settle_drawer(&mut rt);
    click_control(
        &mut rt,
        "app-sync-write-confirm-btn-kylver.ghostty",
        "confirm Overwrite Once",
    );
    assert_eq!(
        host.sync_run_calls(),
        vec![(Some("kylver.ghostty".to_owned()), true)]
    );
    assert!(!rt.inspect_state(|s| s.sync_enabled));
    assert_eq!(
        target_status(&mut rt, "kylver.ghostty"),
        Some(SyncTargetState::Ok)
    );
    assert_feedback_contains(&mut rt, "global sync remains paused");
}

#[test]
fn app_sync_target_disabled_requires_confirmation_and_stays_disabled() {
    let (host, mut rt) = open_page_at_size(SettingsPage::AppSync, (SETTINGS_WIDTH, 1600.0));
    let _ = rt.update_state(|state, _| {
        state.set_sync_target_mode("kylver.ghostty", SyncTargetMode::Disabled);
        state.select_sync_target("kylver.ghostty");
        true
    });
    step_expect_frame(&mut rt, "target disabled ghostty selected");

    assert!(!is_disabled(&rt, "app-sync-run-all"));
    assert_one_time_labels(&rt, "Target disabled");

    preview_and_close(&mut rt, &host, "kylver.ghostty");

    click_control(&mut rt, "app-sync-run-kylver.ghostty", "arm Sync Once");
    settle_drawer(&mut rt);
    assert_no_run_calls(&host, "arming disabled target must not write");
    assert!(has_rendered_text(&rt, "Sync Ghostty Terminal once?"));
    click_control(
        &mut rt,
        "app-sync-write-cancel-kylver.ghostty",
        "cancel disabled Sync Once",
    );
    assert_no_run_calls(&host, "canceling disabled Sync Once must not write");

    click_control(&mut rt, "app-sync-force-kylver.ghostty", "arm overwrite");
    click_control(
        &mut rt,
        "app-sync-write-confirm-btn-kylver.ghostty",
        "confirm Overwrite Once on disabled target",
    );
    assert_eq!(
        host.sync_run_calls(),
        vec![(Some("kylver.ghostty".to_owned()), true)]
    );
    assert_disabled_ghostty_preserved(&mut rt);
}

fn assert_disabled_ghostty_preserved(rt: &mut Panel) {
    let (enabled, mode, active, status) = rt.inspect_state(|s| {
        let g = s
            .sync_targets
            .iter()
            .find(|t| t.id == "kylver.ghostty")
            .expect("ghostty target");
        (s.sync_enabled, g.mode, g.active, g.status)
    });
    assert!(enabled);
    assert_eq!(
        (mode, active, status),
        (SyncTargetMode::Disabled, false, SyncTargetState::Disabled)
    );
    assert_feedback_contains(rt, "this target remains disabled");
}

#[test]
fn app_sync_active_conflict_requires_confirmation_before_force_overwrite() {
    let (host, mut rt) = open_page_at_size(SettingsPage::AppSync, (SETTINGS_WIDTH, 1600.0));
    let _ = rt.update_state(|state, _| {
        state.select_sync_target("kylver.ghostty");
        true
    });
    step_expect_frame(&mut rt, "active conflict ghostty");

    assert!(has_rendered_text(&rt, "Sync Now"));
    assert!(has_rendered_text(&rt, "Force Overwrite"));
    assert!(
        rt.runtime()
            .find("app-sync-pause-notice-kylver.ghostty")
            .is_none()
    );

    click_control(&mut rt, "app-sync-force-kylver.ghostty", "arm overwrite");
    settle_drawer(&mut rt);
    assert_no_run_calls(&host, "Force Overwrite must wait for confirmation");
    assert!(has_rendered_text(
        &rt,
        "Overwrite manual edits for Ghostty Terminal?"
    ));

    click_control(
        &mut rt,
        "app-sync-write-cancel-kylver.ghostty",
        "cancel Force Overwrite",
    );
    assert_no_run_calls(&host, "cancel Force Overwrite");
    assert_eq!(
        target_status(&mut rt, "kylver.ghostty"),
        Some(SyncTargetState::Conflict)
    );

    click_control(&mut rt, "app-sync-force-kylver.ghostty", "re-arm overwrite");
    settle_drawer(&mut rt);
    click_control(
        &mut rt,
        "app-sync-write-confirm-btn-kylver.ghostty",
        "confirm Force Overwrite",
    );
    assert_eq!(
        host.sync_run_calls(),
        vec![(Some("kylver.ghostty".to_owned()), true)]
    );
    assert_eq!(
        target_status(&mut rt, "kylver.ghostty"),
        Some(SyncTargetState::Ok)
    );
}

#[test]
fn app_sync_pause_scope_handles_combined_and_undetected_states_and_invalidates_stale_confirm() {
    let (host, mut state) = page_state(SettingsPage::AppSync);
    state.set_sync_enabled(false);
    state.set_sync_target_mode("kylver.ghostty", SyncTargetMode::Disabled);
    state.request_sync_write("kylver.ghostty", false);
    assert_eq!(
        state
            .sync_write_confirm
            .as_ref()
            .and_then(|c| c.pause_scope),
        Some(SyncPauseScope::GlobalAndTargetDisabled)
    );

    state.set_sync_enabled(true);
    assert!(state.sync_write_confirm.is_none());

    state.request_sync_write("kylver.zed", false);
    assert_eq!(
        state
            .sync_write_confirm
            .as_ref()
            .and_then(|c| c.pause_scope),
        Some(SyncPauseScope::TargetNotDetected)
    );
    state.set_sync_target_mode("kylver.zed", SyncTargetMode::Enabled);
    assert!(state.sync_write_confirm.is_none());
    assert_no_run_calls(&host, "state-only checks must not run sync");

    state.set_sync_target_mode("kylver.zed", SyncTargetMode::Auto);
    state.set_sync_enabled(false);
    state.request_sync_write("kylver.zed", false);
    assert_eq!(
        state
            .sync_write_confirm
            .as_ref()
            .and_then(|c| c.pause_scope),
        Some(SyncPauseScope::GlobalAndTargetNotDetected)
    );
    state.select_sync_target("kylver.kitty");
    assert!(state.sync_write_confirm.is_none());
}

#[test]
fn app_sync_preview_refreshes_open_write_confirm_and_refresh_invalidates_changed_scope() {
    let (host, mut state) = page_state(SettingsPage::AppSync);
    state.set_sync_enabled(false);
    state.request_sync_write("kylver.ghostty", true);

    let initial = state.sync_write_confirm.clone().expect("armed confirm");
    assert!(!initial.has_preview);
    assert_eq!(
        initial.write_paths,
        vec!["/virtual/config/ghostty/kylver-theme"]
    );

    state.preview_sync_target(Some("kylver.kitty".to_owned()));
    assert_eq!(
        state
            .sync_write_confirm
            .as_ref()
            .map(|c| (c.has_preview, &c.write_paths)),
        Some((
            false,
            &vec!["/virtual/config/ghostty/kylver-theme".to_owned()]
        ))
    );

    state.preview_sync_target(Some("kylver.ghostty".to_owned()));
    let refreshed = state.sync_write_confirm.clone().expect("refreshed confirm");
    assert!(refreshed.has_preview);
    assert_eq!(
        refreshed.write_paths,
        vec![
            "/virtual/config/ghostty/kylver-theme.conf",
            "/virtual/config/ghostty/kylver-theme"
        ]
    );

    state.preview_sync_target(None);
    assert_eq!(
        state
            .sync_write_confirm
            .as_ref()
            .map(|c| (c.has_preview, &c.write_paths)),
        Some((
            false,
            &vec!["/virtual/config/ghostty/kylver-theme".to_owned()]
        ))
    );

    host.mutate_sync_target("kylver.ghostty", |t| {
        t.conflict_paths
            .push("/virtual/config/ghostty/second".to_owned());
    });
    state.refresh_sync();
    assert!(state.sync_write_confirm.is_none());

    state.request_sync_write("kylver.ghostty", true);
    assert!(state.sync_write_confirm.is_some());
    host.mutate_sync_target("kylver.ghostty", |t| {
        t.owned_file_count += 1;
    });
    state.refresh_sync();
    assert!(state.sync_write_confirm.is_none());
    assert_no_run_calls(&host, "preview and refresh checks must not run sync");
}

#[test]
fn app_sync_preview_labels_undetected_disabled_target_as_disabled() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::AppSync, (SETTINGS_WIDTH, 1600.0));
    let _ = rt.update_state(|state, _| {
        state.set_sync_target_mode("kylver.zed", SyncTargetMode::Disabled);
        state.select_sync_target("kylver.zed");
        state.preview_sync_target(Some("kylver.zed".to_owned()));
        true
    });
    step_expect_frame(&mut rt, "preview undetected disabled zed");

    assert!(has_rendered_text(&rt, "Target disabled"));
    assert!(!has_rendered_text(&rt, "Not detected"));
}

#[test]
fn app_sync_confirm_banner_with_preview_shows_accurate_empty_write_scope() {
    use kylver_protocol::ipc::{SyncFileDiff, SyncPreviewReport, SyncTargetPreview};
    use kylver_tokens::ThemeTone;

    let (host, mut rt) = open_page_at_size(SettingsPage::AppSync, (SETTINGS_WIDTH, 1600.0));
    let _ = rt.update_state(|state, _| {
        state.set_sync_enabled(false);
        state.select_sync_target("kylver.ghostty");
        state.preview_sync_target(Some("kylver.ghostty".to_owned()));
        state.close_sync_preview();
        true
    });
    step_expect_frame(&mut rt, "ghostty selected with preview loaded");
    click_control(&mut rt, "app-sync-run-kylver.ghostty", "arm Sync Once");

    assert!(has_rendered_text(
        &rt,
        "None \u{2014} all pending changes are skipped conflicts"
    ));
    assert!(has_rendered_text(&rt, "Skipped conflicts:"));
    assert!(!has_rendered_text(
        &rt,
        "2 managed file(s) for kylver.ghostty \u{2014} run Preview Diff to inspect exact paths"
    ));

    let _ = rt.update_state(|state, _| {
        state.cancel_sync_write();
        state.select_sync_target("kylver.kitty");
        state.sync_preview = Some(SyncPreviewReport {
            global_tone: ThemeTone::Default,
            targets: vec![SyncTargetPreview {
                target_id: "kylver.kitty".to_owned(),
                detected: true,
                active: false,
                effective_tone: ThemeTone::Default,
                files: vec![SyncFileDiff {
                    path: "/virtual/config/kitty/kylver-theme.conf".to_owned(),
                    op_kind: "write".to_owned(),
                    changed: false,
                    conflict: false,
                    unified_diff: String::new(),
                }],
                gsettings: Vec::new(),
                reloads: Vec::new(),
                error: None,
            }],
        });
        state.request_sync_write("kylver.kitty", false);
        true
    });
    step_expect_frame(&mut rt, "no pending file changes with preview");

    assert!(has_rendered_text(&rt, "No file changes pending"));
    assert!(!has_rendered_text(&rt, "Skipped conflicts:"));
    assert!(!has_rendered_text(
        &rt,
        "/virtual/config/kitty/kylver-theme.conf"
    ));
    assert_no_run_calls(&host, "empty scope confirm checks must not run sync");
}
