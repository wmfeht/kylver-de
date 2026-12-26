// SPDX-License-Identifier: MIT

//! CPU-side Rune overview filter bar and empty-state HUD pill compiler helpers.
//!
//! Builds declarative Rune [`El`] trees styled from [`kylver_kit::KylverLook`] tokens and
//! computes deterministic 64-bit FNV-1a cache keys with 16px width quantization. Compilation
//! executes on the shared [`rune::Runtime`] owned by [`crate::SsdEngine`] so overview
//! window labels, the live filter bar, and the empty-state prompt share a single CPU-rasterized
//! [`rune::text::Atlas`] with zero duplicate texture atlases.

use kylver_core::Rect;
use kylver_kit::KylverLook;
use kylver_kit::icons::IconName;
use rune::render::Instance;
use rune::{El, TextStyle, col, el, row, text};

use crate::label::panel_translucent;

/// Logical height of the in-compositor overview live-filter pill in pixels.
pub const OVERVIEW_FILTER_BAR_HEIGHT: u32 = 40;
pub const OVERVIEW_FILTER_BAR_ACTION_HEIGHT: u32 = 64;
/// Minimum quantized logical width of the overview live-filter pill in pixels.
pub const OVERVIEW_FILTER_BAR_MIN_WIDTH: u32 = 320;
/// Maximum quantized logical width of the overview live-filter pill in pixels.
pub const OVERVIEW_FILTER_BAR_MAX_WIDTH: u32 = 560;
pub const OVERVIEW_STASH_FILTER_KEY: &str = "overview-stash-filter";

/// Logical height of the centered overview empty-state HUD pill in pixels.
pub const OVERVIEW_EMPTY_STATE_HEIGHT: u32 = 64;
/// Minimum quantized logical width of the centered overview empty-state HUD pill in pixels.
pub const OVERVIEW_EMPTY_STATE_MIN_WIDTH: u32 = 280;
/// Maximum quantized logical width of the centered overview empty-state HUD pill in pixels.
pub const OVERVIEW_EMPTY_STATE_MAX_WIDTH: u32 = 460;

/// Width quantization bucket step in logical pixels for overview HUD pills.
pub const OVERVIEW_HUD_WIDTH_BUCKET_PX: u32 = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverviewSelectedAction {
    Launch(String),
    Switch(String),
    Restore {
        target: String,
        destination: Option<String>,
    },
}

/// Declarative specification of the in-compositor overview live-filter HUD pill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewFilterBarSpec {
    /// Current user-typed snippet filter query string.
    pub query: String,
    /// Number of windows matching [`Self::query`].
    pub matched_count: usize,
    /// Total number of open windows before filtering.
    pub total_count: usize,
    /// Number of ghost launcher app cards currently active when no strong window matches (`0`
    /// when normal windows are shown).
    pub ghost_count: usize,
    pub stash_count: usize,
    pub stash_only: bool,
    pub stash_hovered: bool,
    pub selected_action: Option<OverviewSelectedAction>,
    /// Active 1-based workspace number being filtered.
    pub workspace: u32,
    /// Available logical width in pixels (clamped to
    /// [`OVERVIEW_FILTER_BAR_MIN_WIDTH`]..=[`OVERVIEW_FILTER_BAR_MAX_WIDTH`] and quantized to
    /// 16px buckets).
    pub max_width: u32,
}

impl Default for OverviewFilterBarSpec {
    fn default() -> Self {
        Self {
            query: String::new(),
            matched_count: 0,
            total_count: 0,
            ghost_count: 0,
            stash_count: 0,
            stash_only: false,
            stash_hovered: false,
            selected_action: None,
            workspace: 1,
            max_width: OVERVIEW_FILTER_BAR_MAX_WIDTH,
        }
    }
}

/// Declarative specification of the centered overview empty-state HUD pill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewEmptyStateSpec {
    /// Active filter query string.
    ///
    /// An empty string renders `"Workspace N — Empty"`; a non-empty string renders
    /// `"No windows or apps matching \"<query>\""` with a `"Press Esc to clear filter"` subtitle.
    pub query: String,
    pub stash_only: bool,
    /// Active 1-based workspace number shown when the workspace has no windows.
    pub workspace: u32,
    /// Available logical width in pixels (clamped to
    /// [`OVERVIEW_EMPTY_STATE_MIN_WIDTH`]..=[`OVERVIEW_EMPTY_STATE_MAX_WIDTH`] and quantized to
    /// 16px buckets).
    pub max_width: u32,
}

impl Default for OverviewEmptyStateSpec {
    fn default() -> Self {
        Self {
            query: String::new(),
            stash_only: false,
            workspace: 1,
            max_width: OVERVIEW_EMPTY_STATE_MAX_WIDTH,
        }
    }
}

/// Compiled Rune GPU instance payload for an overview HUD pill (filter bar or empty-state prompt).
#[derive(Debug, Clone)]
pub struct CompiledOverviewHud {
    /// Quantized logical pill width in pixels.
    pub width: u32,
    /// Effective logical pill height in pixels.
    pub height: u32,
    /// Deterministic 64-bit content hash for skipping redundant GPU redraws.
    pub cache_key: u64,
    /// Direct 128-byte Rune GPU instances referencing the engine's shared glyph
    /// [`rune::text::Atlas`].
    pub instances: Vec<Instance>,
    pub stash_button_rect: Option<Rect>,
    pub retry_button_rect: Option<Rect>,
    pub edit_search_button_rect: Option<Rect>,
}

/// Quantizes `max_width` into `[OVERVIEW_FILTER_BAR_MIN_WIDTH, OVERVIEW_FILTER_BAR_MAX_WIDTH]`
/// using [`OVERVIEW_HUD_WIDTH_BUCKET_PX`] steps without exceeding `max_width` when
/// `max_width >= OVERVIEW_FILTER_BAR_MIN_WIDTH`.
#[must_use]
pub const fn quantize_filter_bar_width(max_width: u32) -> u32 {
    quantize_width_in_range(
        max_width,
        OVERVIEW_FILTER_BAR_MIN_WIDTH..=OVERVIEW_FILTER_BAR_MAX_WIDTH,
    )
}

/// Quantizes `max_width` into `[OVERVIEW_EMPTY_STATE_MIN_WIDTH, OVERVIEW_EMPTY_STATE_MAX_WIDTH]`
/// using [`OVERVIEW_HUD_WIDTH_BUCKET_PX`] steps without exceeding `max_width` when
/// `max_width >= OVERVIEW_EMPTY_STATE_MIN_WIDTH`.
#[must_use]
pub const fn quantize_empty_state_width(max_width: u32) -> u32 {
    quantize_width_in_range(
        max_width,
        OVERVIEW_EMPTY_STATE_MIN_WIDTH..=OVERVIEW_EMPTY_STATE_MAX_WIDTH,
    )
}

pub(crate) const fn quantize_width_in_range(
    max_width: u32,
    bounds: std::ops::RangeInclusive<u32>,
) -> u32 {
    let min_width = *bounds.start();
    let max_bound = *bounds.end();
    let clamped = if max_width < min_width {
        min_width
    } else if max_width > max_bound {
        max_bound
    } else {
        max_width
    };
    let bucket_offset =
        ((clamped - min_width) / OVERVIEW_HUD_WIDTH_BUCKET_PX) * OVERVIEW_HUD_WIDTH_BUCKET_PX;
    min_width + bucket_offset
}

#[must_use]
pub const fn filter_bar_height(spec: &OverviewFilterBarSpec) -> u32 {
    if spec.selected_action.is_some() {
        OVERVIEW_FILTER_BAR_ACTION_HEIGHT
    } else {
        OVERVIEW_FILTER_BAR_HEIGHT
    }
}

#[must_use]
pub fn filter_bar_match_count_label(spec: &OverviewFilterBarSpec) -> String {
    spec.match_count().label()
}

fn format_action_label(verb: &str, fallback: &str, raw_name: &str) -> String {
    let name = raw_name.trim();
    let target = if name.is_empty() { fallback } else { name };
    format!("{verb} {target}")
}

#[must_use]
pub fn filter_bar_action_label(spec: &OverviewFilterBarSpec) -> Option<String> {
    match spec.selected_action.as_ref()? {
        OverviewSelectedAction::Launch(name) => Some(format_action_label("Launch", "app", name)),
        OverviewSelectedAction::Switch(name) => {
            Some(format_action_label("Switch to", "window", name))
        }
        OverviewSelectedAction::Restore {
            target,
            destination,
        } => {
            let base = format_action_label("Restore", "window", target);
            match destination
                .as_deref()
                .map(str::trim)
                .filter(|dest| !dest.is_empty())
            {
                Some(dest) => Some(format!("{base} to {dest}")),
                None => Some(base),
            }
        }
    }
}

/// Computes the deterministic 64-bit FNV-1a cache key for an [`OverviewFilterBarSpec`] at
/// `theme_revision`, using its 16px-quantized width bucket.
#[must_use]
pub fn overview_filter_bar_cache_key(spec: &OverviewFilterBarSpec, theme_revision: u64) -> u64 {
    let width = quantize_filter_bar_width(spec.max_width);
    let height = filter_bar_height(spec);
    let mut hasher = Fnv1a::new(b"kylver:overview-filter-bar:v2");
    spec.hash_content(&mut hasher);
    hasher.mix_u32(width);
    hasher.mix_u32(height);
    hasher.mix_u64(theme_revision);
    hasher.finish()
}

impl OverviewFilterBarSpec {
    fn hash_content(&self, hasher: &mut Fnv1a) {
        hasher.mix_str(&self.query);
        hasher.mix_u64(self.matched_count as u64);
        hasher.mix_u64(self.total_count as u64);
        hasher.mix_u64(self.ghost_count as u64);
        hasher.mix_u64(self.stash_count as u64);
        hasher.mix_u32(u32::from(self.stash_only) | (u32::from(self.stash_hovered) << 1));
        match &self.selected_action {
            None => hasher.mix_u64(0),
            Some(OverviewSelectedAction::Launch(name)) => {
                hasher.mix_u64(1);
                hasher.mix_str(name);
            }
            Some(OverviewSelectedAction::Switch(name)) => {
                hasher.mix_u64(2);
                hasher.mix_str(name);
            }
            Some(OverviewSelectedAction::Restore {
                target,
                destination,
            }) => {
                hasher.mix_u64(3);
                hasher.mix_str(target);
                match destination {
                    Some(dest) => {
                        hasher.mix_u64(1);
                        hasher.mix_str(dest);
                    }
                    None => hasher.mix_u64(0),
                }
            }
        }
        hasher.mix_u32(self.workspace);
    }

    fn match_count(&self) -> MatchCount {
        if self.ghost_count > 0 && self.matched_count > 0 {
            MatchCount::Mixed {
                apps: self.ghost_count,
                windows: self.matched_count,
                launch_selected: matches!(
                    self.selected_action,
                    Some(OverviewSelectedAction::Launch(_))
                ),
            }
        } else if self.ghost_count > 0 {
            MatchCount::Launch(self.ghost_count)
        } else {
            MatchCount::Windows {
                matched: self.matched_count,
                total: self.total_count,
            }
        }
    }
}

/// Computes the deterministic 64-bit FNV-1a cache key for an [`OverviewEmptyStateSpec`] at
/// `theme_revision`, using its 16px-quantized width bucket.
#[must_use]
pub fn overview_empty_state_cache_key(spec: &OverviewEmptyStateSpec, theme_revision: u64) -> u64 {
    let width = quantize_empty_state_width(spec.max_width);
    let mut hasher = Fnv1a::new(b"kylver:overview-empty-state:v1");
    hasher.mix_str(&spec.query);
    hasher.mix_u32(u32::from(spec.stash_only));
    hasher.mix_u32(spec.workspace);
    hasher.mix_u32(width);
    hasher.mix_u32(OVERVIEW_EMPTY_STATE_HEIGHT);
    hasher.mix_u64(theme_revision);
    hasher.finish()
}

/// Builds the Rune [`El`] tree for the overview live-filter bar pill.
pub(crate) fn build_filter_bar_el(
    look: &KylverLook,
    spec: &OverviewFilterBarSpec,
    height: u32,
) -> El {
    let pill_h = height as f32;
    let pill_radius = look.round(11.0).min(pill_h * 0.5);
    let bg_fill = look.transparency.panel_fill(look.bg_elevated);
    let border_color = if !spec.query.is_empty() || spec.stash_only {
        look.border_accent
    } else {
        look.border_subtle
    };
    let main_row = build_filter_bar_main_row(look, spec);

    let Some(action_row) = build_selected_action_row(look, spec) else {
        return row()
            .w_full()
            .h_full()
            .px(12.0)
            .items_center()
            .radius(pill_radius)
            .fill(bg_fill)
            .border(1.5, border_color)
            .child(main_row);
    };

    col()
        .w_full()
        .h_full()
        .px(12.0)
        .py(6.0)
        .gap(4.0)
        .justify_center()
        .radius(pill_radius)
        .fill(bg_fill)
        .border(1.5, border_color)
        .child(main_row)
        .child(action_row)
}

fn build_filter_bar_main_row(look: &KylverLook, spec: &OverviewFilterBarSpec) -> El {
    let query_area = build_query_area(look, spec);
    let stash_chip = build_stash_filter_chip(look, spec);
    let count_badge = build_match_count_badge(look, spec.match_count());

    row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .items_center()
        .child(look.icon_el(IconName::Search, 15.0, look.text_accent))
        .child(query_area)
        .child(stash_chip)
        .child(count_badge)
}

fn selected_action_colors(
    look: &KylverLook,
    action: &OverviewSelectedAction,
) -> (rune::Color, rune::Color, rune::Color) {
    let kit = &look.kit;
    if matches!(action, OverviewSelectedAction::Launch(_)) {
        (
            kit.alpha(look.accent, 0.18),
            kit.alpha(look.border_accent, 0.45),
            look.text_accent,
        )
    } else {
        (
            panel_translucent(look.bg_raised, 0.85),
            look.border_subtle.alpha(0.75),
            look.text_strong,
        )
    }
}

fn build_selected_action_row(look: &KylverLook, spec: &OverviewFilterBarSpec) -> Option<El> {
    let action = spec.selected_action.as_ref()?;
    let label = filter_bar_action_label(spec)?;
    let (fill, border, fg) = selected_action_colors(look, action);
    let action_chip = row()
        .h(20.0)
        .px(8.0)
        .min_w(0.0)
        .shrink()
        .center()
        .radius(look.round(5.0))
        .fill(fill)
        .border(1.0, border)
        .a11y_hidden()
        .child(
            text(label)
                .font(
                    TextStyle {
                        size: 11.0,
                        weight: 600.0,
                        ..look.kit.ty.small_medium
                    }
                    .lh(14.0),
                )
                .color(fg)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );
    Some(
        row()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .items_center()
            .justify_between()
            .child(
                text("Enter")
                    .font(
                        TextStyle {
                            size: 10.5,
                            weight: 500.0,
                            ..look.kit.ty.small
                        }
                        .lh(14.0),
                    )
                    .color(look.text_muted)
                    .a11y_hidden(),
            )
            .child(action_chip),
    )
}

fn build_query_area(look: &KylverLook, spec: &OverviewFilterBarSpec) -> El {
    let query_style = TextStyle {
        size: 13.0,
        weight: 500.0,
        ..look.kit.ty.ui
    }
    .lh(18.0);

    let caret = query_caret(look);
    let row_el = row().grow(1.0).shrink().min_w(0.0).items_center().gap(2.0);
    if spec.query.is_empty() {
        let placeholder = if spec.stash_only {
            "Filter stashed windows..."
        } else {
            "Search windows or apps..."
        };
        return row_el.child(caret).child(
            text(placeholder)
                .font(query_style)
                .color(look.text_muted)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );
    }

    row_el
        .child(
            text(spec.query.clone())
                .font(query_style)
                .color(look.text_strong)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(caret)
}

fn stash_chip_colors(
    look: &KylverLook,
    spec: &OverviewFilterBarSpec,
) -> (rune::Color, rune::Color, rune::Color) {
    if spec.stash_only {
        return (
            look.kit.alpha(look.accent, 0.22),
            look.border_accent,
            look.text_accent,
        );
    }
    if spec.stash_hovered {
        return (
            panel_translucent(look.bg_raised, 0.96),
            look.border_subtle,
            look.text_strong,
        );
    }
    if spec.stash_count > 0 {
        return (
            panel_translucent(look.bg_raised, 0.85),
            look.border_subtle.alpha(0.75),
            look.text_strong,
        );
    }
    (
        panel_translucent(look.bg_raised, 0.55),
        look.border_subtle.alpha(0.55),
        look.text_muted,
    )
}

fn build_stash_filter_chip(look: &KylverLook, spec: &OverviewFilterBarSpec) -> El {
    let (fill, border, fg) = stash_chip_colors(look, spec);
    row()
        .key(OVERVIEW_STASH_FILTER_KEY)
        .h(24.0)
        .px(8.0)
        .center()
        .radius(look.round(6.0))
        .fill(fill)
        .border(1.0, border)
        .child(
            text(format!("Stash · {}", spec.stash_count))
                .font(TextStyle {
                    size: 11.0,
                    weight: 600.0,
                    ..look.kit.ty.small_medium
                })
                .color(fg),
        )
}

fn query_caret(look: &KylverLook) -> El {
    el().w(2.0)
        .h(16.0)
        .radius(1.0)
        .fill(look.text_accent)
        .a11y_hidden()
}

enum MatchCount {
    Mixed {
        apps: usize,
        windows: usize,
        launch_selected: bool,
    },
    Launch(usize),
    Windows {
        matched: usize,
        total: usize,
    },
}

fn pluralize_count(count: usize, singular: &str, plural: &str) -> String {
    let noun = if count == 1 { singular } else { plural };
    format!("{count} {noun}")
}

impl MatchCount {
    fn label(&self) -> String {
        match self {
            Self::Mixed { apps, windows, .. } => format!(
                "{} · {}",
                pluralize_count(*apps, "app", "apps"),
                pluralize_count(*windows, "window", "windows"),
            ),
            Self::Launch(ghost_count) => format!("Launch · {ghost_count}"),
            Self::Windows { matched, total } => format!("{matched} / {total}"),
        }
    }

    fn badge_colors(&self, look: &KylverLook) -> (rune::Color, rune::Color, rune::Color) {
        let kit = &look.kit;
        match self {
            Self::Launch(_)
            | Self::Mixed {
                launch_selected: true,
                ..
            } => (
                kit.alpha(look.accent, 0.18),
                kit.alpha(look.border_accent, 0.45),
                look.text_accent,
            ),
            Self::Mixed {
                launch_selected: false,
                ..
            } => (
                panel_translucent(look.bg_raised, 0.85),
                look.border_subtle.alpha(0.75),
                look.text_strong,
            ),
            Self::Windows { matched: 0, .. } => (
                kit.alpha(look.border_danger, 0.16),
                kit.alpha(look.border_danger, 0.45),
                look.text_danger,
            ),
            Self::Windows { .. } => (
                panel_translucent(look.bg_raised, 0.85),
                look.border_subtle.alpha(0.75),
                look.text_muted,
            ),
        }
    }
}

fn build_match_count_badge(look: &KylverLook, count: MatchCount) -> El {
    let kit = &look.kit;
    let label_text = count.label();
    let (fill, border, fg) = count.badge_colors(look);

    row()
        .h(22.0)
        .px(8.0)
        .center()
        .radius(look.round(6.0))
        .fill(fill)
        .border(1.0, border)
        .a11y_hidden()
        .child(
            text(label_text)
                .font(TextStyle {
                    size: 11.0,
                    weight: 600.0,
                    ..kit.ty.small_medium
                })
                .color(fg),
        )
}

/// Builds the Rune [`El`] tree for the centered overview empty-state HUD pill.
pub(crate) fn build_empty_state_el(
    look: &KylverLook,
    spec: &OverviewEmptyStateSpec,
    height: u32,
) -> El {
    let pill_h = height as f32;
    let pill_radius = look.round(11.0).min(pill_h * 0.5);
    let bg_fill = panel_translucent(look.bg_raised, 0.88);

    let trimmed = spec.query.trim();
    let (primary, subtitle) = match (spec.stash_only, trimmed.is_empty()) {
        (true, true) => (
            "No stashed windows".to_owned(),
            "Press Esc to show all windows".to_owned(),
        ),
        (true, false) => (
            format!("No stashed windows matching \"{trimmed}\""),
            "Press Esc to clear filter".to_owned(),
        ),
        (false, true) => (
            format!("Workspace {} — Empty", spec.workspace),
            "Use Up / Down to switch workspaces".to_owned(),
        ),
        (false, false) => (
            format!("No windows or apps matching \"{trimmed}\""),
            "Press Esc to clear filter".to_owned(),
        ),
    };

    let title_style = empty_title_style(look);
    let subtitle_style = empty_subtitle_style(look);

    col()
        .w_full()
        .h_full()
        .px(16.0)
        .gap(4.0)
        .center()
        .radius(pill_radius)
        .fill(bg_fill)
        .border(1.0, look.border_subtle)
        .child(empty_state_line(primary, title_style, look.text_strong))
        .child(empty_state_line(subtitle, subtitle_style, look.text_muted))
}

fn empty_title_style(look: &KylverLook) -> TextStyle {
    TextStyle {
        size: 13.0,
        weight: 600.0,
        ..look.kit.ty.ui_medium
    }
    .lh(17.0)
}

fn empty_subtitle_style(look: &KylverLook) -> TextStyle {
    TextStyle {
        size: 11.0,
        weight: 400.0,
        ..look.kit.ty.small
    }
    .lh(15.0)
}

fn empty_state_line(label: String, style: TextStyle, color: rune::Color) -> El {
    row().w_full().min_w(0.0).justify_center().child(
        text(label)
            .font(style)
            .color(color)
            .shrink()
            .min_w(0.0)
            .truncate(),
    )
}

pub(crate) struct Fnv1a {
    state: u64,
}

impl Fnv1a {
    pub(crate) fn new(domain: &[u8]) -> Self {
        let mut h = Self {
            state: 0xcbf2_9ce4_8422_2325,
        };
        h.mix_bytes(domain);
        h
    }

    pub(crate) fn mix_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.state ^= u64::from(b);
            self.state = self.state.wrapping_mul(0x0100_0000_01b3);
        }
    }

    pub(crate) fn mix_u32(&mut self, v: u32) {
        self.mix_bytes(&v.to_le_bytes());
    }

    pub(crate) fn mix_u64(&mut self, v: u64) {
        self.mix_bytes(&v.to_le_bytes());
    }

    pub(crate) fn mix_str(&mut self, s: &str) {
        self.mix_u64(s.len() as u64);
        self.mix_bytes(s.as_bytes());
    }

    pub(crate) const fn finish(self) -> u64 {
        self.state
    }
}
