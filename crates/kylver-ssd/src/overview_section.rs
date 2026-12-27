// SPDX-License-Identifier: MIT

use kylver_kit::KylverLook;
use rune::render::Instance;
use rune::{El, TextStyle, el, row, text};

use crate::label::panel_translucent;
use crate::overview_card::{
    MIN_CAPTION_TEXT_CONTRAST, composite_over, opaque_color, readable_foreground,
};

pub const OVERVIEW_SECTION_HEADER_HEIGHT: u32 = 28;
pub const OVERVIEW_EMPTY_WORKSPACE_HINT_HEIGHT: u32 = 56;
pub const OVERVIEW_SECTION_MIN_WIDTH: u32 = 160;
pub const OVERVIEW_SECTION_MAX_WIDTH: u32 = 1680;
pub const OVERVIEW_SECTION_WIDTH_BUCKET_PX: u32 = 16;

pub const OVERVIEW_EMPTY_WORKSPACE_HINT_TEXT: &str =
    "Empty workspace — type to search windows or launch an app";
pub const OVERVIEW_EMPTY_PREVIEW_HINT_TEXT: &str =
    "Empty preview — press Enter to switch here or Esc to cancel";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewEmptyHintKind {
    Workspace,
    Preview,
}

impl OverviewEmptyHintKind {
    const fn cache_domain(self) -> &'static [u8] {
        match self {
            Self::Workspace => b"kylver:overview-empty-workspace-hint:v1",
            Self::Preview => b"kylver:overview-empty-preview-hint:v1",
        }
    }

    const fn text(self) -> &'static str {
        match self {
            Self::Workspace => OVERVIEW_EMPTY_WORKSPACE_HINT_TEXT,
            Self::Preview => OVERVIEW_EMPTY_PREVIEW_HINT_TEXT,
        }
    }

    fn border_color(self, look: &KylverLook) -> rune::Color {
        match self {
            Self::Preview => look.kit.alpha(look.border_accent, 0.55),
            Self::Workspace => look.border_subtle.alpha(0.5),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewSectionHeaderSpec {
    pub label: String,
    pub badge: Option<String>,
    pub width: u32,
    pub accent: bool,
    pub is_empty_placeholder: bool,
}

impl Default for OverviewSectionHeaderSpec {
    fn default() -> Self {
        Self {
            label: "WORKSPACE 1".to_owned(),
            badge: None,
            width: 800,
            accent: false,
            is_empty_placeholder: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompiledOverviewSectionHeader {
    pub width: u32,
    pub height: u32,
    pub cache_key: u64,
    pub instances: Vec<Instance>,
}

#[must_use]
pub const fn quantize_section_header_width(width: u32) -> u32 {
    let clamped = if width < OVERVIEW_SECTION_MIN_WIDTH {
        OVERVIEW_SECTION_MIN_WIDTH
    } else if width > OVERVIEW_SECTION_MAX_WIDTH {
        OVERVIEW_SECTION_MAX_WIDTH
    } else {
        width
    };
    let bucket_offset = ((clamped - OVERVIEW_SECTION_MIN_WIDTH) / OVERVIEW_SECTION_WIDTH_BUCKET_PX)
        * OVERVIEW_SECTION_WIDTH_BUCKET_PX;
    OVERVIEW_SECTION_MIN_WIDTH + bucket_offset
}

#[must_use]
pub fn overview_section_header_cache_key(
    spec: &OverviewSectionHeaderSpec,
    theme_revision: u64,
) -> u64 {
    let width = quantize_section_header_width(spec.width);
    let mut hasher = Fnv1a::new(b"kylver:overview-section-header:v1");
    spec.hash_text(&mut hasher);
    hasher.mix_u32(width);
    hasher.mix_u32(OVERVIEW_SECTION_HEADER_HEIGHT);
    let flags = u32::from(spec.accent) | (u32::from(spec.is_empty_placeholder) << 1);
    hasher.mix_u32(flags);
    hasher.mix_u64(theme_revision);
    hasher.finish()
}

#[must_use]
pub fn overview_empty_workspace_hint_cache_key(width: u32, theme_revision: u64) -> u64 {
    overview_empty_hint_cache_key(width, OverviewEmptyHintKind::Workspace, theme_revision)
}

#[must_use]
pub fn overview_empty_hint_cache_key(
    width: u32,
    kind: OverviewEmptyHintKind,
    theme_revision: u64,
) -> u64 {
    let q_width = quantize_section_header_width(width);
    let mut hasher = Fnv1a::new(kind.cache_domain());
    hasher.mix_u32(q_width);
    hasher.mix_u32(OVERVIEW_EMPTY_WORKSPACE_HINT_HEIGHT);
    hasher.mix_u64(theme_revision);
    hasher.finish()
}

pub(crate) fn build_section_header_el(
    look: &KylverLook,
    spec: &OverviewSectionHeaderSpec,
    height: u32,
) -> El {
    let left_group = spec.build_group(look);
    let hairline = section_hairline(look);

    row()
        .w_full()
        .h(height as f32)
        .items_center()
        .gap(12.0)
        .child(left_group)
        .child(hairline)
}

#[must_use]
pub fn format_section_header_label(label: &str) -> String {
    label
        .trim()
        .split(' ')
        .filter(|part| !part.is_empty())
        .map(|part| {
            if part.eq_ignore_ascii_case("WORKSPACE") {
                "Workspace"
            } else if part.eq_ignore_ascii_case("STASH") {
                "Stash"
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[must_use]
pub fn format_section_badge_label(badge: &str) -> String {
    let trimmed = badge.trim();
    if trimmed.eq_ignore_ascii_case("ACTIVE") {
        "Active".to_owned()
    } else if trimmed.eq_ignore_ascii_case("PREVIEW") {
        "Preview".to_owned()
    } else if trimmed.eq_ignore_ascii_case("ORIGIN") {
        "Origin".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn section_hairline(look: &KylverLook) -> El {
    el().grow(1.0)
        .min_w(8.0)
        .h(1.0)
        .fill(look.border_base.alpha(0.65))
        .a11y_hidden()
}

impl OverviewSectionHeaderSpec {
    fn hash_text(&self, hasher: &mut Fnv1a) {
        let badge = self.normalized_badge();
        hasher.mix_str(&self.label);
        if let Some(b) = badge {
            hasher.mix_u32(1);
            hasher.mix_str(b);
        } else {
            hasher.mix_u32(0);
        }
    }

    fn normalized_badge(&self) -> Option<&str> {
        self.badge
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    fn foreground(&self, look: &KylverLook) -> rune::Color {
        let bg = opaque_color(look.bg_base);
        let extreme = if look.is_light {
            rune::Color::BLACK
        } else {
            rune::Color::WHITE
        };
        readable_foreground(look.text_strong, bg, extreme, MIN_CAPTION_TEXT_CONTRAST)
    }

    fn build_group(&self, look: &KylverLook) -> El {
        let label = format_section_header_label(&self.label);
        let color = self.foreground(look);
        let style = section_label_style(look);
        let group = row()
            .items_center()
            .gap(10.0)
            .shrink()
            .min_w(0.0)
            .child(text(label).font(style).color(color));
        match self.build_badge(look) {
            Some(badge) => group.child(badge),
            None => group,
        }
    }

    fn badge_colors(&self, look: &KylverLook) -> (rune::Color, rune::Color) {
        if self.accent {
            (
                look.kit.alpha(look.accent, 0.16),
                look.kit.alpha(look.border_accent, 0.50),
            )
        } else {
            (look.fill.muted, look.border_subtle.alpha(0.65))
        }
    }

    fn build_badge(&self, look: &KylverLook) -> Option<El> {
        let badge_text = format_section_badge_label(self.normalized_badge()?);
        let bg = opaque_color(look.bg_base);
        if !self.accent && is_stash_count_badge(&badge_text) {
            let fg = readable_foreground(
                look.text_base,
                bg,
                look.text_strong,
                MIN_CAPTION_TEXT_CONTRAST,
            );
            return Some(
                text(badge_text)
                    .font(section_count_style(look))
                    .color(fg)
                    .a11y_hidden(),
            );
        }
        let (fill, border) = self.badge_colors(look);
        let badge_bg = composite_over(fill, bg);
        let preferred_fg = if self.accent {
            look.text_accent
        } else {
            look.text_base
        };
        let fg = readable_foreground(
            preferred_fg,
            badge_bg,
            look.text_strong,
            MIN_CAPTION_TEXT_CONTRAST,
        );
        let badge = row()
            .h(20.0)
            .px(8.0)
            .center()
            .radius(look.round(5.0))
            .fill(fill)
            .border(1.0, border)
            .a11y_hidden()
            .child(text(badge_text).font(section_badge_style(look)).color(fg));
        Some(badge)
    }
}

fn is_stash_count_badge(badge: &str) -> bool {
    let Some((count, unit)) = badge.trim().split_once(' ') else {
        return false;
    };
    !count.is_empty()
        && count.bytes().all(|b| b.is_ascii_digit())
        && (unit.eq_ignore_ascii_case("window") || unit.eq_ignore_ascii_case("windows"))
}

fn section_label_style(look: &KylverLook) -> TextStyle {
    TextStyle {
        size: 15.0,
        weight: 600.0,
        ..look.kit.ty.ui_medium
    }
    .lh(20.0)
}

fn section_badge_style(look: &KylverLook) -> TextStyle {
    TextStyle {
        size: 11.0,
        weight: 600.0,
        ..look.kit.ty.small_medium
    }
    .lh(14.0)
}

fn section_count_style(look: &KylverLook) -> TextStyle {
    TextStyle {
        size: 12.0,
        weight: 400.0,
        ..look.kit.ty.small
    }
    .lh(16.0)
}

fn workspace_hint_style(look: &KylverLook) -> TextStyle {
    TextStyle {
        size: 12.0,
        weight: 400.0,
        ..look.kit.ty.ui
    }
    .lh(16.0)
}

pub(crate) fn build_empty_workspace_hint_el(
    look: &KylverLook,
    height: u32,
    kind: OverviewEmptyHintKind,
) -> El {
    let strip_h = height as f32;
    let radius = look.round(10.0).min(strip_h * 0.5);
    let fill = panel_translucent(look.bg_raised, 0.72);
    let border = kind.border_color(look);
    let hint_text = kind.text();
    let hint_bg = composite_over(fill, opaque_color(look.bg_base));
    let hint_fg = readable_foreground(
        look.text_base,
        hint_bg,
        look.text_strong,
        MIN_CAPTION_TEXT_CONTRAST,
    );

    let hint_style = workspace_hint_style(look);

    row()
        .w_full()
        .h(strip_h)
        .px(16.0)
        .items_center()
        .radius(radius)
        .fill(fill)
        .border(1.0, border)
        .child(
            text(hint_text)
                .font(hint_style)
                .color(hint_fg)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
}

struct Fnv1a {
    state: u64,
}

impl Fnv1a {
    fn new(domain: &[u8]) -> Self {
        let mut h = Self {
            state: 0xcbf2_9ce4_8422_2325,
        };
        h.mix_bytes(domain);
        h
    }

    fn mix_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.state ^= u64::from(b);
            self.state = self.state.wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn mix_u32(&mut self, v: u32) {
        self.mix_bytes(&v.to_le_bytes());
    }

    fn mix_u64(&mut self, v: u64) {
        self.mix_bytes(&v.to_le_bytes());
    }

    fn mix_str(&mut self, s: &str) {
        self.mix_u64(s.len() as u64);
        self.mix_bytes(s.as_bytes());
    }

    const fn finish(self) -> u64 {
        self.state
    }
}
