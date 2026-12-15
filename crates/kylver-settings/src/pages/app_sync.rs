//! Page: App Sync — external theme & settings synchronization via sandboxed Luau reducers,
//! Strata-style global & per-target [`ThemeTone`] transforms with live 5-swatch preview,
//! category-grouped targets, dry-run unified diff preview, conflict/revert actions, and shared
//! RuneShell `[[settings_schema]]` controls.

use std::rc::Rc;

use kylver_kit::{IconName, KylverLook, to_rune_color};
use kylver_luau::{ManifestSource, SyncCategory};
use kylver_protocol::ipc::SyncTargetState;
use kylver_services::{EditorTarget, SyncPluginDescriptor};
use kylver_tokens::{Rgba, SemanticTokens, ThemeTone};
use rune::{Color, Cursor, El, Tx, col, el, row, text};

use crate::controls::{
    BadgeTone, PickHandler, RowSpec, action_button, badge_pill, control_border, group_card,
    icon_button, option_row, panel_border, row_desc_font, row_title_font, section_heading,
    segmented_toggles, small_medium_font, switch_row,
};
use crate::schema_form::schema_matches_search;
use crate::state::{SettingsState, is_safe_sync_target_id};

mod detail;
mod preview;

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
    needle.is_empty()
        || [&target.id, &target.name, &target.description]
            .into_iter()
            .any(|value| value.to_ascii_lowercase().contains(needle))
        || category_matches(target.category, needle)
        || schema_matches_search(&target.settings_schema, needle)
}

fn category_matches(category: SyncCategory, needle: &str) -> bool {
    category_title(category)
        .to_ascii_lowercase()
        .contains(needle)
        || category.as_str().contains(needle)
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

    let mut sections = Sections {
        look,
        items: Vec::new(),
        first: true,
    };

    sections.push_overview(state, &matches);

    let list_keywords_match = matches(
        "targets apps toolkits terminals editors cli browsers desktop bundled custom synced conflict error disabled",
    );
    let visible_targets = visible_targets(state, &needle, list_keywords_match);
    if visible_targets.is_empty() && list_keywords_match {
        if let Some(empty) = empty_targets_card(look) {
            sections.push("SYNC TARGETS", empty);
        }
    } else {
        sections.push_categories(state, &visible_targets);
    }

    let selected = selected_target(state, &visible_targets)
        .filter(|target| detail_matches(target, &needle, list_keywords_match));
    if let Some(target) = selected
        && let Some(card) = detail::card(state, target, &needle, menu_layer)
    {
        sections.push(
            &format!("{} CONFIGURATION", target.name.to_ascii_uppercase()),
            card,
        );
    }

    sections.items
}

fn detail_matches(target: &SyncPluginDescriptor, needle: &str, list_keywords_match: bool) -> bool {
    needle.is_empty()
        || list_keywords_match
        || target_matches(target, needle)
        || "mode tone override preview diff sync now revert reset customize reducer"
            .contains(needle)
}

struct Sections<'a> {
    look: &'a KylverLook,
    items: Vec<El>,
    first: bool,
}

impl Sections<'_> {
    fn push_overview(&mut self, state: &SettingsState, matches: &impl Fn(&str) -> bool) {
        if let Some(feedback) = &state.sync_feedback {
            self.items.push(feedback_banner(self.look, feedback));
        }
        if let Some(card) = top_controls_card(state, self.look, matches) {
            self.push("EXTERNAL THEME SYNC", card);
        }
        if state.sync_preview_modal_open
            && let Some(report) = &state.sync_preview
        {
            self.push("PREVIEW DIFF", preview::panel(state, self.look, report));
        }
    }

    fn push(&mut self, title: &str, card: El) {
        self.items
            .push(section_heading(self.look, title, self.first));
        self.first = false;
        self.items.push(card);
    }

    fn push_categories(&mut self, state: &SettingsState, targets: &[&SyncPluginDescriptor]) {
        for category in CATEGORY_ORDER {
            let group: Vec<_> = targets
                .iter()
                .copied()
                .filter(|t| t.category == category)
                .collect();
            if group.is_empty() {
                continue;
            }
            if let Some(card) = category_targets_card(state, self.look, &group) {
                self.push(&category_title(category).to_ascii_uppercase(), card);
            }
        }
    }
}

fn visible_targets<'a>(
    state: &'a SettingsState,
    needle: &str,
    list_keywords_match: bool,
) -> Vec<&'a SyncPluginDescriptor> {
    if list_keywords_match {
        state.sync_targets.iter().collect()
    } else {
        state
            .sync_targets
            .iter()
            .filter(|t| target_matches(t, needle))
            .collect()
    }
}

fn empty_targets_card(look: &KylverLook) -> Option<El> {
    group_card(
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
        )
}

// An empty query includes every target in discovery order. Otherwise only a
// visible target can have a detail card, including the first-target fallback.
fn selected_target<'a>(
    state: &SettingsState,
    visible_targets: &[&'a SyncPluginDescriptor],
) -> Option<&'a SyncPluginDescriptor> {
    state
        .selected_sync_target
        .as_deref()
        .and_then(|id| visible_targets.iter().copied().find(|t| t.id == id))
        .or_else(|| visible_targets.first().copied())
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
        rows.push(Some(global_tone_row(state, look)));
    }

    if matches("sync all now preview all summary active not detected conflicts reload") {
        rows.push(Some(sync_summary_row(state, look)));
    }

    group_card(look, rows)
}

fn global_tone_row(state: &SettingsState, look: &KylverLook) -> El {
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

    option_row(
        look,
        RowSpec::new(
            "app-sync-global-tone-row",
            "Global Theme Tone",
            "Perceptual OKLab luminance and WCAG contrast transform applied to synced app palettes.",
        ),
        controls,
    )
}

fn sync_summary_row(state: &SettingsState, look: &KylverLook) -> El {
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

    option_row(
        look,
        RowSpec::new("app-sync-actions-summary", "Synchronization", &summary),
        controls,
    )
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

fn target_header(look: &KylverLook, target: &SyncPluginDescriptor, is_selected: bool) -> El {
    let c = &look.kit.c;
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

    header
}

fn sync_target_master_row(
    state: &SettingsState,
    look: &KylverLook,
    target: &SyncPluginDescriptor,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let is_selected = state.selected_sync_target.as_deref() == Some(target.id.as_str());
    let header = target_header(look, target, is_selected);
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
