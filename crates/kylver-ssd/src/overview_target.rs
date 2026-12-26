// SPDX-License-Identifier: MIT

use std::borrow::Cow;

use kylver_core::{OverviewSelectionNoticeKind, OverviewTargetAction};
use kylver_kit::KylverLook;
use kylver_kit::icons::IconName;
use rune::{El, TextStyle, col, row, text};

use crate::label::panel_translucent;
use crate::overview_filter::{Fnv1a, quantize_width_in_range};

pub const OVERVIEW_TARGET_STRIP_HEIGHT: u32 = 34;
pub const OVERVIEW_STASH_TARGET_STRIP_HEIGHT: u32 = 56;
pub const OVERVIEW_TARGET_STRIP_MIN_WIDTH: u32 = 300;
pub const OVERVIEW_TARGET_STRIP_MAX_WIDTH: u32 = 640;
pub const OVERVIEW_STASH_TARGET_STRIP_MAX_WIDTH: u32 = 720;
pub const OVERVIEW_LAUNCH_RETRY_KEY: &str = "overview-launch-retry";
pub const OVERVIEW_LAUNCH_EDIT_KEY: &str = "overview-launch-edit-search";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverviewLaunchFailureAction {
    Retry,
    EditSearch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewLaunchFailureInfo {
    pub error: String,
    pub hovered_action: Option<OverviewLaunchFailureAction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OverviewStashRestoreInfo {
    pub here_label: Option<String>,
    pub origin_label: Option<String>,
    pub fallback_note: Option<String>,
    pub matches_here: bool,
    pub destination_missing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewTargetShortcuts {
    pub stash: Option<String>,
    pub close: Option<String>,
}

impl Default for OverviewTargetShortcuts {
    fn default() -> Self {
        Self {
            stash: Some("Mod+S".to_owned()),
            close: Some("Mod+W".to_owned()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewTargetStripSpec {
    pub title: String,
    pub app_id: String,
    pub origin_badge: Option<String>,
    pub stashed: bool,
    pub revealing: Option<OverviewTargetAction>,
    pub notice: Option<OverviewSelectionNoticeKind>,
    pub launch_failure: Option<OverviewLaunchFailureInfo>,
    pub stash_restore: Option<OverviewStashRestoreInfo>,
    pub shortcuts: OverviewTargetShortcuts,
    pub max_width: u32,
}

impl Default for OverviewTargetStripSpec {
    fn default() -> Self {
        Self {
            title: String::new(),
            app_id: String::new(),
            origin_badge: None,
            stashed: false,
            revealing: None,
            notice: None,
            launch_failure: None,
            stash_restore: None,
            shortcuts: OverviewTargetShortcuts::default(),
            max_width: OVERVIEW_TARGET_STRIP_MAX_WIDTH,
        }
    }
}

#[must_use]
pub const fn quantize_target_strip_width(max_width: u32) -> u32 {
    quantize_width_in_range(
        max_width,
        OVERVIEW_TARGET_STRIP_MIN_WIDTH..=OVERVIEW_TARGET_STRIP_MAX_WIDTH,
    )
}

#[must_use]
pub const fn target_strip_width(spec: &OverviewTargetStripSpec) -> u32 {
    let max_bound = if spec.stash_restore.is_some() || spec.launch_failure.is_some() {
        OVERVIEW_STASH_TARGET_STRIP_MAX_WIDTH
    } else {
        OVERVIEW_TARGET_STRIP_MAX_WIDTH
    };
    quantize_width_in_range(spec.max_width, OVERVIEW_TARGET_STRIP_MIN_WIDTH..=max_bound)
}

#[must_use]
pub const fn target_strip_height(spec: &OverviewTargetStripSpec) -> u32 {
    if spec.stash_restore.is_some() || spec.launch_failure.is_some() {
        OVERVIEW_STASH_TARGET_STRIP_HEIGHT
    } else {
        OVERVIEW_TARGET_STRIP_HEIGHT
    }
}

#[must_use]
pub fn target_strip_display_title(spec: &OverviewTargetStripSpec) -> &str {
    let title = spec.title.trim();
    if !title.is_empty() {
        return title;
    }
    let app_id = spec.app_id.trim();
    if !app_id.is_empty() {
        return app_id;
    }
    "Untitled"
}

fn join_shortcut_parts(first: Option<String>, second: Option<String>) -> String {
    match (first, second) {
        (Some(a), Some(b)) => format!("{a} · {b}"),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => String::new(),
    }
}

fn normalized_shortcut(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

#[must_use]
pub fn target_strip_action_label(spec: &OverviewTargetStripSpec) -> Cow<'static, str> {
    let static_label = match (spec.notice, spec.revealing) {
        (Some(OverviewSelectionNoticeKind::WindowClosed), _) => {
            Some("Window closed · Choose again")
        }
        (Some(OverviewSelectionNoticeKind::SelectionChanged), _) => {
            Some("Match changed · Choose again")
        }
        (None, Some(OverviewTargetAction::Close)) => Some("Revealing · Press again to close"),
        (None, Some(OverviewTargetAction::Stash)) if spec.stashed => {
            Some("Revealing · Press again to unstash")
        }
        (None, Some(OverviewTargetAction::Stash)) => Some("Revealing · Press again to stash"),
        (None, None) => None,
    };
    if let Some(label) = static_label {
        return Cow::Borrowed(label);
    }
    stash_or_default_action_label(spec)
}

fn stash_or_default_action_label(spec: &OverviewTargetStripSpec) -> Cow<'static, str> {
    let stash = normalized_shortcut(spec.shortcuts.stash.as_deref());
    let close = normalized_shortcut(spec.shortcuts.close.as_deref());
    if let Some(ref info) = spec.stash_restore {
        if info.destination_missing {
            return Cow::Borrowed("No destination");
        }
        if info.matches_here {
            let restore = stash.map_or_else(
                || "Enter Restore".to_owned(),
                |key| format!("Enter / {key} Restore"),
            );
            return Cow::Owned(join_shortcut_parts(
                Some(restore),
                close.map(|key| format!("{key} Close")),
            ));
        }
        let here = stash.map_or_else(
            || "Enter Here".to_owned(),
            |key| format!("Enter / {key} Here"),
        );
        let origin = if info.fallback_note.is_some() {
            "Mod+Return Fallback"
        } else {
            "Mod+Return Source"
        };
        return Cow::Owned(format!("{here} · {origin}"));
    }
    let verb = if spec.stashed { "Unstash" } else { "Stash" };
    Cow::Owned(join_shortcut_parts(
        stash.map(|key| format!("{key} {verb}")),
        close.map(|key| format!("{key} Close")),
    ))
}

const fn notice_tag(notice: Option<OverviewSelectionNoticeKind>) -> u64 {
    match notice {
        None => 0,
        Some(OverviewSelectionNoticeKind::WindowClosed) => 1,
        Some(OverviewSelectionNoticeKind::SelectionChanged) => 2,
    }
}

const fn revealing_tag(action: Option<OverviewTargetAction>) -> u64 {
    match action {
        None => 0,
        Some(OverviewTargetAction::Close) => 1,
        Some(OverviewTargetAction::Stash) => 2,
    }
}

fn mix_opt_str(hasher: &mut Fnv1a, value: Option<&str>) {
    match value {
        Some(s) => {
            hasher.mix_u64(1);
            hasher.mix_str(s);
        }
        None => hasher.mix_u64(0),
    }
}

fn mix_stash_restore(hasher: &mut Fnv1a, info: Option<&OverviewStashRestoreInfo>) {
    let Some(info) = info else {
        hasher.mix_u64(0);
        return;
    };
    hasher.mix_u64(1);
    mix_opt_str(hasher, info.here_label.as_deref());
    mix_opt_str(hasher, info.origin_label.as_deref());
    mix_opt_str(hasher, info.fallback_note.as_deref());
    hasher.mix_u64(u64::from(info.matches_here) | (u64::from(info.destination_missing) << 1));
}

fn mix_launch_failure(hasher: &mut Fnv1a, info: Option<&OverviewLaunchFailureInfo>) {
    let Some(info) = info else {
        hasher.mix_u64(0);
        return;
    };
    hasher.mix_u64(1);
    hasher.mix_str(&info.error);
    let hover = match info.hovered_action {
        None => 0,
        Some(OverviewLaunchFailureAction::Retry) => 1,
        Some(OverviewLaunchFailureAction::EditSearch) => 2,
    };
    hasher.mix_u64(hover);
}

#[must_use]
pub fn overview_target_strip_cache_key(spec: &OverviewTargetStripSpec, theme_revision: u64) -> u64 {
    let width = target_strip_width(spec);
    let height = target_strip_height(spec);
    let mut hasher = Fnv1a::new(b"kylver:overview-target-strip:v2");
    hasher.mix_str(&spec.title);
    hasher.mix_str(&spec.app_id);
    mix_opt_str(&mut hasher, spec.origin_badge.as_deref());
    hasher.mix_u64(u64::from(spec.stashed));
    hasher.mix_u64(revealing_tag(spec.revealing));
    hasher.mix_u64(notice_tag(spec.notice));
    mix_launch_failure(&mut hasher, spec.launch_failure.as_ref());
    mix_stash_restore(&mut hasher, spec.stash_restore.as_ref());
    mix_opt_str(
        &mut hasher,
        normalized_shortcut(spec.shortcuts.stash.as_deref()),
    );
    mix_opt_str(
        &mut hasher,
        normalized_shortcut(spec.shortcuts.close.as_deref()),
    );
    hasher.mix_u32(width);
    hasher.mix_u32(height);
    hasher.mix_u64(theme_revision);
    hasher.finish()
}

fn strip_border(look: &KylverLook, is_highlighted: bool, has_warning: bool) -> (f32, rune::Color) {
    if is_highlighted {
        (1.5, look.border_accent)
    } else if has_warning {
        (1.5, look.kit.c.warning.border)
    } else {
        (1.0, look.border_subtle)
    }
}

fn build_strip_top_row(
    look: &KylverLook,
    spec: &OverviewTargetStripSpec,
    is_highlighted: bool,
    has_warning: bool,
) -> El {
    let mut content = row().w_full().min_w(0.0).gap(8.0).items_center();
    if let Some(ref badge) = spec.origin_badge
        && !badge.trim().is_empty()
    {
        content = content.child(origin_pill(look, badge));
    }
    let content = content.child(title_label(look, target_strip_display_title(spec)));
    let label = target_strip_action_label(spec);
    if label.is_empty() {
        return content;
    }
    content.child(action_pill(
        look,
        label.as_ref(),
        is_highlighted,
        has_warning && !is_highlighted,
    ))
}

fn destination_style(look: &KylverLook) -> TextStyle {
    TextStyle {
        size: 11.0,
        weight: 500.0,
        ..look.kit.ty.small_medium
    }
    .lh(14.0)
}

fn trimmed_non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

fn push_here_destination(
    dest_row: El,
    look: &KylverLook,
    style: TextStyle,
    info: &OverviewStashRestoreInfo,
) -> (El, bool) {
    let Some(here) = trimmed_non_empty(info.here_label.as_deref()) else {
        return (dest_row, false);
    };
    let color = if info.matches_here {
        look.text_muted
    } else {
        look.text_strong
    };
    let next = dest_row.child(
        text(here.to_owned())
            .font(style)
            .color(color)
            .shrink()
            .min_w(0.0)
            .truncate(),
    );
    (next, true)
}

fn maybe_separator(dest_row: El, look: &KylverLook, has_here: bool) -> El {
    if has_here {
        dest_row.child(separator_dot(look))
    } else {
        dest_row
    }
}

fn push_origin_or_fallback(
    (dest_row, has_here): (El, bool),
    look: &KylverLook,
    style: TextStyle,
    info: &OverviewStashRestoreInfo,
) -> El {
    if let Some(note) = trimmed_non_empty(info.fallback_note.as_deref()) {
        return maybe_separator(dest_row, look, has_here)
            .child(look.icon_el(IconName::Warning, 11.5, look.text_warning))
            .child(
                text(note.to_owned())
                    .font(style)
                    .color(look.text_warning)
                    .shrink()
                    .min_w(0.0)
                    .truncate(),
            );
    }
    if info.matches_here {
        return dest_row;
    }
    let Some(origin) = trimmed_non_empty(info.origin_label.as_deref()) else {
        return dest_row;
    };
    maybe_separator(dest_row, look, has_here).child(
        text(origin.to_owned())
            .font(style)
            .color(look.text_muted)
            .shrink()
            .min_w(0.0)
            .truncate(),
    )
}

fn build_stash_destination_row(look: &KylverLook, info: &OverviewStashRestoreInfo) -> El {
    let style = destination_style(look);
    let dest_row = row().w_full().min_w(0.0).gap(6.0).items_center();
    let (dest_row, has_here) = push_here_destination(dest_row, look, style, info);
    push_origin_or_fallback((dest_row, has_here), look, style, info)
}

fn separator_dot(look: &KylverLook) -> El {
    text("·")
        .font(destination_style(look))
        .color(look.text_muted)
        .a11y_hidden()
}

struct FailureButtonSpec {
    key: &'static str,
    label: &'static str,
    primary: bool,
    hovered: bool,
}

fn failure_action_button(look: &KylverLook, spec: FailureButtonSpec) -> El {
    let kit = &look.kit;
    let (fill, border, fg) = if spec.primary {
        let alpha = if spec.hovered { 0.30 } else { 0.20 };
        (
            kit.alpha(kit.c.danger.fg, alpha),
            kit.alpha(kit.c.danger.border, if spec.hovered { 0.90 } else { 0.65 }),
            kit.c.danger.fg,
        )
    } else if spec.hovered {
        (
            panel_translucent(look.bg_raised, 1.0),
            look.border_accent,
            look.text_strong,
        )
    } else {
        (
            panel_translucent(look.bg_raised, 0.85),
            look.border_subtle.alpha(0.85),
            look.text_strong,
        )
    };
    row()
        .key(spec.key)
        .h(22.0)
        .px(9.0)
        .center()
        .radius(look.round(5.0))
        .fill(fill)
        .border(1.0, border)
        .child(
            text(spec.label)
                .font(
                    TextStyle {
                        size: 11.0,
                        weight: 600.0,
                        ..kit.ty.small_medium
                    }
                    .lh(14.0),
                )
                .color(fg),
        )
}

fn build_launch_failure_strip(
    look: &KylverLook,
    spec: &OverviewTargetStripSpec,
    failure: &OverviewLaunchFailureInfo,
    height: u32,
) -> El {
    let pill_h = height as f32;
    let pill_radius = look.round(11.0).min(pill_h * 0.5);
    let bg_fill = look.transparency.panel_fill(look.bg_elevated);
    let badge = spec.origin_badge.as_deref().unwrap_or("FAILED");
    let top_row = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .items_center()
        .child(origin_pill(look, badge))
        .child(title_label(look, target_strip_display_title(spec)))
        .child(failure_action_button(
            look,
            FailureButtonSpec {
                key: OVERVIEW_LAUNCH_RETRY_KEY,
                label: "Retry",
                primary: true,
                hovered: failure.hovered_action == Some(OverviewLaunchFailureAction::Retry),
            },
        ))
        .child(failure_action_button(
            look,
            FailureButtonSpec {
                key: OVERVIEW_LAUNCH_EDIT_KEY,
                label: "Edit search",
                primary: false,
                hovered: failure.hovered_action == Some(OverviewLaunchFailureAction::EditSearch),
            },
        ));
    let detail_row = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .items_center()
        .child(look.icon_el(IconName::Warning, 11.5, look.kit.c.danger.fg))
        .child(
            text(failure.error.clone())
                .font(destination_style(look))
                .color(look.kit.c.danger.fg)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );
    col()
        .w_full()
        .h_full()
        .px(12.0)
        .py(7.0)
        .gap(4.0)
        .justify_center()
        .radius(pill_radius)
        .fill(bg_fill)
        .border(1.5, look.kit.c.danger.border)
        .child(top_row)
        .child(detail_row)
}

pub(crate) fn build_target_strip_el(
    look: &KylverLook,
    spec: &OverviewTargetStripSpec,
    height: u32,
) -> El {
    if let Some(ref failure) = spec.launch_failure {
        return build_launch_failure_strip(look, spec, failure, height);
    }
    let pill_h = height as f32;
    let is_highlighted = spec.revealing.is_some() || spec.notice.is_some();
    let has_warning = spec
        .stash_restore
        .as_ref()
        .is_some_and(|info| info.fallback_note.is_some());
    let (border_w, border_color) = strip_border(look, is_highlighted, has_warning);
    let bg_fill = look.transparency.panel_fill(look.bg_elevated);
    let top_row = build_strip_top_row(look, spec, is_highlighted, has_warning);

    let Some(ref info) = spec.stash_restore else {
        let pill_radius = look.round(10.0).min(pill_h * 0.5);
        return row()
            .w_full()
            .h_full()
            .px(12.0)
            .items_center()
            .radius(pill_radius)
            .fill(bg_fill)
            .border(border_w, border_color)
            .child(top_row);
    };

    let pill_radius = look.round(11.0).min(pill_h * 0.5);
    col()
        .w_full()
        .h_full()
        .px(12.0)
        .py(7.0)
        .gap(4.0)
        .justify_center()
        .radius(pill_radius)
        .fill(bg_fill)
        .border(border_w, border_color)
        .child(top_row)
        .child(build_stash_destination_row(look, info))
}

fn origin_pill(look: &KylverLook, label: &str) -> El {
    row()
        .h(20.0)
        .px(7.0)
        .center()
        .radius(look.round(5.0))
        .fill(panel_translucent(look.bg_raised, 0.85))
        .border(1.0, look.border_subtle.alpha(0.75))
        .a11y_hidden()
        .child(
            text(label.to_owned())
                .font(
                    TextStyle {
                        size: 10.5,
                        weight: 600.0,
                        ..look.kit.ty.small_medium
                    }
                    .lh(14.0),
                )
                .color(look.text_muted),
        )
}

fn title_label(look: &KylverLook, title: &str) -> El {
    text(title.to_owned())
        .font(
            TextStyle {
                size: 12.5,
                weight: 600.0,
                ..look.kit.ty.ui_medium
            }
            .lh(16.0),
        )
        .color(look.text_strong)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .truncate()
}

fn action_pill(look: &KylverLook, label: &str, accented: bool, warning: bool) -> El {
    let kit = &look.kit;
    let (fill, border, fg) = if accented {
        (
            kit.alpha(look.accent, 0.18),
            kit.alpha(look.border_accent, 0.45),
            look.text_accent,
        )
    } else if warning {
        (kit.c.warning.bg, kit.c.warning.border, look.text_warning)
    } else {
        (
            panel_translucent(look.bg_raised, 0.85),
            look.border_subtle.alpha(0.75),
            look.text_muted,
        )
    };
    row()
        .h(20.0)
        .px(8.0)
        .center()
        .radius(look.round(5.0))
        .fill(fill)
        .border(1.0, border)
        .a11y_hidden()
        .child(
            text(label.to_owned())
                .font(
                    TextStyle {
                        size: 11.0,
                        weight: 600.0,
                        ..kit.ty.small_medium
                    }
                    .lh(14.0),
                )
                .color(fg),
        )
}
