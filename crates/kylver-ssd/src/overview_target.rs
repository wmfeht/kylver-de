// SPDX-License-Identifier: MIT

use kylver_core::{OverviewSelectionNoticeKind, OverviewTargetAction};
use kylver_kit::KylverLook;
use rune::{El, TextStyle, row, text};

use crate::label::panel_translucent;
use crate::overview_filter::{Fnv1a, quantize_width_in_range};

pub const OVERVIEW_TARGET_STRIP_HEIGHT: u32 = 34;
pub const OVERVIEW_TARGET_STRIP_MIN_WIDTH: u32 = 300;
pub const OVERVIEW_TARGET_STRIP_MAX_WIDTH: u32 = 640;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewTargetStripSpec {
    pub title: String,
    pub app_id: String,
    pub origin_badge: Option<String>,
    pub stashed: bool,
    pub revealing: Option<OverviewTargetAction>,
    pub notice: Option<OverviewSelectionNoticeKind>,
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

#[must_use]
pub const fn target_strip_action_label(spec: &OverviewTargetStripSpec) -> &'static str {
    match (spec.notice, spec.revealing, spec.stashed) {
        (Some(OverviewSelectionNoticeKind::WindowClosed), _, _) => "Window closed · Choose again",
        (Some(OverviewSelectionNoticeKind::SelectionChanged), _, _) => {
            "Match changed · Choose again"
        }
        (None, Some(OverviewTargetAction::Close), _) => "Revealing · Press again to close",
        (None, Some(OverviewTargetAction::Stash), true) => "Revealing · Press again to unstash",
        (None, Some(OverviewTargetAction::Stash), false) => "Revealing · Press again to stash",
        (None, None, true) => "Mod+S Unstash · Mod+W Close",
        (None, None, false) => "Mod+S Stash · Mod+W Close",
    }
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

#[must_use]
pub fn overview_target_strip_cache_key(spec: &OverviewTargetStripSpec, theme_revision: u64) -> u64 {
    let width = quantize_target_strip_width(spec.max_width);
    let mut hasher = Fnv1a::new(b"kylver:overview-target-strip:v1");
    hasher.mix_str(&spec.title);
    hasher.mix_str(&spec.app_id);
    if let Some(ref badge) = spec.origin_badge {
        hasher.mix_u64(1);
        hasher.mix_str(badge);
    } else {
        hasher.mix_u64(0);
    }
    hasher.mix_u64(u64::from(spec.stashed));
    hasher.mix_u64(revealing_tag(spec.revealing));
    hasher.mix_u64(notice_tag(spec.notice));
    hasher.mix_u32(width);
    hasher.mix_u32(OVERVIEW_TARGET_STRIP_HEIGHT);
    hasher.mix_u64(theme_revision);
    hasher.finish()
}

pub(crate) fn build_target_strip_el(
    look: &KylverLook,
    spec: &OverviewTargetStripSpec,
    height: u32,
) -> El {
    let pill_h = height as f32;
    let pill_radius = look.round(10.0).min(pill_h * 0.5);
    let bg_fill = look.transparency.panel_fill(look.bg_elevated);
    let is_highlighted = spec.revealing.is_some() || spec.notice.is_some();
    let border_color = if is_highlighted {
        look.border_accent
    } else {
        look.border_subtle
    };

    let mut content = row()
        .w_full()
        .h_full()
        .px(12.0)
        .gap(8.0)
        .items_center()
        .radius(pill_radius)
        .fill(bg_fill)
        .border(if is_highlighted { 1.5 } else { 1.0 }, border_color);

    if let Some(ref badge) = spec.origin_badge
        && !badge.trim().is_empty()
    {
        content = content.child(origin_pill(look, badge));
    }

    content
        .child(title_label(look, target_strip_display_title(spec)))
        .child(action_pill(
            look,
            target_strip_action_label(spec),
            is_highlighted,
        ))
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

fn action_pill(look: &KylverLook, label: &str, accented: bool) -> El {
    let kit = &look.kit;
    let (fill, border, fg) = if accented {
        (
            kit.alpha(look.accent, 0.18),
            kit.alpha(look.border_accent, 0.45),
            look.text_accent,
        )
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
