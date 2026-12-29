// SPDX-License-Identifier: MIT

use super::*;
use kylver_protocol::ipc::{
    SyncFileDiff, SyncPreviewReport, SyncTargetMode, SyncTargetPreview, SyncTargetState,
    SyncToneOverride,
};
use kylver_settings::{ConfigChange, SchemaFormTarget, state::is_safe_sync_target_id};
use kylver_tokens::ThemeTone;
use std::path::PathBuf;

#[test]
fn app_sync_page_follows_appearance_variant_and_omits_global_tone_selector() {
    let (_host, mut rt) = open_page(SettingsPage::Appearance);

    let _ = rt.update_state(|state, _| {
        state.navigate_to(SettingsPage::AppSync);
        true
    });
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::AppSync);

    for preset in ["kylver-dark", "kylver-light"] {
        let _ = rt.update_state(|state, tx| {
            state.set_theme_preset(preset, tx);
            true
        });

        for tone in ThemeTone::ALL {
            let _ = rt.update_state(|state, _| {
                state.set_theme_variant(tone);
                true
            });
            assert_eq!(rt.inspect_state(|s| s.sync_global_tone), tone);
            assert_eq!(
                rt.inspect_state(|s| {
                    s.sync_targets
                        .iter()
                        .find(|t| t.id == "kylver.kitty")
                        .map(|t| t.effective_tone)
                }),
                Some(tone)
            );

            let ctx = format!("app-sync/{preset}/{tone:?}");
            let _ = step_expect_frame(&mut rt, &ctx);
            assert!(
                rt.runtime()
                    .find("settings-row-app-sync-global-tone-row")
                    .is_none(),
                "{ctx}: separate Global Theme Tone selector must be removed"
            );
            assert!(
                rt.runtime().find("app-sync-tone-swatches").is_none(),
                "{ctx}: separate global tone swatch strip must be removed"
            );
        }
    }

    assert_removed_global_tone_search_and_toggles(&mut rt);
}

fn assert_removed_global_tone_search_and_toggles(rt: &mut Panel) {
    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("Global Theme Tone");
        true
    });
    assert!(
        !rt.inspect_state(|s| s.page_matches_search(SettingsPage::AppSync)),
        "removed Global Theme Tone setting must not match App Sync search"
    );
    let _ = rt.update_state(|state, _| {
        state.search_query.clear();
        state.set_sync_auto(false);
        state.set_sync_enabled(false);
        true
    });
    assert!(!rt.inspect_state(|s| s.sync_auto));
    assert!(!rt.inspect_state(|s| s.sync_enabled));
    let _ = step_expect_frame(rt, "app-sync disabled state");

    let _ = rt.update_state(|state, _| {
        state.set_sync_enabled(true);
        state.set_sync_auto(true);
        true
    });
    assert!(rt.inspect_state(|s| s.sync_enabled));
    assert!(rt.inspect_state(|s| s.sync_auto));
    let _ = step_expect_frame(rt, "app-sync re-enabled state");
}

#[test]
fn app_sync_schema_mutations_mode_tone_preview_conflict_revert_and_customize() {
    let (host, mut rt) = open_page(SettingsPage::AppSync);
    step_expect_frame(&mut rt, "app-sync initial");

    edit_kitty_settings(&mut rt);
    reset_kitty_settings(&mut rt);
    override_and_restore_kitty_tone(&mut rt);
    preview_kitty_then_all(&mut rt);
    resolve_ghostty_conflict(&mut rt);
    customize_kitty_reducer(&mut rt, &host);

    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("ghostty");
        true
    });
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::AppSync)));
    step_expect_frame(&mut rt, "app-sync filtered search");
}

fn kitty(state: &SettingsState) -> &kylver_services::SyncPluginDescriptor {
    state
        .sync_targets
        .iter()
        .find(|t| t.id == "kylver.kitty")
        .expect("kylver.kitty fixture")
}

fn edit_kitty_settings(rt: &mut Panel) {
    let _ = rt.update_state(|state, _| {
        state.select_sync_target("kylver.kitty");
        state.update_sync_target_setting("kylver.kitty", "sync_font", json!(false));
        state.update_sync_target_setting("kylver.kitty", "opacity_override", json!(0.85));
        state.update_sync_target_setting("kylver.kitty", "font_size_delta", json!(2));
        state.update_sync_target_setting("kylver.kitty", "palette_style", json!("muted"));
        state.add_sync_target_string_list_item("kylver.kitty", "extra_includes", "local.conf");
        state.add_sync_target_string_list_item("kylver.kitty", "extra_includes", "extra.conf");
        state.remove_sync_target_string_list_item("kylver.kitty", "extra_includes", 0);
        true
    });

    rt.inspect_state(|s| {
        let target = kitty(s);
        let settings = &target.resolved_settings;
        for (key, expected) in [
            ("sync_font", json!(false)),
            ("opacity_override", json!(0.85)),
            ("font_size_delta", json!(2)),
            ("palette_style", json!("muted")),
            ("extra_includes", json!(["extra.conf"])),
        ] {
            assert_eq!(settings[key], expected, "resolved kitty setting {key}");
        }
        assert!(!target.user_settings.is_empty());
    });
    step_expect_frame(rt, "app-sync kitty schema mutated");
}

fn reset_kitty_settings(rt: &mut Panel) {
    let _ = rt.update_state(|state, _| {
        state.reset_sync_target_settings("kylver.kitty");
        true
    });
    rt.inspect_state(|s| {
        let target = kitty(s);
        assert!(target.user_settings.is_empty());
        assert_eq!(target.resolved_settings["sync_font"], json!(true));
        assert_eq!(target.resolved_settings["palette_style"], json!("semantic"));
    });
    step_expect_frame(rt, "app-sync kitty settings reset");
}

fn override_and_restore_kitty_tone(rt: &mut Panel) {
    let _ = rt.update_state(|state, _| {
        state.set_sync_target_mode("kylver.kitty", SyncTargetMode::Disabled);
        state.set_sync_target_tone("kylver.kitty", SyncToneOverride::Contrast);
        true
    });
    rt.inspect_state(|s| {
        let target = kitty(s);
        assert_eq!(target.mode, SyncTargetMode::Disabled);
        assert_eq!(target.status, SyncTargetState::Disabled);
        assert_contrast_override(target);
    });

    let _ = rt.update_state(|state, _| {
        state.set_sync_target_mode("kylver.kitty", SyncTargetMode::Auto);
        state.set_sync_target_tone("kylver.kitty", SyncToneOverride::Inherit);
        true
    });
    rt.inspect_state(|s| {
        let target = kitty(s);
        assert_eq!(target.mode, SyncTargetMode::Auto);
        assert_eq!(target.tone_override, None);
    });
}

fn assert_contrast_override(target: &kylver_services::SyncPluginDescriptor) {
    assert_eq!(target.tone_override, Some(ThemeTone::Contrast));
    assert_eq!(target.effective_tone, ThemeTone::Contrast);
}

fn preview_kitty_then_all(rt: &mut Panel) {
    let _ = rt.update_state(|state, _| {
        state.preview_sync_target(Some("kylver.kitty".to_owned()));
        true
    });
    assert!(rt.inspect_state(|s| s.sync_preview_modal_open));
    assert!(rt.inspect_state(|s| {
        s.sync_preview
            .as_ref()
            .is_some_and(|rep| rep.targets.len() == 1 && rep.targets[0].target_id == "kylver.kitty")
    }));
    step_expect_frame(rt, "app-sync preview modal open");
    assert!(
        rt.runtime().find("app-sync-preview-panel").is_some(),
        "preview panel must be mounted while open"
    );

    let _ = rt.update_state(|state, tx| {
        assert!(state.handle_key(&KeyEvent::from(Key::Escape), tx));
        true
    });
    assert!(!rt.inspect_state(|s| s.sync_preview_modal_open));
    assert!(
        !rt.inspect_state(|s| s.should_close),
        "Escape while diff preview is open must close preview, not Settings window"
    );
    step_expect_frame(rt, "app-sync preview closed via Escape");

    // Preview All + explicit close_sync_preview().
    let _ = rt.update_state(|state, _| {
        state.preview_sync_target(None);
        true
    });
    step_expect_frame(rt, "app-sync preview all open");
    let _ = rt.update_state(|state, _| {
        state.close_sync_preview();
        true
    });
    assert!(!rt.inspect_state(|s| s.sync_preview_modal_open));
}

fn resolve_ghostty_conflict(rt: &mut Panel) {
    let _ = rt.update_state(|state, _| {
        state.select_sync_target("kylver.ghostty");
        true
    });
    step_expect_frame(rt, "app-sync ghostty conflict selected");
    assert!(
        rt.runtime()
            .find("app-sync-conflict-banner-kylver.ghostty")
            .is_some(),
        "conflict banner must render for conflicting target"
    );
    assert!(
        rt.runtime().find("app-sync-force-kylver.ghostty").is_some(),
        "Force Overwrite action must render when target has conflicts"
    );

    for (force, expected) in [
        (false, SyncTargetState::Conflict),
        (true, SyncTargetState::Ok),
    ] {
        let _ = rt.update_state(|state, _| {
            state.run_sync_now(Some("kylver.ghostty".to_owned()), force);
            true
        });
        let status = rt.inspect_state(|s| {
            s.sync_targets
                .iter()
                .find(|t| t.id == "kylver.ghostty")
                .map(|t| t.status)
        });
        assert_eq!(status, Some(expected));
    }
    step_expect_frame(rt, "app-sync ghostty force-resolved");
}

fn customize_kitty_reducer(rt: &mut Panel, host: &InMemorySettingsHost) {
    let _ = rt.update_state(|state, _| {
        state.revert_sync_target("kylver.kitty");
        state.customize_sync_reducer("kylver.kitty");
        state.reload_for_change(ConfigChange::Sync);
        true
    });
    assert_eq!(host.sync_revert_calls(), vec!["kylver.kitty".to_owned()]);
    assert!(matches!(
        host.recorded_editor_opens().last(),
        Some(EditorTarget::BundledPlugin { entry_file, .. }) if entry_file == "sync.luau"
    ));
    assert!(host.sync_reload_calls() >= 2);
}

#[test]
fn app_sync_rejects_path_traversal_ids_in_customize_sync_reducer() {
    for bad_id in [
        "..",
        ".",
        "../escape",
        "a/b",
        "a\\b",
        "",
        "foo..bar",
        "x\0y",
    ] {
        assert!(
            !is_safe_sync_target_id(bad_id),
            "expected `{bad_id}` to be rejected as unsafe sync target id"
        );
    }
    for good_id in ["kylver.kitty", "my-app_1", "zed"] {
        assert!(
            is_safe_sync_target_id(good_id),
            "expected `{good_id}` to be accepted as safe sync target id"
        );
    }

    let (host, mut rt) = open_page(SettingsPage::AppSync);
    let _ = step_expect_frame(&mut rt, "app-sync initial before traversal checks");

    // Inject a corrupted descriptor with id ".." to prove the guard blocks even a matching entry.
    let _ = rt.update_state(|state, _| {
        if let Some(mut bogus) = state.sync_targets.first().cloned() {
            bogus.id = "..".to_owned();
            state.sync_targets.push(bogus);
        }
        state.customize_sync_reducer("..");
        true
    });
    assert!(
        host.recorded_editor_opens().is_empty(),
        "customize_sync_reducer(\"..\") must never open an editor"
    );
    assert!(
        rt.inspect_state(|s| s.save_error.is_some()),
        "customize_sync_reducer(\"..\") must record an error"
    );
    assert!(
        rt.inspect_state(|s| s.sync_feedback.is_none() && s.status_banner.is_none()),
        "error must not duplicate into sync_feedback or status_banner"
    );

    let _ = rt.update_state(|state, _| {
        state.customize_sync_reducer(".");
        true
    });
    assert!(
        host.recorded_editor_opens().is_empty(),
        "customize_sync_reducer(\".\") must never open an editor"
    );
    assert!(rt.inspect_state(|s| s.save_error.is_some()));
}

#[test]
fn schema_form_object_list_on_sync_target_routes_through_customize_sync_reducer() {
    let (host, mut state) = page_state(SettingsPage::AppSync);

    let reloads_before = host.sync_reload_calls();
    let target = SchemaFormTarget::SyncTarget("kylver.kitty".to_owned());
    // Pass an explicit generic File target to prove `SyncTarget` ignores it and routes via
    // `customize_sync_reducer` (copying bundled plugin & reloading plugins).
    let decoy = EditorTarget::File(PathBuf::from("/tmp/should-not-open.toml"));
    target.open_object_list_editor(&mut state, Some(&decoy));

    assert_eq!(
        host.sync_reload_calls(),
        reloads_before + 1,
        "ObjectList editor on SyncTarget must trigger plugin reload via customize_sync_reducer"
    );
    assert!(
        matches!(
            host.recorded_editor_opens().last(),
            Some(EditorTarget::BundledPlugin { entry_file, .. }) if entry_file == "sync.luau"
        ),
        "ObjectList editor on SyncTarget must open sync.luau via customize_sync_reducer, got {:?}",
        host.recorded_editor_opens()
    );
}

#[test]
fn app_sync_renders_single_banner_without_duplicates_and_skips_reload_on_sync_config() {
    let (host, mut rt) = open_page(SettingsPage::AppSync);
    let _ = step_expect_frame(&mut rt, "app-sync initial banner check");

    // 1. Trigger an App Sync error: only `settings-error-banner` should mount (no duplicate
    //    `app-sync-feedback-banner` or `settings-status-banner`).
    let _ = rt.update_state(|state, _| {
        state.revert_sync_target("does.not.exist");
        true
    });
    assert!(rt.inspect_state(|s| s.save_error.is_some()));
    assert!(rt.inspect_state(|s| s.sync_feedback.is_none()));
    assert!(rt.inspect_state(|s| s.status_banner.is_none()));
    let _ = step_expect_frame(&mut rt, "app-sync error banner");
    assert!(rt.runtime().find("settings-error-banner").is_some());
    assert!(rt.runtime().find("app-sync-feedback-banner").is_none());
    assert!(rt.runtime().find("settings-status-banner").is_none());

    // 2. Trigger an App Sync success: only `app-sync-feedback-banner` should mount (no duplicate
    //    `settings-status-banner`, and previous error is cleared).
    let _ = rt.update_state(|state, _| {
        state.run_sync_now(Some("kylver.kitty".to_owned()), false);
        true
    });
    assert!(rt.inspect_state(|s| s.save_error.is_none()));
    assert!(rt.inspect_state(|s| s.status_banner.is_none()));
    assert!(rt.inspect_state(|s| s.sync_feedback.is_some()));
    let _ = step_expect_frame(&mut rt, "app-sync success banner");
    assert!(rt.runtime().find("app-sync-feedback-banner").is_some());
    assert!(rt.runtime().find("settings-status-banner").is_none());
    assert!(rt.runtime().find("settings-error-banner").is_none());

    // 3. `ConfigChange::SyncConfig` refreshes state without redundantly invoking
    //    `sync_reload_plugins`, while `ConfigChange::Sync` (plugin dir change) DOES reload.
    let reloads_before = host.sync_reload_calls();
    let _ = rt.update_state(|state, _| {
        state.reload_for_change(ConfigChange::SyncConfig);
        true
    });
    assert_eq!(
        host.sync_reload_calls(),
        reloads_before,
        "ConfigChange::SyncConfig must not redundantly reload plugins"
    );
    let _ = rt.update_state(|state, _| {
        state.reload_for_change(ConfigChange::Sync);
        true
    });
    assert_eq!(
        host.sync_reload_calls(),
        reloads_before + 1,
        "ConfigChange::Sync must reload sync plugins"
    );
}

#[test]
fn app_sync_summary_counts_do_not_double_count_force_enabled_undetected_targets() {
    let (_host, mut state) = page_state(SettingsPage::AppSync);

    let (active_before, not_detected_before, conflicts_before) =
        pages::app_sync::summarize_sync_targets(&state.sync_targets);
    // Initial fixture has 4 active targets (gtk, kitty, ghostty, btop), 1 undetected inactive
    // (zed), 1 disabled (neovim), and 1 conflict (ghostty).
    assert_eq!(active_before, 4);
    assert_eq!(not_detected_before, 1);
    assert_eq!(conflicts_before, 1);
    assert_disjoint_sync_counts(&state, active_before, not_detected_before);

    // Force-enable undetected `kylver.zed`: it becomes active, so `active` increases by 1 and
    // `not_detected` decreases by 1 rather than double-counting it in both buckets.
    state.set_sync_target_mode("kylver.zed", SyncTargetMode::Enabled);
    let zed = state
        .sync_targets
        .iter()
        .find(|t| t.id == "kylver.zed")
        .expect("kylver.zed fixture");
    assert!(!zed.detected);
    assert!(zed.active);

    let (active_after, not_detected_after, conflicts_after) =
        pages::app_sync::summarize_sync_targets(&state.sync_targets);
    assert_eq!(active_after, active_before + 1);
    assert_eq!(not_detected_after, not_detected_before - 1);
    assert_eq!(conflicts_after, conflicts_before);
    assert_disjoint_sync_counts(&state, active_after, not_detected_after);
}

fn assert_disjoint_sync_counts(state: &SettingsState, active: usize, not_detected: usize) {
    assert!(active + not_detected <= state.sync_targets.len());
}

#[test]
fn sync_drawer_keeps_actions_and_fields_under_their_target() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::AppSync, (SETTINGS_WIDTH, 1600.0));
    step_expect_frame(&mut rt, "collapsed sync targets");
    let kitty = "app-sync-target-row-kylver.kitty";
    let ghostty = "app-sync-target-row-kylver.ghostty";
    let force = "app-sync-force-kylver.ghostty";
    let font = "settings-switch-sync-kylver.kitty-sync_font";
    assert!(rt.runtime().find("app-sync-actions-kylver.gtk").is_none());
    click_control(&mut rt, ghostty, "open conflicting sync target");
    assert!(rt.runtime().find(force).is_some());
    click_control(&mut rt, kitty, "switch sync targets");
    assert!(rt.runtime().find(force).is_none());
    settle_drawer(&mut rt);
    assert_inline(&rt, [kitty, "app-sync-actions-kylver.kitty", ghostty]);
    assert_inline(&rt, [kitty, font, ghostty]);
    click_control(&mut rt, kitty, "close sync target");
    assert!(rt.runtime().find(font).is_none());
    let _ = rt.update_state(|s, _| {
        s.refresh_sync();
        true
    });
    step_expect_frame(&mut rt, "refresh collapsed targets");
    assert!(rt.runtime().find("app-sync-actions-kylver.gtk").is_none());
    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("sync monospace font");
        true
    });
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::AppSync)));
    step_expect_frame(&mut rt, "search sync schema");
    assert!(rt.runtime().find("settings-search-results").is_some());
    assert!(rt.runtime().find(font).is_none());
    let _ = rt.update_state(|s, _| {
        s.search_query.clear();
        s.select_sync_target("kylver.kitty");
        true
    });
    step_expect_frame(&mut rt, "reopen sync target");
    settle_drawer(&mut rt);
    assert!(rt.runtime().find(font).is_some());
    click_control(&mut rt, kitty, "close sync target again");
    assert!(rt.runtime().find(font).is_none());
}

#[test]
fn app_sync_revert_conflict_prompt_supports_cancel_escape_keep_and_force() {
    use kylver_protocol::ipc::SyncRevertMode;

    let (host, mut rt) = open_page(SettingsPage::AppSync);
    let _ = rt.update_state(|state, _| {
        state.select_sync_target("kylver.ghostty");
        state.revert_sync_target("kylver.ghostty");
        true
    });
    assert!(rt.inspect_state(|s| {
        s.sync_revert_conflict
            .as_ref()
            .is_some_and(|c| c.target_id == "kylver.ghostty")
    }));
    step_expect_frame(&mut rt, "app-sync revert conflict prompt");
    for key in [
        "app-sync-revert-conflict-kylver.ghostty",
        "app-sync-revert-force-kylver.ghostty",
        "app-sync-revert-keep-kylver.ghostty",
        "app-sync-revert-cancel-kylver.ghostty",
    ] {
        assert!(rt.runtime().find(key).is_some(), "missing {key}");
    }

    let _ = rt.update_state(|state, tx| {
        assert!(state.handle_key(&KeyEvent::from(Key::Escape), tx));
        true
    });
    assert!(rt.inspect_state(|s| s.sync_revert_conflict.is_none() && !s.should_close));

    let _ = rt.update_state(|state, _| {
        state.revert_sync_target("kylver.ghostty");
        state.keep_and_untrack_sync_target("kylver.ghostty");
        true
    });
    assert!(rt.inspect_state(|s| s.sync_revert_conflict.is_none()));
    assert_eq!(
        host.sync_revert_modes(),
        vec![
            ("kylver.ghostty".to_owned(), SyncRevertMode::Safe),
            ("kylver.ghostty".to_owned(), SyncRevertMode::Safe),
            ("kylver.ghostty".to_owned(), SyncRevertMode::Keep),
        ]
    );

    let _ = rt.update_state(|state, _| {
        state.force_revert_sync_target("kylver.kitty");
        true
    });
    assert_eq!(
        host.sync_revert_modes().last(),
        Some(&("kylver.kitty".to_owned(), SyncRevertMode::Force))
    );
}

#[test]
fn app_sync_feedback_marks_changes_pending_when_auto_sync_is_disabled() {
    let (_host, mut state) = page_state(SettingsPage::AppSync);
    state.set_sync_enabled(true);
    state.set_sync_auto(false);

    state.set_sync_target_mode("kylver.zed", SyncTargetMode::Enabled);
    assert!(
        state
            .sync_feedback
            .as_deref()
            .is_some_and(|msg| msg.contains("pending Sync Now"))
    );

    state.set_sync_target_mode("kylver.kitty", SyncTargetMode::Disabled);
    assert!(
        state
            .sync_feedback
            .as_deref()
            .is_some_and(|msg| !msg.contains("pending Sync Now"))
    );

    state.set_sync_target_tone("kylver.zed", SyncToneOverride::Darker);
    assert!(
        state
            .sync_feedback
            .as_deref()
            .is_some_and(|msg| msg.contains("pending Sync Now"))
    );

    state.set_sync_target_tone("kylver.kitty", SyncToneOverride::Darker);
    assert!(
        state
            .sync_feedback
            .as_deref()
            .is_some_and(|msg| !msg.contains("pending Sync Now"))
    );

    state.update_sync_target_setting("kylver.zed", "sync_font", json!(false));
    assert!(
        state
            .sync_feedback
            .as_deref()
            .is_some_and(|msg| msg.contains("pending Sync Now"))
    );

    state.reset_sync_target_settings("kylver.zed");
    assert!(
        state
            .sync_feedback
            .as_deref()
            .is_some_and(|msg| msg.contains("pending Sync Now"))
    );
}

fn file_diff(path: &str, unified_diff: String) -> SyncFileDiff {
    SyncFileDiff {
        path: path.to_owned(),
        op_kind: "write".to_owned(),
        changed: true,
        conflict: false,
        unified_diff,
    }
}

fn preview_report(target_id: &str, files: Vec<SyncFileDiff>) -> SyncPreviewReport {
    SyncPreviewReport {
        global_tone: ThemeTone::Default,
        targets: vec![SyncTargetPreview {
            target_id: target_id.to_owned(),
            detected: true,
            active: true,
            effective_tone: ThemeTone::Default,
            files,
            gsettings: Vec::new(),
            reloads: Vec::new(),
            error: None,
        }],
    }
}

fn single_file_preview_report(target_id: &str, unified_diff: String) -> SyncPreviewReport {
    preview_report(
        target_id,
        vec![file_diff("/virtual/kitty.conf", unified_diff)],
    )
}

fn long_unified_diff() -> String {
    use std::fmt::Write as _;

    let mut diff = String::from("--- a/theme.conf\n+++ b/theme.conf\n@@ -1,140 +1,140 @@\n");
    for i in 1..=137 {
        writeln!(diff, " line {i}").ok();
    }
    diff.push_str("-old_final_setting = 0\n+new_final_setting = 1\n");
    diff
}

fn open_preview_report(rt: &mut Panel, report: SyncPreviewReport) {
    let _ = rt.update_state(|state, _| {
        state.sync_preview = Some(report);
        state.sync_preview_modal_open = true;
        true
    });
}

fn has_rendered_text(rt: &Panel, expected: &str) -> bool {
    rt.runtime()
        .elements()
        .iter()
        .any(|el| !el.exiting && el.text.as_deref() == Some(expected))
}

fn assert_diff_collapsed_labels(rt: &Panel) {
    for expected in ["22 more lines omitted", "Show full diff"] {
        assert!(has_rendered_text(rt, expected), "missing `{expected}`");
    }
    for hidden in ["-old_final_setting = 0", "+new_final_setting = 1"] {
        assert!(!has_rendered_text(rt, hidden), "unexpected `{hidden}`");
    }
}

fn assert_diff_expanded_labels(rt: &Panel) {
    for expected in [
        "Showing all 142 lines",
        "Collapse diff",
        "-old_final_setting = 0",
        "+new_final_setting = 1",
    ] {
        assert!(has_rendered_text(rt, expected), "missing `{expected}`");
    }
}

fn scroll_and_click_diff_toggle(rt: &mut Panel, toggle_key: &str, context: &str) {
    settle_drawer(rt);
    let _ = rt.update_state(|_, tx| {
        tx.scroll_center_in_instant("settings-page-scroll", "app-sync-preview-panel");
        true
    });
    step_expect_frame(rt, context);
    let _ = rt.update_state(|_, tx| {
        tx.scroll_center_in_instant("app-sync-preview-scroll", toggle_key);
        true
    });
    step_expect_frame(rt, context);

    let elements = rt.runtime().elements();
    let toggle = elements
        .iter()
        .find(|el| el.key.as_deref() == Some(toggle_key))
        .unwrap_or_else(|| panic!("{context}: missing {toggle_key}"));
    let viewport = elements
        .iter()
        .find(|el| el.key.as_deref() == Some("app-sync-preview-scroll"))
        .unwrap_or_else(|| panic!("{context}: missing app-sync-preview-scroll"));
    assert!(!toggle.disabled, "{context}: toggle must be enabled");
    assert!(
        toggle.visible[2] > 0.0 && toggle.visible[3] > 0.0,
        "{context}: toggle must be visible after scrolling ({:?})",
        toggle.visible
    );
    let [_, y, _, height] = toggle.rect;
    let [_, top, _, shown] = viewport.rect;
    assert!(
        y >= top - 1.0 && y + height <= top + shown + 1.0,
        "{context}: toggle {:?} outside preview viewport {:?}",
        toggle.rect,
        viewport.rect
    );
    click_control(rt, toggle_key, context);
}

#[test]
fn app_sync_preview_expands_and_collapses_long_diffs() {
    let (_host, mut rt) = open_page(SettingsPage::AppSync);
    let toggle = "app-sync-diff-toggle-kylver.kitty-0";
    let short_diff = "--- a/k\n+++ b/k\n@@ -1 +1 @@\n-a\n+b\n".to_owned();
    open_preview_report(
        &mut rt,
        single_file_preview_report("kylver.kitty", short_diff),
    );
    step_expect_frame(&mut rt, "short sync diff preview");
    assert!(
        rt.runtime()
            .find("app-sync-diff-footer-kylver.kitty-0")
            .is_none()
    );

    open_preview_report(
        &mut rt,
        single_file_preview_report("kylver.kitty", long_unified_diff()),
    );
    settle_drawer(&mut rt);
    let collapsed_max = rt.inspect_state(|s| s.sync_preview_bar.pos().max[1]);
    assert!(
        rt.runtime()
            .find("app-sync-diff-footer-kylver.kitty-0")
            .is_some()
    );
    assert!(!rt.inspect_state(|s| s.is_sync_diff_expanded("kylver.kitty", 0)));
    assert!(collapsed_max > 0.0);
    assert_diff_collapsed_labels(&rt);

    scroll_and_click_diff_toggle(&mut rt, toggle, "expand long sync diff");
    let expanded_max = rt.inspect_state(|s| s.sync_preview_bar.pos().max[1]);
    assert!(rt.inspect_state(|s| s.is_sync_diff_expanded("kylver.kitty", 0)));
    assert!(
        expanded_max > collapsed_max,
        "expanding must increase scrollable diff height ({expanded_max} <= {collapsed_max})"
    );
    assert!(rt.runtime().find(toggle).is_some());
    assert_diff_expanded_labels(&rt);

    scroll_and_click_diff_toggle(&mut rt, toggle, "collapse long sync diff");
    assert!(!rt.inspect_state(|s| s.is_sync_diff_expanded("kylver.kitty", 0)));
    let recollapsed_max = rt.inspect_state(|s| s.sync_preview_bar.pos().max[1]);
    assert!((recollapsed_max - collapsed_max).abs() < 0.5);
    assert_diff_collapsed_labels(&rt);

    scroll_and_click_diff_toggle(&mut rt, toggle, "re-expand before close");
    assert!(rt.inspect_state(|s| s.is_sync_diff_expanded("kylver.kitty", 0)));
    let _ = rt.update_state(|state, _| {
        state.close_sync_preview();
        true
    });
    assert!(!rt.inspect_state(|s| s.is_sync_diff_expanded("kylver.kitty", 0)));

    open_preview_report(
        &mut rt,
        single_file_preview_report("kylver.kitty", long_unified_diff()),
    );
    scroll_and_click_diff_toggle(&mut rt, toggle, "expand before re-preview");
    assert!(rt.inspect_state(|s| s.is_sync_diff_expanded("kylver.kitty", 0)));
    let _ = rt.update_state(|state, _| {
        state.preview_sync_target(Some("kylver.kitty".to_owned()));
        true
    });
    assert!(!rt.inspect_state(|s| s.is_sync_diff_expanded("kylver.kitty", 0)));
}

#[test]
fn app_sync_preview_toggle_targets_nonzero_file_index() {
    let (_host, mut rt) = open_page(SettingsPage::AppSync);
    let short_diff = "--- a/short.conf\n+++ b/short.conf\n@@ -1 +1 @@\n-x\n+y\n".to_owned();
    let report = preview_report(
        "kylver.kitty",
        vec![
            file_diff("/virtual/short.conf", short_diff),
            file_diff("/virtual/long.conf", long_unified_diff()),
        ],
    );
    open_preview_report(&mut rt, report);
    settle_drawer(&mut rt);
    assert!(
        rt.runtime()
            .find("app-sync-diff-footer-kylver.kitty-0")
            .is_none()
    );
    assert!(
        rt.runtime()
            .find("app-sync-diff-footer-kylver.kitty-1")
            .is_some()
    );
    assert_diff_collapsed_labels(&rt);

    let toggle = "app-sync-diff-toggle-kylver.kitty-1";
    scroll_and_click_diff_toggle(&mut rt, toggle, "expand second file diff");
    assert!(!rt.inspect_state(|s| s.is_sync_diff_expanded("kylver.kitty", 0)));
    assert!(rt.inspect_state(|s| s.is_sync_diff_expanded("kylver.kitty", 1)));
    assert_diff_expanded_labels(&rt);

    scroll_and_click_diff_toggle(&mut rt, toggle, "collapse second file diff");
    assert!(!rt.inspect_state(|s| s.is_sync_diff_expanded("kylver.kitty", 1)));
    assert_diff_collapsed_labels(&rt);
}

fn find_el_rect(rt: &Panel, key: &str) -> [f32; 4] {
    rt.runtime()
        .elements()
        .iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element `{key}`"))
        .rect
}

fn customize_button_count(rt: &Panel) -> usize {
    rt.runtime()
        .elements()
        .iter()
        .filter(|el| !el.exiting && el.label.as_deref() == Some("Customize Reducer"))
        .count()
}

fn assert_within_x_bounds(inner: [f32; 4], outer: [f32; 4], ctx: &str) {
    let eps = 1.5;
    assert!(
        inner[0] >= outer[0] - eps && inner[0] + inner[2] <= outer[0] + outer[2] + eps,
        "{ctx}: {inner:?} overflows horizontally outside {outer:?}"
    );
}

fn assert_rects_disjoint(a: [f32; 4], b: [f32; 4], ctx: &str) {
    let eps = 0.5;
    let overlaps = a[0] < b[0] + b[2] - eps
        && b[0] < a[0] + a[2] - eps
        && a[1] < b[1] + b[3] - eps
        && b[1] < a[1] + a[3] - eps;
    assert!(!overlaps, "{ctx}: unexpected overlap {a:?} vs {b:?}");
}

fn assert_btop_copy_and_banner(rt: &Panel) {
    assert_eq!(customize_button_count(rt), 1);
    for (key, expected) in [
        ("app-sync-customize-kylver.btop", true),
        ("app-sync-empty-schema-edit-kylver.btop", false),
        ("app-sync-reset-kylver.btop", false),
    ] {
        assert_eq!(rt.runtime().find(key).is_some(), expected, "key {key}");
    }
    for copy in [
        "Last sync failed",
        "Apply btop settings during sync.",
        "Following Appearance variant: Default",
        "Edit the Luau script that generates the btop configuration.",
    ] {
        assert!(has_rendered_text(rt, copy), "missing `{copy}`");
    }
    let error_banner = find_el_rect(rt, "app-sync-error-banner-kylver.btop");
    let mode_row = find_el_rect(rt, "settings-row-app-sync-target-mode-kylver.btop");
    assert!(
        error_banner[1] + error_banner[3] <= mode_row[1],
        "error banner {error_banner:?} must sit separated above form row {mode_row:?}"
    );
}

fn assert_btop_footer_order(rt: &Panel) {
    let footer = find_el_rect(rt, "app-sync-actions-kylver.btop");
    let revert = find_el_rect(rt, "app-sync-revert-kylver.btop");
    let preview = find_el_rect(rt, "app-sync-preview-kylver.btop");
    let sync = find_el_rect(rt, "app-sync-run-kylver.btop");
    assert!(
        revert[0] + revert[2] < preview[0] && preview[0] + preview[2] < sync[0],
        "expected Revert ({revert:?}) < Preview Diff ({preview:?}) < Sync Now ({sync:?})"
    );
    for (name, rect) in [("revert", revert), ("preview", preview), ("sync", sync)] {
        assert_within_x_bounds(rect, footer, name);
    }
}

fn pick_btop_darker_tone(rt: &mut Panel) {
    let _ = rt.update_state(|_, tx| {
        tx.scroll_center_in_instant(
            "settings-page-scroll",
            "settings-choice-app-sync-tone-kylver.btop-toggle",
        );
        true
    });
    step_expect_frame(rt, "scroll btop tone dropdown");
    click_control(
        rt,
        "settings-choice-app-sync-tone-kylver.btop-toggle",
        "open btop tone dropdown",
    );
    assert!(
        rt.runtime()
            .find("settings-choice-app-sync-tone-kylver.btop-menu")
            .is_some()
    );
    let toggle_rect = find_el_rect(rt, "settings-choice-app-sync-tone-kylver.btop-toggle");
    let menu_rect = find_el_rect(rt, "settings-choice-app-sync-tone-kylver.btop-menu");
    assert!(
        menu_rect[0] + menu_rect[2] <= toggle_rect[0] + toggle_rect[2] + 1.5,
        "tone menu {menu_rect:?} overhangs right of toggle {toggle_rect:?}"
    );
    click_control(
        rt,
        "settings-choice-app-sync-tone-kylver.btop-opt-2",
        "pick Darker tone",
    );
    let tone = rt.inspect_state(|s| {
        s.sync_targets
            .iter()
            .find(|t| t.id == "kylver.btop")
            .and_then(|t| t.tone_override)
    });
    assert_eq!(tone, Some(ThemeTone::Darker));
    assert!(has_rendered_text(
        rt,
        "Overriding Appearance variant: Darker"
    ));
}

#[test]
fn app_sync_btop_shows_single_customize_separated_error_and_ordered_footer() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::AppSync, (1440.0, 900.0));
    let _ = rt.update_state(|state, _| {
        state.select_sync_target("kylver.btop");
        true
    });
    settle_drawer(&mut rt);

    assert_btop_copy_and_banner(&rt);
    assert_btop_footer_order(&rt);
    pick_btop_darker_tone(&mut rt);
}

#[test]
fn app_sync_schema_target_keeps_fields_single_customize_and_hides_clean_reset() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::AppSync, (1440.0, 900.0));
    let _ = rt.update_state(|state, _| {
        state.select_sync_target("kylver.kitty");
        true
    });
    settle_drawer(&mut rt);

    assert_eq!(customize_button_count(&rt), 1);
    for (key, expected) in [
        ("settings-switch-sync-kylver.kitty-sync_font", true),
        ("app-sync-customize-kylver.kitty", true),
        ("app-sync-reset-kylver.kitty", false),
    ] {
        assert_eq!(rt.runtime().find(key).is_some(), expected, "key {key}");
    }

    let _ = rt.update_state(|state, _| {
        state.update_sync_target_setting("kylver.kitty", "sync_font", json!(false));
        true
    });
    settle_drawer(&mut rt);
    assert!(rt.runtime().find("app-sync-reset-kylver.kitty").is_some());

    let _ = rt.update_state(|state, _| {
        state.reset_sync_target_settings("kylver.kitty");
        true
    });
    settle_drawer(&mut rt);
    assert!(rt.runtime().find("app-sync-reset-kylver.kitty").is_none());
}

fn assert_preview_wrap_and_badges(rt: &Panel, ctx: &str) {
    let panel = find_el_rect(rt, "app-sync-preview-panel");
    let close = find_el_rect(rt, "app-sync-preview-close");
    let toggle = find_el_rect(rt, "app-sync-diff-toggle-kylver.kitty-0");
    assert_within_x_bounds(close, panel, &format!("{ctx} preview close"));
    assert_within_x_bounds(toggle, panel, &format!("{ctx} preview diff toggle"));

    let diff_box = find_el_rect(rt, "app-sync-diff-kylver.kitty-0");
    let diff_path = find_el_rect(rt, "app-sync-diff-path-kylver.kitty-0");
    let diff_op = find_el_rect(rt, "app-sync-diff-op-kylver.kitty-0");
    let diff_status = find_el_rect(rt, "app-sync-diff-status-kylver.kitty-0");
    for (name, rect) in [
        ("path", diff_path),
        ("op badge", diff_op),
        ("status badge", diff_status),
    ] {
        assert_within_x_bounds(rect, diff_box, &format!("{ctx} diff {name}"));
    }
    assert_rects_disjoint(diff_path, diff_op, &format!("{ctx} path/op"));
    assert_rects_disjoint(diff_path, diff_status, &format!("{ctx} path/status"));
    assert_rects_disjoint(diff_op, diff_status, &format!("{ctx} op/status"));
}

#[test]
fn app_sync_btop_and_preview_wrap_cleanly_at_narrow_width_and_both_roundness_modes() {
    for (size_label, size) in [("wide", (1440.0, 900.0)), ("narrow", (760.0, 900.0))] {
        for (mode_label, roundness, mono) in [
            ("rounded-inter", 1.0_f32, "Inter"),
            ("square-firacode", 0.0_f32, "FiraCode Nerd Font"),
        ] {
            let ctx = format!("{size_label}/{mode_label}");
            let (_host, mut rt) = open_page_at_size(SettingsPage::AppSync, size);
            let _ = rt.update_state(|state, _| {
                state.patch_theme(ThemeOverride {
                    roundness: Some(roundness),
                    typography: Some(kylver_tokens::TypeOverride {
                        sans: Some(mono.to_owned()),
                        mono: Some("FiraCode Nerd Font".to_owned()),
                        base_size: None,
                    }),
                    ..ThemeOverride::default()
                });
                state.select_sync_target("kylver.btop");
                true
            });
            settle_drawer(&mut rt);

            let rounded_8 = rt.inspect_state(|s| s.look.round(8.0));
            if roundness == 0.0 {
                assert_eq!(rounded_8, 0.0, "{ctx}: square mode must resolve radii to 0");
            } else {
                assert!(
                    rounded_8 > 0.0,
                    "{ctx}: rounded mode must resolve radii > 0"
                );
            }

            let footer = find_el_rect(&rt, "app-sync-actions-kylver.btop");
            let revert = find_el_rect(&rt, "app-sync-revert-kylver.btop");
            let preview = find_el_rect(&rt, "app-sync-preview-kylver.btop");
            let sync = find_el_rect(&rt, "app-sync-run-kylver.btop");
            for (name, rect) in [("revert", revert), ("preview", preview), ("sync", sync)] {
                assert_within_x_bounds(rect, footer, &format!("{ctx} {name}"));
            }
            assert_rects_disjoint(revert, preview, &format!("{ctx} revert/preview"));
            assert_rects_disjoint(preview, sync, &format!("{ctx} preview/sync"));

            let long_path = "/home/user/.config/very/deeply/nested/application/themes/kylver-generated-palette.conf";
            let mut report = preview_report(
                "kylver.kitty",
                vec![SyncFileDiff {
                    path: long_path.to_owned(),
                    op_kind: "write".to_owned(),
                    changed: true,
                    conflict: true,
                    unified_diff: long_unified_diff(),
                }],
            );
            report.global_tone = ThemeTone::Contrast;
            open_preview_report(&mut rt, report);
            settle_drawer(&mut rt);

            assert_preview_wrap_and_badges(&rt, &ctx);
        }
    }
}

#[test]
fn app_sync_opt_in_copy_distinguishes_detected_and_undetected_disabled_targets() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::AppSync, (1200.0, 900.0));
    let _ = step_expect_frame(&mut rt, "app-sync initial frame");
    assert!(has_rendered_text(
        &rt,
        "Mirror active Kylver theme colors, typography, opacity, and cursor settings to enabled external apps."
    ));

    // Detected target in Disabled mode shows opt-in requirement.
    let _ = rt.update_state(|state, _| {
        state.select_sync_target("kylver.neovim");
        true
    });
    settle_drawer(&mut rt);
    assert!(has_rendered_text(
        &rt,
        "Opt-in required. Choose Auto or Enabled to sync neovim."
    ));

    // Undetected target in Disabled mode shows both undetected and opt-in note.
    let _ = rt.update_state(|state, _| {
        state.set_sync_target_mode("kylver.zed", SyncTargetMode::Disabled);
        state.select_sync_target("kylver.zed");
        true
    });
    settle_drawer(&mut rt);
    assert!(has_rendered_text(
        &rt,
        "zed not detected. Opt-in required; choose Enabled to sync anyway."
    ));
}
