// SPDX-License-Identifier: MIT

use super::{category_matches, sync_editor_target, tone_label};
use crate::controls::{
    OwnedSegmentChoice, PickHandler, RowSpec, action_button, group_card, mono_font, option_row,
    row_desc_font, row_title_font, segmented_toggles_owned,
};
use crate::schema_form::{SchemaFormTarget, build_schema_rows, field_matches_needle};
use crate::state::SettingsState;
use kylver_kit::{IconName, KylverLook};
use kylver_luau::SettingFieldSchema;
use kylver_protocol::ipc::{SyncTargetMode, SyncTargetState, SyncToneOverride};
use kylver_services::SyncPluginDescriptor;
use rune::{El, Tx, col, row, text};
use std::rc::Rc;

pub(super) fn card(
    state: &SettingsState,
    target: &SyncPluginDescriptor,
    needle: &str,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let look = &state.look;
    let mut rows: Vec<Option<El>> = Vec::new();
    let has_conflict =
        target.status == SyncTargetState::Conflict || !target.conflict_paths.is_empty();

    if !target.conflict_paths.is_empty() {
        rows.push(Some(issue_banner(look, target, Issue::Conflict)));
    }
    if let Some(conflict) = state
        .sync_revert_conflict
        .as_ref()
        .filter(|c| c.target_id == target.id)
    {
        rows.push(Some(revert_conflict_banner(look, target, &conflict.paths)));
    }
    if let Some(err) = &target.last_error {
        rows.push(Some(issue_banner(look, target, Issue::Error(err))));
    }
    rows.push(Some(mode_row(look, target)));
    rows.push(Some(tone_row(look, target)));
    rows.push(Some(target_actions(look, target, has_conflict)));
    rows.extend(schema_rows(state, target, needle, menu_layer));
    group_card(look, rows)
}

fn revert_conflict_actions(look: &KylverLook, target_id: &str) -> El {
    let force_id = target_id.to_owned();
    let keep_id = target_id.to_owned();
    row()
        .w_full()
        .flex_wrap()
        .gap(8.0)
        .items_center()
        .child(action_button(
            look,
            format!("app-sync-revert-force-{target_id}"),
            "Force Revert",
            Some(IconName::Warning),
            false,
            false,
            move |s, _| s.force_revert_sync_target(&force_id),
        ))
        .child(action_button(
            look,
            format!("app-sync-revert-keep-{target_id}"),
            "Keep File & Untrack",
            Some(IconName::Check),
            false,
            false,
            move |s, _| s.keep_and_untrack_sync_target(&keep_id),
        ))
        .child(action_button(
            look,
            format!("app-sync-revert-cancel-{target_id}"),
            "Cancel",
            Some(IconName::Close),
            false,
            false,
            |s, _| s.cancel_revert_conflict(),
        ))
}

fn revert_conflict_banner(
    look: &KylverLook,
    target: &SyncPluginDescriptor,
    paths: &[String],
) -> El {
    let c = &look.kit.c;
    col()
        .key(format!("app-sync-revert-conflict-{}", target.id))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(14.0)
        .gap(6.0)
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .py(10.0)
                .gap(8.0)
                .radius(look.round(8.0))
                .fill(c.warning.bg)
                .border(1.0, c.warning.border)
                .child(
                    row()
                        .gap(6.0)
                        .items_center()
                        .child(look.icon_el(IconName::Warning, 14.0, c.warning.fg))
                        .child(
                            text("Revert paused — post-sync edits detected")
                                .font(row_title_font(look))
                                .color(c.warning.fg),
                        ),
                )
                .child(
                    text("Choose whether to discard later edits, keep the files on disk and stop tracking them, or cancel.")
                        .font(row_desc_font(look))
                        .color(c.warning.fg)
                        .wrap(),
                )
                .child(
                    text(paths.join("\n"))
                        .font(mono_font(look))
                        .color(c.warning.fg)
                        .wrap(),
                )
                .child(revert_conflict_actions(look, &target.id)),
        )
}

enum Issue<'a> {
    Conflict,
    Error(&'a str),
}

fn issue_banner(look: &KylverLook, target: &SyncPluginDescriptor, issue: Issue<'_>) -> El {
    let c = &look.kit.c;
    let (key, colors, icon, title, message) = match issue {
        Issue::Conflict => (
            format!("app-sync-conflict-banner-{}", target.id),
            &c.warning,
            IconName::Warning,
            "Manual edits detected — sync paused to protect your changes",
            target.conflict_paths.join("\n"),
        ),
        Issue::Error(err) => (
            format!("app-sync-error-banner-{}", target.id),
            &c.danger,
            IconName::Error,
            "Last sync error",
            err.to_owned(),
        ),
    };
    col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(14.0)
        .gap(6.0)
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .py(10.0)
                .gap(6.0)
                .radius(look.round(8.0))
                .fill(colors.bg)
                .border(1.0, colors.border)
                .child(
                    row()
                        .gap(6.0)
                        .items_center()
                        .child(look.icon_el(icon, 14.0, colors.fg))
                        .child(text(title).font(row_title_font(look)).color(colors.fg)),
                )
                .child(text(message).font(mono_font(look)).color(colors.fg).wrap()),
        )
}

fn mode_row(look: &KylverLook, target: &SyncPluginDescriptor) -> El {
    let id_auto = target.id.clone();
    let id_enabled = target.id.clone();
    let id_disabled = target.id.clone();
    let mode_key = format!("app-sync-mode-{}", target.id);
    let mode_choices: Vec<OwnedSegmentChoice> = vec![
        (
            "Auto".to_owned(),
            target.mode == SyncTargetMode::Auto,
            Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                s.set_sync_target_mode(&id_auto, SyncTargetMode::Auto);
            }) as PickHandler,
        ),
        (
            "Enabled".to_owned(),
            target.mode == SyncTargetMode::Enabled,
            Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                s.set_sync_target_mode(&id_enabled, SyncTargetMode::Enabled);
            }) as PickHandler,
        ),
        (
            "Disabled".to_owned(),
            target.mode == SyncTargetMode::Disabled,
            Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                s.set_sync_target_mode(&id_disabled, SyncTargetMode::Disabled);
            }) as PickHandler,
        ),
    ];
    let mode_strip = segmented_toggles_owned(look, &mode_key, mode_choices);

    let detect_note = if target.detected {
        "Application detected on this host. Auto activates syncing automatically."
    } else {
        "Application not currently detected on this host. Choose Enabled to sync anyway."
    };
    option_row(
        look,
        RowSpec::new(
            &format!("app-sync-target-mode-{}", target.id),
            "Activation mode",
            detect_note,
        ),
        mode_strip,
    )
}

fn tone_row(look: &KylverLook, target: &SyncPluginDescriptor) -> El {
    let current_override = SyncToneOverride::from_option(target.tone_override);
    let choices: Vec<OwnedSegmentChoice> = [
        ("Inherit", SyncToneOverride::Inherit),
        ("Default", SyncToneOverride::Default),
        ("Darker", SyncToneOverride::Darker),
        ("Lighter", SyncToneOverride::Lighter),
        ("Contrast", SyncToneOverride::Contrast),
    ]
    .into_iter()
    .map(|(label, ov)| {
        let id = target.id.clone();
        let active = current_override == ov;
        (
            label.to_owned(),
            active,
            Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                s.set_sync_target_tone(&id, ov);
            }) as PickHandler,
        )
    })
    .collect();
    let tone_key = format!("app-sync-tone-{}", target.id);
    let tone_strip = segmented_toggles_owned(look, &tone_key, choices);
    let tone_desc = match target.tone_override {
        None => format!(
            "Inheriting global theme tone ({}).",
            tone_label(target.effective_tone)
        ),
        Some(ov) => format!("Overriding global theme tone with {}.", tone_label(ov)),
    };
    option_row(
        look,
        RowSpec::new(
            &format!("app-sync-target-tone-{}", target.id),
            "Theme tone override",
            &tone_desc,
        ),
        tone_strip,
    )
}

fn sync_actions(look: &KylverLook, target: &SyncPluginDescriptor, has_conflict: bool) -> El {
    let preview_id = target.id.clone();
    let sync_id = target.id.clone();
    let force_id = target.id.clone();

    let mut action_strip = row()
        .w_full()
        .flex_wrap()
        .gap(8.0)
        .items_center()
        .child(action_button(
            look,
            format!("app-sync-preview-{}", target.id),
            "Preview Diff",
            Some(IconName::FileText),
            false,
            false,
            move |s, _| s.preview_sync_target(Some(preview_id.clone())),
        ))
        .child(action_button(
            look,
            format!("app-sync-run-{}", target.id),
            "Sync Now",
            Some(IconName::Refresh),
            true,
            false,
            move |s, _| s.run_sync_now(Some(sync_id.clone()), false),
        ));

    if has_conflict {
        action_strip = action_strip.child(action_button(
            look,
            format!("app-sync-force-{}", target.id),
            "Force Overwrite",
            Some(IconName::Warning),
            false,
            false,
            move |s, _| s.run_sync_now(Some(force_id.clone()), true),
        ));
    }

    action_strip
}

fn target_actions(look: &KylverLook, target: &SyncPluginDescriptor, has_conflict: bool) -> El {
    let c = &look.kit.c;
    let revert_id = target.id.clone();
    let reset_id = target.id.clone();
    let customize_id = target.id.clone();
    let action_strip = sync_actions(look, target, has_conflict)
        .child(action_button(
            look,
            format!("app-sync-revert-{}", target.id),
            "Revert",
            Some(IconName::Trash),
            false,
            false,
            move |s, _| s.revert_sync_target(&revert_id),
        ))
        .child(action_button(
            look,
            format!("app-sync-reset-{}", target.id),
            "Reset Settings",
            Some(IconName::Refresh),
            false,
            target.user_settings.is_empty(),
            move |s, _| s.reset_sync_target_settings(&reset_id),
        ))
        .child(action_button(
            look,
            format!("app-sync-customize-{}", target.id),
            "Customize Reducer",
            Some(IconName::Code),
            false,
            false,
            move |s, _| s.customize_sync_reducer(&customize_id),
        ));

    let files_meta = format!(
        "{} managed file(s) \u{00B7} v{} \u{00B7} {}",
        target.owned_file_count, target.version, target.id
    );
    col()
        .key(format!("app-sync-actions-{}", target.id))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(15.0)
        .gap(10.0)
        .child(
            col()
                .gap(2.0)
                .child(
                    text("Target actions")
                        .font(row_title_font(look))
                        .color(c.text_base),
                )
                .child(
                    text(files_meta)
                        .font(row_desc_font(look))
                        .color(c.text_muted),
                ),
        )
        .child(action_strip)
}

fn schema_rows(
    state: &SettingsState,
    target: &SyncPluginDescriptor,
    needle: &str,
    menu_layer: &mut Vec<El>,
) -> Vec<Option<El>> {
    let look = &state.look;
    if target.settings_schema.is_empty() {
        let customize_id = target.id.clone();
        vec![Some(option_row(
            look,
            RowSpec::new(
                &format!("app-sync-no-schema-{}", target.id),
                "No declarative settings",
                "This sync target exposes no settings_schema fields. Customize its Luau reducer directly to adjust behavior.",
            ),
            action_button(
                look,
                format!("app-sync-empty-schema-edit-{}", target.id),
                "Customize Reducer",
                Some(IconName::Code),
                false,
                false,
                move |s, _| s.customize_sync_reducer(&customize_id),
            ),
        ))]
    } else {
        let target_matches_all = needle.is_empty()
            || target.name.to_ascii_lowercase().contains(needle)
            || target.id.to_ascii_lowercase().contains(needle)
            || target.description.to_ascii_lowercase().contains(needle)
            || category_matches(target.category, needle);
        let visible_fields: Vec<&SettingFieldSchema> = target
            .settings_schema
            .iter()
            .filter(|field| target_matches_all || field_matches_needle(field, needle))
            .collect();

        let schema_target = SchemaFormTarget::SyncTarget(target.id.clone());
        let editor_target = sync_editor_target(state, target);
        build_schema_rows(
            state,
            look,
            &schema_target,
            &visible_fields,
            &|key| target.resolved_settings.get(key),
            editor_target,
            menu_layer,
        )
    }
}
