// SPDX-License-Identifier: MIT

use super::{category_matches, sync_editor_target, tone_label};
use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, OwnedSegmentChoice, PickHandler, RowSpec, action_button,
    badge_pill, choice_menu, danger_action_button, group_card, mix_srgb, mono_font, option_row,
    panel_border, row_desc_font, row_title_font, segmented_toggles_owned, small_medium_font,
};
use crate::schema_form::{SchemaFormTarget, build_schema_rows, field_matches_query};
use crate::search::SearchQuery;
use crate::state::{SettingsState, SyncPauseScope, SyncWriteConfirm, target_has_conflict};
use kylver_kit::{IconName, KylverLook};
use kylver_luau::SettingFieldSchema;
use kylver_protocol::ipc::{SyncTargetMode, SyncToneOverride};
use kylver_services::SyncPluginDescriptor;
use rune::{Color, Cursor, El, Tx, col, row, text};
use std::borrow::Cow;
use std::rc::Rc;

pub(super) fn card(
    state: &SettingsState,
    target: &SyncPluginDescriptor,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let look = &state.look;
    let has_conflict = target_has_conflict(target);
    let pause_scope = SyncPauseScope::classify(state.sync_enabled, target);
    let pending_write = state
        .sync_write_confirm
        .as_ref()
        .filter(|c| c.target_id == target.id);

    let mut sections = col().w_full().min_w(0.0).gap(12.0);
    sections = push_status_banners(sections, state, target, pause_scope);

    let mut form_rows: Vec<Option<El>> = Vec::new();
    form_rows.push(Some(mode_row(look, target)));
    form_rows.push(Some(tone_row(state, look, target, menu_layer)));
    form_rows.extend(schema_rows(state, target, query, menu_layer));
    form_rows.push(Some(advanced_row(look, target)));
    if let Some(form_card) = group_card(look, form_rows) {
        sections = sections.child(form_card);
    }

    if let Some(confirm) = pending_write {
        sections = sections.child(write_confirm_banner(look, confirm));
    }
    sections = sections.child(footer_actions(look, target, has_conflict, pause_scope));
    Some(sections)
}

fn push_status_banners(
    mut sections: El,
    state: &SettingsState,
    target: &SyncPluginDescriptor,
    pause_scope: Option<SyncPauseScope>,
) -> El {
    let look = &state.look;
    if !target.conflict_paths.is_empty() {
        sections = sections.child(issue_banner(look, target, Issue::Conflict));
    }
    if let Some(conflict) = state
        .sync_revert_conflict
        .as_ref()
        .filter(|c| c.target_id == target.id)
    {
        sections = sections.child(revert_conflict_banner(look, target, &conflict.paths));
    }
    if let Some(err) = &target.last_error {
        sections = sections.child(issue_banner(look, target, Issue::Error(err)));
    }
    if let Some(scope) = pause_scope {
        sections = sections.child(pause_notice(look, &target.id, scope));
    }
    sections
}

fn target_short_name(target: &SyncPluginDescriptor) -> &str {
    target
        .id
        .rsplit('.')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(&target.name)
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
        .px(14.0)
        .py(12.0)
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
        .child(revert_conflict_actions(look, &target.id))
}

enum Issue<'a> {
    Conflict,
    Error(&'a str),
}

fn issue_banner(look: &KylverLook, target: &SyncPluginDescriptor, issue: Issue<'_>) -> El {
    let c = &look.kit.c;
    let (key, fill, border, title_fg, msg_fg, icon, title, message) = match issue {
        Issue::Conflict => (
            format!("app-sync-conflict-banner-{}", target.id),
            c.warning.bg,
            c.warning.border,
            c.warning.fg,
            c.warning.fg,
            IconName::Warning,
            "Manual edits detected — sync paused to protect your changes",
            target.conflict_paths.join("\n"),
        ),
        Issue::Error(err) => (
            format!("app-sync-error-banner-{}", target.id),
            look.bg_base,
            look.kit.alpha(c.danger.border, 0.45),
            c.danger.fg,
            c.text_base,
            IconName::Warning,
            "Last sync failed",
            err.to_owned(),
        ),
    };
    col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .px(14.0)
        .py(12.0)
        .gap(6.0)
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, border)
        .child(
            row()
                .gap(8.0)
                .items_center()
                .child(look.icon_el(icon, 14.0, title_fg))
                .child(text(title).font(row_title_font(look)).color(title_fg)),
        )
        .child(text(message).font(mono_font(look)).color(msg_fg).wrap())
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

    let short_name = target_short_name(target);
    let detect_note = if target.detected {
        format!("Apply {short_name} settings during sync.")
    } else {
        format!("{short_name} not detected. Choose Enabled to sync anyway.")
    };
    option_row(
        look,
        RowSpec::new(
            &format!("app-sync-target-mode-{}", target.id),
            "Activation",
            &detect_note,
        ),
        mode_strip,
    )
}

fn tone_row(
    state: &SettingsState,
    look: &KylverLook,
    target: &SyncPluginDescriptor,
    menu_layer: &mut Vec<El>,
) -> El {
    let current_override = SyncToneOverride::from_option(target.tone_override);
    let current_label = match current_override {
        SyncToneOverride::Inherit => "Inherit".to_owned(),
        SyncToneOverride::Default => "Default".to_owned(),
        SyncToneOverride::Darker => "Darker".to_owned(),
        SyncToneOverride::Lighter => "Lighter".to_owned(),
        SyncToneOverride::Contrast => "Contrast".to_owned(),
    };
    let options: Vec<ChoiceOption> = [
        ("Inherit", SyncToneOverride::Inherit),
        ("Default", SyncToneOverride::Default),
        ("Darker", SyncToneOverride::Darker),
        ("Lighter", SyncToneOverride::Lighter),
        ("Contrast", SyncToneOverride::Contrast),
    ]
    .into_iter()
    .map(|(label, ov)| {
        let id = target.id.clone();
        let selected = current_override == ov;
        ChoiceOption::new(label, selected, move |s, _| {
            s.set_sync_target_tone(&id, ov);
        })
    })
    .collect();
    let tone_menu = choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Owned(format!("app-sync-tone-{}", target.id)),
            title: Cow::Borrowed("Theme tone"),
            current: current_label,
            disabled: false,
            options,
        },
        menu_layer,
    );
    let tone_desc = match target.tone_override {
        None => format!("Global tone: {}", tone_label(target.effective_tone)),
        Some(ov) => format!("Overriding global tone: {}", tone_label(ov)),
    };
    option_row(
        look,
        RowSpec::new(
            &format!("app-sync-target-tone-{}", target.id),
            "Theme tone",
            &tone_desc,
        ),
        tone_menu,
    )
}

fn advanced_row(look: &KylverLook, target: &SyncPluginDescriptor) -> El {
    let customize_id = target.id.clone();
    let short_name = target_short_name(target);
    let description =
        format!("Edit the Luau script that generates the {short_name} configuration.");
    option_row(
        look,
        RowSpec::new(
            &format!("app-sync-advanced-{}", target.id),
            "Advanced",
            &description,
        ),
        action_button(
            look,
            format!("app-sync-customize-{}", target.id),
            "Customize Reducer",
            Some(IconName::Code),
            false,
            false,
            move |s, _| s.customize_sync_reducer(&customize_id),
        ),
    )
}

fn pause_notice(look: &KylverLook, target_id: &str, scope: SyncPauseScope) -> El {
    let c = &look.kit.c;
    let mut badges = row().gap(6.0).flex_wrap().items_center();
    for label in scope.badges() {
        let tone = if *label == "Not detected" {
            BadgeTone::Muted
        } else {
            BadgeTone::Warning
        };
        badges = badges.child(badge_pill(look, *label, tone));
    }
    col()
        .key(format!("app-sync-pause-notice-{target_id}"))
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .py(8.0)
        .gap(6.0)
        .radius(look.round(8.0))
        .fill(c.warning.bg)
        .border(1.0, c.warning.border)
        .child(badges)
        .child(
            text(scope.notice())
                .font(row_desc_font(look))
                .color(c.warning.fg)
                .wrap(),
        )
}

fn write_confirm_copy(confirm: &SyncWriteConfirm) -> (String, String, &'static str) {
    let name = &confirm.target_name;
    let title = match (confirm.force, confirm.pause_scope) {
        (true, Some(_)) => format!("Overwrite manual edits for {name} once?"),
        (true, None) => format!("Overwrite manual edits for {name}?"),
        (false, Some(_)) => format!("Sync {name} once?"),
        (false, None) => format!("Sync {name}?"),
    };
    let mut parts = Vec::new();
    if let Some(scope) = confirm.pause_scope {
        parts.push(format!(
            "After this one-time write, {}.",
            scope.remains_note()
        ));
    }
    if confirm.force {
        parts.push("Manual edits in the file(s) below will be overwritten.".to_owned());
    } else if confirm.has_conflict {
        parts.push("Conflicting files with manual edits will be skipped.".to_owned());
    }
    let button_label = match (confirm.force, confirm.pause_scope) {
        (true, Some(_)) => "Overwrite Once",
        (true, None) => "Overwrite",
        (false, _) => "Sync Once",
    };
    (title, parts.join(" "), button_label)
}

fn write_scope_fallback(confirm: &SyncWriteConfirm) -> String {
    if confirm.owned_file_count > 0 {
        format!(
            "{} managed file(s) for {} — run Preview Diff to inspect exact paths",
            confirm.owned_file_count, confirm.target_id
        )
    } else {
        format!(
            "Planned files for {} (no tracked files yet — run Preview Diff to inspect exact paths)",
            confirm.target_id
        )
    }
}

fn write_scope_body(confirm: &SyncWriteConfirm) -> String {
    if !confirm.write_paths.is_empty() {
        return confirm.write_paths.join("\n");
    }
    if confirm.has_preview {
        return if confirm.skipped_paths.is_empty() {
            "No file changes pending".to_owned()
        } else {
            "None \u{2014} all pending changes are skipped conflicts".to_owned()
        };
    }
    write_scope_fallback(confirm)
}

fn scope_block(look: &KylverLook, heading: &'static str, body: String, color: Color) -> El {
    col()
        .w_full()
        .min_w(0.0)
        .gap(2.0)
        .child(text(heading).font(row_desc_font(look)).color(color).wrap())
        .child(text(body).font(mono_font(look)).color(color).wrap())
}

fn write_confirm_actions(
    look: &KylverLook,
    confirm: &SyncWriteConfirm,
    confirm_label: &'static str,
) -> El {
    let confirm_key = format!("app-sync-write-confirm-btn-{}", confirm.target_id);
    let cancel_key = format!("app-sync-write-cancel-{}", confirm.target_id);
    let confirm_btn = if confirm.force {
        danger_action_button(
            look,
            confirm_key,
            confirm_label,
            Some(IconName::Warning),
            false,
            |s, _| s.confirm_sync_write(),
        )
    } else {
        action_button(
            look,
            confirm_key,
            confirm_label,
            Some(IconName::Refresh),
            true,
            false,
            |s, _| s.confirm_sync_write(),
        )
    };
    row()
        .w_full()
        .flex_wrap()
        .gap(8.0)
        .items_center()
        .child(confirm_btn)
        .child(action_button(
            look,
            cancel_key,
            "Cancel",
            Some(IconName::Close),
            false,
            false,
            |s, _| s.cancel_sync_write(),
        ))
}

fn write_confirm_banner(look: &KylverLook, confirm: &SyncWriteConfirm) -> El {
    let c = &look.kit.c;
    let colors = if confirm.force { &c.danger } else { &c.warning };
    let (title, body, confirm_label) = write_confirm_copy(confirm);
    let write_heading = if confirm.force {
        "Files to overwrite:"
    } else {
        "Files to write:"
    };
    let write_body = write_scope_body(confirm);

    let mut banner = col()
        .key(format!("app-sync-write-confirm-{}", confirm.target_id))
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .py(10.0)
        .gap(8.0)
        .radius(look.round(8.0))
        .fill(colors.bg)
        .border(1.0, colors.border)
        .child(
            row()
                .gap(6.0)
                .items_center()
                .child(look.icon_el(IconName::Warning, 14.0, colors.fg))
                .child(
                    text(title)
                        .font(row_title_font(look))
                        .color(colors.fg)
                        .wrap(),
                ),
        )
        .child(text(body).font(row_desc_font(look)).color(colors.fg).wrap())
        .child(scope_block(look, write_heading, write_body, colors.fg));

    if !confirm.skipped_paths.is_empty() {
        banner = banner.child(scope_block(
            look,
            "Skipped conflicts:",
            confirm.skipped_paths.join("\n"),
            colors.fg,
        ));
    }

    banner.child(write_confirm_actions(look, confirm, confirm_label))
}

enum FooterButtonTone {
    Ghost,
    Primary,
}

struct FooterButton {
    key: String,
    label: &'static str,
    icon: IconName,
    tone: FooterButtonTone,
}

fn footer_button(
    look: &KylverLook,
    spec: FooterButton,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let c = &look.kit.c;
    let (fill, border, ink, hover, pressed, px, ring_offset) = match spec.tone {
        FooterButtonTone::Ghost => (
            Color::TRANSPARENT,
            Color::TRANSPARENT,
            c.text_base,
            c.hover,
            c.pressed,
            10.0,
            -2.0,
        ),
        FooterButtonTone::Primary => (
            c.bg_accent,
            look.border_accent,
            c.text_inverse,
            mix_srgb(c.bg_accent, c.text_inverse, 0.12),
            mix_srgb(c.bg_accent, c.text_inverse, 0.20),
            12.0,
            2.0,
        ),
    };
    row()
        .key(spec.key)
        .role("button")
        .label(spec.label)
        .min_h(30.0)
        .px(px)
        .py(5.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, border)
        .focusable(true)
        .focus_ring(2.0, ring_offset, c.border_focus)
        .cursor(Cursor::Pointer)
        .hover(hover)
        .press(pressed)
        .press_on_return()
        .on_press(on_press)
        .child(look.icon_el(spec.icon, 14.0, ink))
        .child(
            text(spec.label)
                .font(small_medium_font(look))
                .color(ink)
                .a11y_hidden(),
        )
}

fn footer_left_actions(look: &KylverLook, target: &SyncPluginDescriptor) -> El {
    let revert_id = target.id.clone();
    let mut left = row()
        .grow(1.0)
        .min_w(0.0)
        .flex_wrap()
        .gap(8.0)
        .items_center()
        .child(footer_button(
            look,
            FooterButton {
                key: format!("app-sync-revert-{}", target.id),
                label: "Revert",
                icon: IconName::RotateCcw,
                tone: FooterButtonTone::Ghost,
            },
            move |s, _| s.revert_sync_target(&revert_id),
        ));

    if !target.user_settings.is_empty() {
        let reset_id = target.id.clone();
        left = left.child(action_button(
            look,
            format!("app-sync-reset-{}", target.id),
            "Reset Settings",
            Some(IconName::Refresh),
            false,
            false,
            move |s, _| s.reset_sync_target_settings(&reset_id),
        ));
    }
    left
}

fn footer_right_actions(
    look: &KylverLook,
    target: &SyncPluginDescriptor,
    has_conflict: bool,
    is_paused: bool,
) -> El {
    let mut right = row().min_w(0.0).flex_wrap().gap(8.0).items_center();

    if has_conflict {
        let force_id = target.id.clone();
        let force_label = if is_paused {
            "Overwrite Once"
        } else {
            "Force Overwrite"
        };
        right = right.child(action_button(
            look,
            format!("app-sync-force-{}", target.id),
            force_label,
            Some(IconName::Warning),
            false,
            false,
            move |s, tx| {
                s.request_sync_write(&force_id, true);
                tx.scroll_into_view_in(
                    "settings-page-scroll",
                    format!("app-sync-write-confirm-{force_id}"),
                );
            },
        ));
    }

    let preview_id = target.id.clone();
    right = right.child(action_button(
        look,
        format!("app-sync-preview-{}", target.id),
        "Preview Diff",
        None,
        false,
        false,
        move |s, _| s.preview_sync_target(Some(preview_id.clone())),
    ));

    right.child(footer_sync_button(look, &target.id, is_paused))
}

fn footer_sync_button(look: &KylverLook, target_id: &str, is_paused: bool) -> El {
    let sync_id = target_id.to_owned();
    if is_paused {
        action_button(
            look,
            format!("app-sync-run-{target_id}"),
            "Sync Once",
            Some(IconName::Refresh),
            false,
            false,
            move |s, tx| {
                s.request_sync_write(&sync_id, false);
                tx.scroll_into_view_in(
                    "settings-page-scroll",
                    format!("app-sync-write-confirm-{sync_id}"),
                );
            },
        )
    } else {
        footer_button(
            look,
            FooterButton {
                key: format!("app-sync-run-{target_id}"),
                label: "Sync Now",
                icon: IconName::Refresh,
                tone: FooterButtonTone::Primary,
            },
            move |s, _| s.run_sync_now(Some(sync_id.clone()), false),
        )
    }
}

fn footer_actions(
    look: &KylverLook,
    target: &SyncPluginDescriptor,
    has_conflict: bool,
    pause_scope: Option<SyncPauseScope>,
) -> El {
    row()
        .key(format!("app-sync-actions-{}", target.id))
        .w_full()
        .min_w(0.0)
        .pt(12.0)
        .flex_wrap()
        .gaps(8.0, 12.0)
        .items_center()
        .border_sides([1.0, 0.0, 0.0, 0.0], panel_border(look))
        .child(footer_left_actions(look, target))
        .child(footer_right_actions(
            look,
            target,
            has_conflict,
            pause_scope.is_some(),
        ))
}

fn schema_rows(
    state: &SettingsState,
    target: &SyncPluginDescriptor,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Vec<Option<El>> {
    if target.settings_schema.is_empty() {
        return Vec::new();
    }
    let look = &state.look;
    let target_matches_all = query.is_empty()
        || query.matches_fields(&[&target.name, &target.id, &target.description])
        || category_matches(target.category, query);
    let visible_fields: Vec<&SettingFieldSchema> = target
        .settings_schema
        .iter()
        .filter(|field| target_matches_all || field_matches_query(field, query))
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
