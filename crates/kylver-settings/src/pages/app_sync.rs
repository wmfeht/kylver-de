//! Page: App Sync — external theme & settings synchronization via sandboxed Luau reducers,
//! Strata-style global & per-target [`ThemeTone`] transforms with live 5-swatch preview,
//! category-grouped targets, dry-run unified diff preview, conflict/revert actions, and shared
//! RuneShell `[[settings_schema]]` controls.

use std::rc::Rc;

use kylver_kit::{IconName, KylverLook, bounded_scroll_with_bar, to_rune_color};
use kylver_luau::{ManifestSource, SettingFieldSchema, SyncCategory};
use kylver_protocol::ipc::{
    SyncFileDiff, SyncPreviewReport, SyncTargetMode, SyncTargetPreview, SyncTargetState,
    SyncToneOverride,
};
use kylver_services::{EditorTarget, SyncPluginDescriptor};
use kylver_tokens::{Rgba, SemanticTokens, ThemeTone};
use rune::{Color, Cursor, El, ScrollSpec, Tx, col, el, row, text};

use crate::controls::{
    BadgeTone, OwnedSegmentChoice, PickHandler, RowSpec, action_button, badge_pill, card_surface,
    control_border, group_card, icon_button, mono_font, option_row, panel_border, row_desc_font,
    row_title_font, section_heading, section_heading_font, segmented_toggles,
    segmented_toggles_owned, settings_bar_look, small_medium_font, switch_row,
};
use crate::schema_form::{
    SchemaFormTarget, build_schema_rows, field_matches_needle, schema_matches_search,
};
use crate::state::{SettingsState, is_safe_sync_target_id};

/// Searchable keywords for global settings search across the App Sync page.
pub const SEARCH_KEYWORDS: &str = "app sync external theme tone darker lighter contrast default auto sync preview diff revert overwrite conflict reducer luau toolkits terminals editors cli browsers desktop gsettings gtk qt kitty ghostty alacritty foot neovim zed vscode btop tmux";

/// Canonical display order for sync target categories.
const CATEGORY_ORDER: [SyncCategory; 6] = [
    SyncCategory::Toolkit,
    SyncCategory::Terminal,
    SyncCategory::Editor,
    SyncCategory::Cli,
    SyncCategory::Browser,
    SyncCategory::Desktop,
];

/// Computes the 5 live preview swatches (`surface.base`, `surface.raised`, `border.base`,
/// `text.base`, `surface.accent`) after applying `tone` to `tokens`.
#[must_use]
pub fn tone_preview_swatches(tokens: &SemanticTokens, tone: ThemeTone) -> [Rgba; 5] {
    let toned = tokens.with_tone(tone);
    [
        toned.surface.base,
        toned.surface.raised,
        toned.border.base,
        toned.text.base,
        toned.surface.accent,
    ]
}

/// Computes non-overlapping `(active, not_detected, conflicts)` summary counts for the App Sync
/// header row.
///
/// Force-enabled targets that are not detected on disk are counted under `active` only and are
/// never double-counted in `not_detected`.
#[must_use]
pub fn summarize_sync_targets(targets: &[SyncPluginDescriptor]) -> (usize, usize, usize) {
    let active = targets.iter().filter(|t| t.active).count();
    let not_detected = targets.iter().filter(|t| !t.detected && !t.active).count();
    let conflicts = targets
        .iter()
        .filter(|t| t.status == SyncTargetState::Conflict || !t.conflict_paths.is_empty())
        .count();
    (active, not_detected, conflicts)
}

/// Returns `true` if `needle` (already lowercased) matches global App Sync controls or any
/// discovered sync target or schema field.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    state
        .sync_targets
        .iter()
        .any(|target| target_matches(target, needle))
}

fn target_matches(target: &SyncPluginDescriptor, needle: &str) -> bool {
    if needle.is_empty()
        || target.id.to_ascii_lowercase().contains(needle)
        || target.name.to_ascii_lowercase().contains(needle)
        || target.description.to_ascii_lowercase().contains(needle)
        || category_title(target.category)
            .to_ascii_lowercase()
            .contains(needle)
        || target.category.as_str().contains(needle)
    {
        return true;
    }
    schema_matches_search(&target.settings_schema, needle)
}

const fn category_title(category: SyncCategory) -> &'static str {
    match category {
        SyncCategory::Toolkit => "Toolkits",
        SyncCategory::Terminal => "Terminals",
        SyncCategory::Editor => "Editors",
        SyncCategory::Cli => "CLI",
        SyncCategory::Browser => "Browsers",
        SyncCategory::Desktop => "Desktop",
    }
}

const fn tone_label(tone: ThemeTone) -> &'static str {
    match tone {
        ThemeTone::Default => "Default",
        ThemeTone::Darker => "Darker",
        ThemeTone::Lighter => "Lighter",
        ThemeTone::Contrast => "Contrast",
    }
}

const fn status_badge(status: SyncTargetState) -> (&'static str, BadgeTone) {
    match status {
        SyncTargetState::Ok | SyncTargetState::Skipped => ("Synced", BadgeTone::Success),
        SyncTargetState::NotDetected => ("Not Detected", BadgeTone::Muted),
        SyncTargetState::Conflict => ("Conflict", BadgeTone::Warning),
        SyncTargetState::Error => ("Error", BadgeTone::Danger),
        SyncTargetState::Disabled => ("Disabled", BadgeTone::Muted),
        SyncTargetState::NeverRun => ("Never Run", BadgeTone::Muted),
    }
}

fn sync_editor_target(
    state: &SettingsState,
    target: &SyncPluginDescriptor,
) -> Option<EditorTarget> {
    if !is_safe_sync_target_id(&target.id) {
        return None;
    }
    let entry_file = target
        .entry_path
        .strip_prefix(&target.plugin_dir)
        .ok()
        .and_then(|rel| rel.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("sync.luau")
        .to_owned();
    if target.source == ManifestSource::Bundled {
        Some(EditorTarget::BundledPlugin {
            bundled_dir: target.plugin_dir.clone(),
            user_dir: state.diagnostics.sync_dir.join(&target.id),
            entry_file,
        })
    } else {
        Some(EditorTarget::File(target.entry_path.clone()))
    }
}

/// Builds all visible App Sync page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    let mut out = Vec::new();
    let mut first = true;

    if let Some(feedback) = &state.sync_feedback {
        out.push(feedback_banner(look, feedback));
    }

    if let Some(card) = top_controls_card(state, look, &matches) {
        out.push(section_heading(look, "EXTERNAL THEME SYNC", first));
        first = false;
        out.push(card);
    }

    if state.sync_preview_modal_open
        && let Some(report) = &state.sync_preview
    {
        out.push(section_heading(look, "PREVIEW DIFF", first));
        first = false;
        out.push(preview_diff_panel(state, look, report));
    }

    let list_keywords_match = matches(
        "targets apps toolkits terminals editors cli browsers desktop bundled custom synced conflict error disabled",
    );
    let visible_targets: Vec<&SyncPluginDescriptor> = if list_keywords_match {
        state.sync_targets.iter().collect()
    } else {
        state
            .sync_targets
            .iter()
            .filter(|t| target_matches(t, &needle))
            .collect()
    };

    if visible_targets.is_empty() && list_keywords_match {
        if let Some(empty) = group_card(
            look,
            vec![Some(
                row()
                    .key("app-sync-empty-targets")
                    .w_full()
                    .px(18.0)
                    .py(18.0)
                    .child(
                        text("No external sync targets discovered. Install bundled sync plugins or place custom reducers in ~/.config/kylver/sync/.")
                            .font(row_desc_font(look))
                            .color(look.kit.c.text_muted)
                            .wrap(),
                    ),
            )],
        ) {
            out.push(section_heading(look, "SYNC TARGETS", first));
            first = false;
            out.push(empty);
        }
    } else {
        for category in CATEGORY_ORDER {
            let group: Vec<&SyncPluginDescriptor> = visible_targets
                .iter()
                .copied()
                .filter(|t| t.category == category)
                .collect();
            if group.is_empty() {
                continue;
            }
            if let Some(card) = category_targets_card(state, look, &group) {
                out.push(section_heading(
                    look,
                    &category_title(category).to_ascii_uppercase(),
                    first,
                ));
                first = false;
                out.push(card);
            }
        }
    }

    let selected = if needle.is_empty() {
        state
            .selected_sync_target
            .as_deref()
            .and_then(|id| state.sync_targets.iter().find(|t| t.id == id))
            .or_else(|| state.sync_targets.first())
    } else {
        state
            .selected_sync_target
            .as_deref()
            .and_then(|id| visible_targets.iter().copied().find(|t| t.id == id))
            .or_else(|| visible_targets.first().copied())
    };

    if let Some(target) = selected
        && (needle.is_empty()
            || list_keywords_match
            || target_matches(target, &needle)
            || matches("mode tone override preview diff sync now revert reset customize reducer"))
        && let Some(card) = selected_target_detail_card(state, look, target, &needle, menu_layer)
    {
        out.push(section_heading(
            look,
            &format!("{} CONFIGURATION", target.name.to_ascii_uppercase()),
            first,
        ));
        out.push(card);
    }

    out
}

fn feedback_banner(look: &KylverLook, message: &str) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    row()
        .key("app-sync-feedback-banner")
        .w_full()
        .mb(12.0)
        .px(14.0)
        .py(10.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(kit.alpha(c.bg_accent, 0.14))
        .border(1.0, kit.alpha(c.bg_accent, 0.45))
        .child(
            text(message.to_owned())
                .font(row_desc_font(look))
                .color(c.text_accent)
                .grow(1.0)
                .wrap(),
        )
        .child(icon_button(
            look,
            "app-sync-feedback-dismiss".to_owned(),
            "Dismiss sync status message",
            IconName::Close,
            false,
            |s, _| s.dismiss_sync_feedback(),
        ))
}

fn top_controls_card(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();

    if matches("sync theme settings external apps master enable toggle") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "app-sync-enabled",
                "Sync theme & settings to external apps",
                "Mirror active Kylver theme colors, typography, opacity, and cursor settings to detected external apps.",
            ),
            state.sync_enabled,
            |s, on, _| s.set_sync_enabled(on),
        )));
    }

    if matches("auto sync theme setting changes automatic reconcile") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "app-sync-auto",
                "Auto-sync on theme & setting changes",
                "Automatically reconcile active targets whenever theme, input, wallpaper, or sync settings change.",
            )
            .indented()
            .disabled(!state.sync_enabled),
            state.sync_auto,
            |s, on, _| s.set_sync_auto(on),
        )));
    }

    if matches("global theme tone default darker lighter contrast swatch palette oklab") {
        let tone = state.sync_global_tone;
        let tone_strip = segmented_toggles(
            look,
            "app-sync-global-tone",
            vec![
                (
                    "Default",
                    tone == ThemeTone::Default,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_sync_global_tone(ThemeTone::Default);
                    }) as PickHandler,
                ),
                (
                    "Darker",
                    tone == ThemeTone::Darker,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_sync_global_tone(ThemeTone::Darker);
                    }) as PickHandler,
                ),
                (
                    "Lighter",
                    tone == ThemeTone::Lighter,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_sync_global_tone(ThemeTone::Lighter);
                    }) as PickHandler,
                ),
                (
                    "Contrast",
                    tone == ThemeTone::Contrast,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_sync_global_tone(ThemeTone::Contrast);
                    }) as PickHandler,
                ),
            ],
        );

        let swatch_strip = tone_swatch_strip(look, &state.theme_snapshot.tokens, tone);
        let controls = col()
            .gap(8.0)
            .items_end()
            .child(tone_strip)
            .child(swatch_strip);

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "app-sync-global-tone-row",
                "Global Theme Tone",
                "Perceptual OKLab luminance and WCAG contrast transform applied to synced app palettes.",
            ),
            controls,
        )));
    }

    if matches("sync all now preview all summary active not detected conflicts reload") {
        let (active_count, not_detected_count, conflict_count) =
            summarize_sync_targets(&state.sync_targets);

        let summary = format!(
            "{active_count} active \u{00B7} {not_detected_count} not detected \u{00B7} {conflict_count} conflicts"
        );

        let controls = row()
            .gap(8.0)
            .items_center()
            .child(action_button(
                look,
                "app-sync-run-all".to_owned(),
                "Sync All Now",
                Some(IconName::Refresh),
                true,
                !state.sync_enabled,
                |s, _| s.run_sync_now(None, false),
            ))
            .child(action_button(
                look,
                "app-sync-preview-all".to_owned(),
                "Preview All",
                Some(IconName::FileText),
                false,
                false,
                |s, _| s.preview_sync_target(None),
            ))
            .child(icon_button(
                look,
                "app-sync-reload-plugins".to_owned(),
                "Reload sync plugins from disk",
                IconName::Refresh,
                false,
                |s, _| s.reload_sync_plugins(),
            ));

        rows.push(Some(option_row(
            look,
            RowSpec::new("app-sync-actions-summary", "Synchronization", &summary),
            controls,
        )));
    }

    group_card(look, rows)
}

fn tone_swatch_strip(look: &KylverLook, tokens: &SemanticTokens, tone: ThemeTone) -> El {
    let swatches = tone_preview_swatches(tokens, tone);
    let specs: [(&str, &str, Rgba); 5] = [
        ("base", "Base", swatches[0]),
        ("raised", "Raised", swatches[1]),
        ("border", "Border", swatches[2]),
        ("text", "Text", swatches[3]),
        ("accent", "Accent", swatches[4]),
    ];

    let mut strip = row()
        .key("app-sync-tone-swatches")
        .px(10.0)
        .py(6.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(1.0, panel_border(look));

    for (slug, label, color) in specs {
        let chip = row()
            .key(format!("app-sync-swatch-{slug}"))
            .gap(5.0)
            .items_center()
            .child(
                el().size(14.0, 14.0)
                    .radius(look.round(4.0))
                    .fill(to_rune_color(color))
                    .border(1.0, control_border(look)),
            )
            .child(
                text(label.to_owned())
                    .font(small_medium_font(look))
                    .color(look.kit.c.text_muted),
            );
        strip = strip.child(chip);
    }

    strip
}

fn category_targets_card(
    state: &SettingsState,
    look: &KylverLook,
    targets: &[&SyncPluginDescriptor],
) -> Option<El> {
    let rows: Vec<Option<El>> = targets
        .iter()
        .map(|target| Some(sync_target_master_row(state, look, target)))
        .collect();
    group_card(look, rows)
}

fn sync_target_master_row(
    state: &SettingsState,
    look: &KylverLook,
    target: &SyncPluginDescriptor,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let is_selected = state.selected_sync_target.as_deref() == Some(target.id.as_str());
    let (source_label, source_tone) = match target.source {
        ManifestSource::Bundled => ("Bundled", BadgeTone::Muted),
        ManifestSource::User => ("Custom", BadgeTone::Accent),
    };
    let (status_label, status_tone) = status_badge(target.status);

    let mut header = row()
        .gap(6.0)
        .wrap()
        .items_center()
        .child(
            text(target.name.clone())
                .font(row_title_font(look))
                .color(if is_selected {
                    c.text_accent
                } else {
                    c.text_base
                }),
        )
        .child(badge_pill(look, source_label, source_tone))
        .child(badge_pill(look, status_label, status_tone));

    if target.detected {
        header = header.child(badge_pill(look, "Detected", BadgeTone::Accent));
    }
    if let Some(tone_ov) = target.tone_override {
        header = header.child(badge_pill(
            look,
            format!("Tone: {}", tone_label(tone_ov)),
            BadgeTone::Muted,
        ));
    }

    let desc_line = if target.description.trim().is_empty() {
        target.id.clone()
    } else {
        format!("{} \u{00B7} {}", target.description.trim(), target.id)
    };

    let select_id = target.id.clone();
    row()
        .key(format!("app-sync-target-row-{}", target.id))
        .role("button")
        .label(format!("Select {} sync target", target.name))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(13.0)
        .gap(look.space.md)
        .items_center()
        .fill(if is_selected {
            kit.alpha(c.bg_accent, 0.10)
        } else {
            Color::TRANSPARENT
        })
        .hover(kit.alpha(c.bg_accent, 0.08))
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .press_on_return()
        .on_press_tx(move |s: &mut SettingsState, _| s.select_sync_target(&select_id))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
                .child(header)
                .child(
                    text(desc_line)
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .wrap(),
                ),
        )
        .child(look.icon_el(
            IconName::ChevronRight,
            15.0,
            if is_selected {
                c.icon_accent
            } else {
                c.text_muted
            },
        ))
}

fn selected_target_detail_card(
    state: &SettingsState,
    look: &KylverLook,
    target: &SyncPluginDescriptor,
    needle: &str,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let c = &look.kit.c;
    let mut rows: Vec<Option<El>> = Vec::new();
    let has_conflict =
        target.status == SyncTargetState::Conflict || !target.conflict_paths.is_empty();

    if !target.conflict_paths.is_empty() {
        let conflict_list = target.conflict_paths.join("\n");
        let banner = col()
            .key(format!("app-sync-conflict-banner-{}", target.id))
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
                    .fill(c.warning.bg)
                    .border(1.0, c.warning.border)
                    .child(
                        row()
                            .gap(6.0)
                            .items_center()
                            .child(look.icon_el(IconName::Warning, 14.0, c.warning.fg))
                            .child(
                                text("Manual edits detected — sync paused to protect your changes")
                                    .font(row_title_font(look))
                                    .color(c.warning.fg),
                            ),
                    )
                    .child(
                        text(conflict_list)
                            .font(mono_font(look))
                            .color(c.warning.fg)
                            .wrap(),
                    ),
            );
        rows.push(Some(banner));
    }

    if let Some(err) = &target.last_error {
        let banner = col()
            .key(format!("app-sync-error-banner-{}", target.id))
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
                    .fill(c.danger.bg)
                    .border(1.0, c.danger.border)
                    .child(
                        row()
                            .gap(6.0)
                            .items_center()
                            .child(look.icon_el(IconName::Error, 14.0, c.danger.fg))
                            .child(
                                text("Last sync error")
                                    .font(row_title_font(look))
                                    .color(c.danger.fg),
                            ),
                    )
                    .child(
                        text(err.clone())
                            .font(mono_font(look))
                            .color(c.danger.fg)
                            .wrap(),
                    ),
            );
        rows.push(Some(banner));
    }

    // Mode segmented control (`Auto` | `Enabled` | `Disabled`)
    {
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
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                &format!("app-sync-target-mode-{}", target.id),
                "Activation mode",
                detect_note,
            ),
            mode_strip,
        )));
    }

    // Per-target Tone override (`Inherit` | `Default` | `Darker` | `Lighter` | `Contrast`)
    {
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
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                &format!("app-sync-target-tone-{}", target.id),
                "Theme tone override",
                &tone_desc,
            ),
            tone_strip,
        )));
    }

    // Action buttons row
    {
        let preview_id = target.id.clone();
        let sync_id = target.id.clone();
        let force_id = target.id.clone();
        let revert_id = target.id.clone();
        let reset_id = target.id.clone();
        let customize_id = target.id.clone();

        let mut action_strip = row()
            .w_full()
            .wrap()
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

        action_strip = action_strip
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
        rows.push(Some(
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
                .child(action_strip),
        ));
    }

    // Shared RuneShell settings_schema form
    if target.settings_schema.is_empty() {
        let customize_id = target.id.clone();
        rows.push(Some(option_row(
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
        )));
    } else {
        let target_matches_all = needle.is_empty()
            || target.name.to_ascii_lowercase().contains(needle)
            || target.id.to_ascii_lowercase().contains(needle)
            || SEARCH_KEYWORDS.contains(needle);
        let visible_fields: Vec<&SettingFieldSchema> = target
            .settings_schema
            .iter()
            .filter(|field| target_matches_all || field_matches_needle(field, needle))
            .collect();

        let schema_target = SchemaFormTarget::SyncTarget(target.id.clone());
        let editor_target = sync_editor_target(state, target);
        let schema_rows = build_schema_rows(
            state,
            look,
            &schema_target,
            &visible_fields,
            &|key| target.resolved_settings.get(key),
            editor_target,
            menu_layer,
        );
        rows.extend(schema_rows);
    }

    group_card(look, rows)
}

fn preview_diff_panel(state: &SettingsState, look: &KylverLook, report: &SyncPreviewReport) -> El {
    let c = &look.kit.c;

    let header = row()
        .w_full()
        .px(18.0)
        .py(12.0)
        .gap(10.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], panel_border(look))
        .child(look.icon_el(IconName::FileText, 16.0, c.icon_accent))
        .child(
            text("Dry-Run Diff Preview")
                .font(row_title_font(look))
                .color(c.text_base)
                .grow(1.0),
        )
        .child(badge_pill(
            look,
            format!("Global tone: {}", tone_label(report.global_tone)),
            BadgeTone::Accent,
        ))
        .child(action_button(
            look,
            "app-sync-preview-close".to_owned(),
            "Close",
            Some(IconName::Close),
            false,
            false,
            |s, _| s.close_sync_preview(),
        ));

    let mut body = col().w_full().min_w(0.0).px(18.0).py(14.0).gap(14.0);
    if report.targets.is_empty() {
        body = body.child(
            text("No active targets produced changes for this preview.")
                .font(row_desc_font(look))
                .color(c.text_muted),
        );
    } else {
        for target_preview in &report.targets {
            body = body.child(preview_target_block(look, target_preview));
        }
    }

    let viewport = col()
        .key("app-sync-preview-scroll")
        .w_full()
        .max_h(340.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_scroll_offset(state.sync_preview_bar.watch())
        .child(body);

    let scroller = bounded_scroll_with_bar::<SettingsState>(
        viewport,
        &state.sync_preview_bar,
        "app-sync-preview-scrollbar",
        "app-sync-preview-scroll",
        settings_bar_look(look, 3.0, 6.0),
    );

    col()
        .key("app-sync-preview-panel")
        .w_full()
        .min_w(0.0)
        .radius(look.round(10.0))
        .fill(card_surface(look))
        .border(1.0, look.kit.alpha(c.bg_accent, 0.45))
        .child(header)
        .child(scroller)
}

fn preview_target_block(look: &KylverLook, preview: &SyncTargetPreview) -> El {
    let c = &look.kit.c;
    let mut block = col()
        .key(format!("app-sync-preview-target-{}", preview.target_id))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(
                    text(preview.target_id.clone())
                        .font(row_title_font(look))
                        .color(c.text_base),
                )
                .child(badge_pill(
                    look,
                    format!("Tone: {}", tone_label(preview.effective_tone)),
                    BadgeTone::Muted,
                ))
                .child(badge_pill(
                    look,
                    if preview.active { "Active" } else { "Inactive" },
                    if preview.active {
                        BadgeTone::Success
                    } else {
                        BadgeTone::Muted
                    },
                )),
        );

    if let Some(err) = &preview.error {
        block = block.child(
            col()
                .w_full()
                .px(10.0)
                .py(8.0)
                .radius(look.round(6.0))
                .fill(c.danger.bg)
                .border(1.0, c.danger.border)
                .child(
                    text(err.clone())
                        .font(mono_font(look))
                        .color(c.danger.fg)
                        .wrap(),
                ),
        );
    }

    for (idx, file) in preview.files.iter().enumerate() {
        block = block.child(preview_file_diff_block(look, &preview.target_id, idx, file));
    }

    if !preview.gsettings.is_empty() {
        let mut gs_col = col()
            .w_full()
            .px(10.0)
            .py(8.0)
            .gap(4.0)
            .radius(look.round(6.0))
            .fill(look.fill.muted)
            .border(1.0, panel_border(look))
            .child(
                text("PLANNED GSETTINGS MUTATIONS")
                    .font(section_heading_font(look))
                    .color(c.text_muted),
            );
        for item in &preview.gsettings {
            gs_col = gs_col.child(
                text(item.clone())
                    .font(mono_font(look))
                    .color(c.text_base)
                    .wrap(),
            );
        }
        block = block.child(gs_col);
    }

    if !preview.reloads.is_empty() {
        let mut reload_col = col()
            .w_full()
            .px(10.0)
            .py(8.0)
            .gap(4.0)
            .radius(look.round(6.0))
            .fill(look.fill.muted)
            .border(1.0, panel_border(look))
            .child(
                text("PLANNED RELOAD HOOKS")
                    .font(section_heading_font(look))
                    .color(c.text_muted),
            );
        for item in &preview.reloads {
            reload_col = reload_col.child(
                text(item.clone())
                    .font(mono_font(look))
                    .color(c.text_accent)
                    .wrap(),
            );
        }
        block = block.child(reload_col);
    }

    if preview.files.is_empty()
        && preview.gsettings.is_empty()
        && preview.reloads.is_empty()
        && preview.error.is_none()
    {
        block = block.child(
            text("No file, GSettings, or reload operations planned.")
                .font(row_desc_font(look))
                .color(c.text_muted),
        );
    }

    block
}

fn preview_file_diff_block(
    look: &KylverLook,
    target_id: &str,
    idx: usize,
    file: &SyncFileDiff,
) -> El {
    let c = &look.kit.c;
    let mut header = row()
        .w_full()
        .gap(6.0)
        .wrap()
        .items_center()
        .child(
            text(file.path.clone())
                .font(mono_font(look))
                .color(c.text_base)
                .grow(1.0)
                .wrap(),
        )
        .child(badge_pill(look, file.op_kind.clone(), BadgeTone::Muted));

    if file.conflict {
        header = header.child(badge_pill(look, "Conflict", BadgeTone::Danger));
    } else if file.changed {
        header = header.child(badge_pill(look, "Changed", BadgeTone::Accent));
    } else {
        header = header.child(badge_pill(look, "Unchanged", BadgeTone::Muted));
    }

    let mut box_col = col()
        .key(format!("app-sync-diff-{target_id}-{idx}"))
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(8.0)
        .gap(6.0)
        .radius(look.round(6.0))
        .fill(look.fill.muted)
        .border(
            1.0,
            if file.conflict {
                c.warning.border
            } else {
                panel_border(look)
            },
        )
        .child(header);

    if !file.unified_diff.is_empty() {
        let mut diff_lines = col().w_full().min_w(0.0).gap(2.0);
        for line in file.unified_diff.lines().take(120) {
            let color = if line.starts_with("+++") || line.starts_with("---") {
                c.text_muted
            } else if line.starts_with('+') {
                c.success.fg
            } else if line.starts_with('-') {
                c.danger.fg
            } else if line.starts_with("@@") {
                c.text_accent
            } else {
                c.text_muted
            };
            diff_lines = diff_lines.child(
                text(line.to_owned())
                    .font(mono_font(look))
                    .color(color)
                    .wrap(),
            );
        }
        box_col = box_col.child(diff_lines);
    }

    box_col
}
