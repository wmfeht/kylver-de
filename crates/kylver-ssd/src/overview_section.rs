// SPDX-License-Identifier: MIT

//! CPU-side Rune overview section divider header and empty-workspace inline hint compiler helpers.
//!
//! Renders the unfiltered multi-workspace overview divider headers (`WORKSPACE 1`,
//! `WORKSPACE 2 · DP-2`, `STASH`) with an uppercase tracked label on the left, an optional
//! compact badge (`ACTIVE`, monitor tag), and a `1px` trailing horizontal hairline rule — with
//! **no collapse/uncollapse chevron**. Also compiles the subtle inline empty-workspace hint strip
//! rendered beneath an empty active workspace section.
//!
//! Compilation executes on the shared [`rune::Runtime`] owned by [`crate::SsdEngine`] so all
//! overview chrome shares a single CPU-rasterized [`rune::text::Atlas`].

use kylver_kit::KylverLook;
use rune::render::Instance;
use rune::{El, TextStyle, el, row, text};

use crate::label::panel_translucent;

/// Logical height of an overview section divider header in pixels.
pub const OVERVIEW_SECTION_HEADER_HEIGHT: u32 = 28;
/// Logical height of the inline empty-workspace hint strip in pixels.
pub const OVERVIEW_EMPTY_WORKSPACE_HINT_HEIGHT: u32 = 56;
/// Minimum quantized logical width of an overview section header or inline hint in pixels.
pub const OVERVIEW_SECTION_MIN_WIDTH: u32 = 160;
/// Maximum quantized logical width of an overview section header or inline hint in pixels.
pub const OVERVIEW_SECTION_MAX_WIDTH: u32 = 1680;
/// Width quantization bucket step in logical pixels for section headers and inline hints.
pub const OVERVIEW_SECTION_WIDTH_BUCKET_PX: u32 = 16;

/// Default inline hint text shown beneath an empty active workspace section in unfiltered overview.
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

/// Declarative specification of a labeled overview section divider header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewSectionHeaderSpec {
    /// Section label rendered in tracked uppercase on the left (e.g. `"WORKSPACE 1"`, `"STASH"`).
    pub label: String,
    /// Optional compact badge shown next to [`Self::label`] (e.g. `Some("ACTIVE")`, `Some("DP-2")`).
    pub badge: Option<String>,
    /// Available container logical width in pixels (clamped to
    /// [`OVERVIEW_SECTION_MIN_WIDTH`]..=[`OVERVIEW_SECTION_MAX_WIDTH`] and quantized to 16px
    /// buckets).
    pub width: u32,
    /// Whether this section represents the active workspace (tints the label with `look.text_accent`).
    pub accent: bool,
    /// Whether this section currently has zero windows (used to pair with an inline empty hint).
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

/// Compiled Rune GPU instance payload for an overview section divider header or inline empty hint.
#[derive(Debug, Clone)]
pub struct CompiledOverviewSectionHeader {
    /// Quantized logical width in pixels.
    pub width: u32,
    /// Effective logical height in pixels.
    pub height: u32,
    /// Deterministic 64-bit FNV-1a content hash for skipping redundant GPU redraws.
    pub cache_key: u64,
    /// Direct 128-byte Rune GPU instances referencing the engine's shared glyph
    /// [`rune::text::Atlas`].
    pub instances: Vec<Instance>,
}

/// Quantizes `width` into `[OVERVIEW_SECTION_MIN_WIDTH, OVERVIEW_SECTION_MAX_WIDTH]` using
/// [`OVERVIEW_SECTION_WIDTH_BUCKET_PX`] steps without exceeding `width` when
/// `width >= OVERVIEW_SECTION_MIN_WIDTH`.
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

/// Computes the deterministic 64-bit FNV-1a cache key for an [`OverviewSectionHeaderSpec`] at
/// `theme_revision`, using its 16px-quantized width bucket.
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

/// Computes the deterministic 64-bit FNV-1a cache key for the inline empty-workspace hint strip at
/// quantized `width` and `theme_revision`.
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

/// Builds the Rune [`El`] tree for an overview section divider header:
/// uppercase tracked label (`11px`, weight `600`, `+0.08em`), optional compact badge, and a `1px`
/// horizontal hairline rule stretching to the right edge (no collapse chevron).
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

fn section_hairline(look: &KylverLook) -> El {
    el().grow(1.0)
        .min_w(8.0)
        .h(1.0)
        .fill(look.border_subtle.alpha(0.55))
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
        if self.accent {
            look.text_accent
        } else {
            look.text_muted
        }
    }

    fn build_group(&self, look: &KylverLook) -> El {
        let label = self.label.trim().to_uppercase();
        let color = self.foreground(look);
        let style = section_label_style(look);
        let group = row()
            .items_center()
            .gap(8.0)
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
                look.kit.alpha(look.border_accent, 0.45),
            )
        } else {
            (look.fill.muted, look.border_subtle.alpha(0.65))
        }
    }

    fn build_badge(&self, look: &KylverLook) -> Option<El> {
        let badge_text = self.normalized_badge()?;
        let (fill, border) = self.badge_colors(look);
        let fg = self.foreground(look);
        let badge = row()
            .h(18.0)
            .px(6.0)
            .center()
            .radius(look.round(5.0))
            .fill(fill)
            .border(1.0, border)
            .a11y_hidden()
            .child(
                text(badge_text.to_uppercase())
                    .font(section_badge_style(look))
                    .color(fg),
            );
        Some(badge)
    }
}

fn section_label_style(look: &KylverLook) -> TextStyle {
    TextStyle {
        size: 11.0,
        weight: 600.0,
        ..look.kit.ty.small_medium
    }
    .tracking(0.88)
    .lh(16.0)
}

fn section_badge_style(look: &KylverLook) -> TextStyle {
    TextStyle {
        size: 9.5,
        weight: 600.0,
        ..look.kit.ty.small_medium
    }
    .tracking(0.6)
}

fn workspace_hint_style(look: &KylverLook) -> TextStyle {
    TextStyle {
        size: 12.0,
        weight: 400.0,
        ..look.kit.ty.ui
    }
    .lh(16.0)
}

/// Builds the Rune [`El`] tree for the compact inline empty-workspace hint strip rendered beneath
/// an empty active workspace section header.
pub(crate) fn build_empty_workspace_hint_el(
    look: &KylverLook,
    height: u32,
    kind: OverviewEmptyHintKind,
) -> El {
    let strip_h = height as f32;
    let radius = look.round(10.0).min(strip_h * 0.5);
    let fill = panel_translucent(look.bg_raised, 0.48);
    let border = kind.border_color(look);
    let hint_text = kind.text();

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
                .color(look.text_muted)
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
