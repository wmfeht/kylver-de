// SPDX-License-Identifier: MIT

//! Page: App Sync — external theme & settings synchronization via sandboxed Luau reducers,
//! Strata-style global & per-target [`ThemeTone`] transforms with live 5-swatch preview,
//! category-grouped targets, dry-run unified diff preview, conflict/revert actions, and shared
//! RuneShell `[[settings_schema]]` controls.

use kylver_kit::{IconName, KylverLook, to_rune_color};
use kylver_luau::{ManifestSource, SyncCategory};
use kylver_protocol::ipc::SyncTargetState;
use kylver_services::{EditorTarget, SyncPluginDescriptor};
use kylver_tokens::{Rgba, SemanticTokens, ThemeTone};
use rune::{El, col, el, row, text};

use super::plugin_drawer::{PluginRow, expanded_id};
use super::tone::{tone_label, tone_selector};
use crate::controls::{
    BadgeTone, RowSpec, action_button, badge_pill, control_border, group_card, icon_button,
    option_row, panel_border, row_desc_font, row_title_font, section_heading, small_medium_font,
    switch_row,
};
use crate::schema_form::{SchemaFormTarget, schema_matches_query};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, ParentDependency, SearchResult, on_off};
use crate::state::{SettingsPage, SettingsState, is_safe_sync_target_id};

mod detail;
mod preview;

/// Searchable keywords for global settings search across the App Sync page.
pub const SEARCH_KEYWORDS: &str = "app sync external theme tone darker lighter contrast default auto sync preview diff revert overwrite conflict reducer luau toolkits terminals editors cli browsers desktop gsettings gtk qt kitty ghostty alacritty foot neovim zed vscode btop tmux";

const SYNC_ENABLED_META: SearchMeta = SearchMeta::new(
    "app-sync-enabled",
    "Sync theme & settings to external apps",
    "Mirror active Kylver theme colors, typography, opacity, and cursor settings to detected external apps.",
    "sync theme settings external apps master enable toggle app sync",
);
const SYNC_AUTO_META: SearchMeta = SearchMeta::new(
    "app-sync-auto",
    "Auto-sync on theme & setting changes",
    "Automatically reconcile active targets whenever theme, input, wallpaper, or sync settings change.",
    "auto sync theme setting changes automatic reconcile",
);
const GLOBAL_TONE_META: SearchMeta = SearchMeta::new(
    "app-sync-global-tone-row",
    "Global Theme Tone",
    "Perceptual OKLab luminance and WCAG contrast transform applied to synced app palettes.",
    "global theme tone default darker lighter contrast swatch palette oklab",
);
const SYNC_SUMMARY_META: SearchMeta = SearchMeta::new(
    "app-sync-actions-summary",
    "Synchronization",
    "Summary of active, not detected, and conflicting sync targets.",
    "sync all now preview all summary active not detected conflicts reload diff revert overwrite conflict reducer luau",
);
const TARGETS_LIST_META: SearchMeta = SearchMeta::new(
    "app-sync-targets-list",
    "Sync Targets",
    "Toolkits, terminals, editors, CLI, browsers, and desktop integrations.",
    "targets apps toolkits terminals editors cli browsers desktop bundled custom synced conflict error disabled",
);

const OVERVIEW_METAS: &[SearchMeta] = &[
    SYNC_ENABLED_META,
    SYNC_AUTO_META,
    GLOBAL_TONE_META,
    SYNC_SUMMARY_META,
];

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
    matches_query(state, &SearchQuery::parse(needle))
}

#[must_use]
pub fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    if SYNC_ENABLED_META.matches(query) {
        hits.push(SearchResult::from_spec(HitSpec {
            id: SYNC_ENABLED_META.id.to_owned(),
            page: SettingsPage::AppSync,
            destination: "App Sync".into(),
            title: SYNC_ENABLED_META.label.to_owned(),
            current_value: on_off(state.sync_enabled).to_owned(),
            scroll_key: "settings-row-app-sync-enabled".to_owned(),
            focus_key: "settings-switch-app-sync-enabled".to_owned(),
        }));
    }
    if SYNC_AUTO_META.matches(query) {
        hits.push(
            SearchResult::from_spec(HitSpec {
                id: SYNC_AUTO_META.id.to_owned(),
                page: SettingsPage::AppSync,
                destination: "App Sync".into(),
                title: SYNC_AUTO_META.label.to_owned(),
                current_value: on_off(state.sync_auto).to_owned(),
                scroll_key: "settings-row-app-sync-auto".to_owned(),
                focus_key: "settings-switch-app-sync-auto".to_owned(),
            })
            .with_parent(ParentDependency {
                label: SYNC_ENABLED_META.label,
                satisfied: state.sync_enabled,
                state_label: on_off(state.sync_enabled).into(),
                reason: "Turn on external app sync to enable automatic syncing.".into(),
                scroll_key: "settings-row-app-sync-enabled".to_owned(),
                focus_key: "settings-switch-app-sync-enabled".to_owned(),
            }),
        );
    }
    hits
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if query.is_empty() {
        return true;
    }
    if OVERVIEW_METAS.iter().any(|meta| meta.matches(query)) {
        return true;
    }
    if TARGETS_LIST_META.matches(query) {
        return true;
    }
    state
        .sync_targets
        .iter()
        .any(|target| target_matches(target, query))
}

fn target_matches(target: &SyncPluginDescriptor, query: &SearchQuery) -> bool {
    query.matches_fields(&[
        &target.id,
        &target.name,
        &target.description,
        category_title(target.category),
        target.category.as_str(),
    ]) || schema_matches_query(&target.settings_schema, query)
}

fn category_matches(category: SyncCategory, query: &SearchQuery) -> bool {
    query.matches_fields(&[category_title(category), category.as_str()])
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

#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);

    let mut sections = Sections {
        look,
        items: Vec::new(),
        first: true,
    };

    sections.push_overview(state, &query);

    let list_keywords_match = TARGETS_LIST_META.matches(&query);
    let visible_targets = visible_targets(state, &query, list_keywords_match);
    if visible_targets.is_empty() && list_keywords_match {
        if let Some(empty) = empty_targets_card(look) {
            sections.push("SYNC TARGETS", empty);
        }
    } else {
        let empty_query = SearchQuery::default();
        let filter = if list_keywords_match {
            &empty_query
        } else {
            &query
        };
        sections.push_categories(state, &visible_targets, |target| {
            detail::card(state, target, filter, menu_layer)
        });
    }

    sections.items
}

struct Sections<'a> {
    look: &'a KylverLook,
    items: Vec<El>,
    first: bool,
}

impl Sections<'_> {
    fn push_overview(&mut self, state: &SettingsState, query: &SearchQuery) {
        if let Some(feedback) = &state.sync_feedback {
            self.items.push(feedback_banner(self.look, feedback));
        }
        if let Some(card) = top_controls_card(state, self.look, query) {
            self.push("EXTERNAL THEME SYNC", card);
        }
        if state.sync_preview_modal_open
            && let Some(report) = &state.sync_preview
        {
            self.push("PREVIEW DIFF", preview::panel(state, self.look, report));
        }
    }

    fn push(&mut self, title: &str, card: El) {
        self.items.push(
            section_heading(self.look, title, self.first).key(format!("app-sync-heading-{title}")),
        );
        self.first = false;
        let card = if card.key_ref().is_some() {
            card
        } else {
            card.key(format!("app-sync-card-{title}"))
        };
        self.items.push(card);
    }

    fn push_categories(
        &mut self,
        state: &SettingsState,
        targets: &[&SyncPluginDescriptor],
        mut settings: impl FnMut(&SyncPluginDescriptor) -> Option<El>,
    ) {
        let expanded = expanded_id(
            targets.iter().map(|target| target.id.as_str()),
            state.selected_sync_target.as_deref(),
            &state.search_query,
            state.collapsed_sync_search,
        );
        for category in CATEGORY_ORDER {
            let rows = targets
                .iter()
                .copied()
                .filter(|target| target.category == category)
                .map(|target| {
                    let flags = TargetRowFlags {
                        sync_enabled: state.sync_enabled,
                        open: expanded == Some(target.id.as_str()),
                    };
                    Some(sync_target_row(self.look, target, flags, || {
                        settings(target)
                    }))
                })
                .collect();
            if let Some(card) = group_card(self.look, rows) {
                self.push(&category_title(category).to_ascii_uppercase(), card);
            }
        }
    }
}

fn visible_targets<'a>(
    state: &'a SettingsState,
    query: &SearchQuery,
    list_keywords_match: bool,
) -> Vec<&'a SyncPluginDescriptor> {
    if list_keywords_match {
        state.sync_targets.iter().collect()
    } else {
        state
            .sync_targets
            .iter()
            .filter(|t| target_matches(t, query))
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

fn top_controls_card(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let mut rows = Vec::new();

    if SYNC_ENABLED_META.matches(query) || SYNC_AUTO_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            SYNC_ENABLED_META.row_spec(),
            state.sync_enabled,
            |s, on, _| s.set_sync_enabled(on),
        )));
    }

    if SYNC_AUTO_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            SYNC_AUTO_META
                .row_spec()
                .indented()
                .disabled(!state.sync_enabled),
            state.sync_auto,
            |s, on, _| s.set_sync_auto(on),
        )));
    }

    if GLOBAL_TONE_META.matches(query) {
        rows.push(Some(global_tone_row(state, look)));
    }

    if SYNC_SUMMARY_META.matches(query) {
        rows.push(Some(sync_summary_row(state, look)));
    }

    group_card(look, rows)
}

fn global_tone_row(state: &SettingsState, look: &KylverLook) -> El {
    let tone = state.sync_global_tone;
    let tone_strip = tone_selector(
        look,
        "app-sync-global-tone",
        tone,
        SettingsState::set_sync_global_tone,
    );

    let swatch_strip = tone_swatch_strip(look, &state.theme_snapshot.tokens, tone);
    let controls = col()
        .gap(8.0)
        .min_w(0.0)
        .max_w_full()
        .items_end()
        .child(tone_strip)
        .child(swatch_strip);

    option_row(look, GLOBAL_TONE_META.row_spec(), controls)
}

fn sync_summary_row(state: &SettingsState, look: &KylverLook) -> El {
    let (active_count, not_detected_count, conflict_count) =
        summarize_sync_targets(&state.sync_targets);

    let summary = if state.sync_enabled {
        format!(
            "{active_count} active \u{00B7} {not_detected_count} not detected \u{00B7} {conflict_count} conflicts"
        )
    } else {
        format!(
            "Global sync paused \u{00B7} {active_count} active \u{00B7} {not_detected_count} not detected \u{00B7} {conflict_count} conflicts"
        )
    };

    let mut controls = row()
        .gaps(6.0, 8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center();

    if !state.sync_enabled {
        controls = controls.child(
            badge_pill(look, "Paused", BadgeTone::Warning).key("app-sync-global-paused-badge"),
        );
    }

    let controls = controls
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
        RowSpec {
            description: &summary,
            ..SYNC_SUMMARY_META.row_spec()
        },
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
        .gaps(6.0, 10.0)
        .flex_wrap()
        .max_w_full()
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

#[derive(Clone, Copy)]
struct TargetRowFlags {
    sync_enabled: bool,
    open: bool,
}

fn target_header(look: &KylverLook, target: &SyncPluginDescriptor, flags: TargetRowFlags) -> El {
    let c = &look.kit.c;
    let (source_label, source_tone) = match target.source {
        ManifestSource::Bundled => ("Bundled", BadgeTone::Muted),
        ManifestSource::User => ("Custom", BadgeTone::Accent),
    };
    let (status_label, status_tone) = status_badge(target.status);

    let mut header = row()
        .gap(6.0)
        .flex_wrap()
        .items_center()
        .child(
            text(target.name.clone())
                .truncate()
                .font(row_title_font(look))
                .color(if flags.open {
                    c.text_accent
                } else {
                    c.text_base
                }),
        )
        .child(badge_pill(look, source_label, source_tone))
        .child(badge_pill(look, status_label, status_tone));

    if !flags.sync_enabled {
        header = header.child(badge_pill(look, "Sync paused", BadgeTone::Warning));
    }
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

fn sync_target_row(
    look: &KylverLook,
    target: &SyncPluginDescriptor,
    flags: TargetRowFlags,
    settings: impl FnOnce() -> Option<El>,
) -> El {
    let (trigger, drawer) = PluginRow {
        target: SchemaFormTarget::SyncTarget(target.id.clone()),
        name: &target.name,
        description: &target.description,
        expanded: flags.open,
    }
    .parts(look, target_header(look, target, flags), settings);
    PluginRow::container(look, flags.open)
        .key(format!("app-sync-target-{}", target.id))
        .child(trigger.w_full())
        .children(drawer)
}
