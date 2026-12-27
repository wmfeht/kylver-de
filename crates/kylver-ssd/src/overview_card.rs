// SPDX-License-Identifier: MIT

use kylver_core::StashSuspendState;
use kylver_kit::KylverLook;
use kylver_kit::icons::IconName;
use rune::render::Instance;
use rune::{Color, El, TextStyle, col, el, row, spacer, text};

use crate::label::panel_translucent;

pub const DEFAULT_OVERVIEW_CARD_SIZE: u32 = 260;
pub const MIN_OVERVIEW_CARD_SIZE: u32 = 160;
pub const MAX_OVERVIEW_CARD_SIZE: u32 = 400;
pub const PROTECTED_PREVIEW_TITLE: &str = "Protected window";
pub const FOCUSED_BADGE_LABEL: &str = "Focused";
pub const MIN_CAPTION_TEXT_CONTRAST: f32 = 4.5;
pub const CAPTION_AA_TARGET_CONTRAST: f32 = 5.5;
pub const CAPTION_TITLE_TARGET_CONTRAST: f32 = 5.8;
pub const MIN_CAPTION_NON_TEXT_CONTRAST: f32 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverviewCardFrameSpec {
    pub cell_size: u32,
    pub selected: bool,
    pub hovered: bool,
    pub stashed: bool,
    pub protected: bool,
    pub suspend_state: StashSuspendState,
}

impl Default for OverviewCardFrameSpec {
    fn default() -> Self {
        Self {
            cell_size: DEFAULT_OVERVIEW_CARD_SIZE,
            selected: false,
            hovered: false,
            stashed: false,
            protected: false,
            suspend_state: StashSuspendState::Active,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompiledOverviewCardFrame {
    pub width: u32,
    pub height: u32,
    pub cache_key: u64,
    pub instances: Vec<Instance>,
}

#[must_use]
pub const fn normalize_card_frame_size(cell_size: u32) -> u32 {
    if cell_size == 0 {
        DEFAULT_OVERVIEW_CARD_SIZE
    } else if cell_size < MIN_OVERVIEW_CARD_SIZE {
        MIN_OVERVIEW_CARD_SIZE
    } else if cell_size > MAX_OVERVIEW_CARD_SIZE {
        MAX_OVERVIEW_CARD_SIZE
    } else {
        cell_size
    }
}

const fn suspend_state_tag(stashed: bool, state: StashSuspendState) -> u32 {
    if !stashed {
        return 0;
    }
    match state {
        StashSuspendState::Active | StashSuspendState::StashedExempt => 1,
        StashSuspendState::WaylandSuspended => 2,
        StashSuspendState::ProcessFrozen => 3,
    }
}

fn srgb_lerp(bg: Color, fg: Color, ratio: f32) -> Color {
    let clamp = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    let to_srgb = |lin: f32| {
        let c = clamp(lin);
        if c <= 0.003_130_8 {
            c * 12.92
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        }
    };
    let to_lin = |s: f32| {
        let c = clamp(s);
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let r = clamp(ratio);
    let mix = |b: f32, f: f32| {
        let bs = to_srgb(b);
        let fs = to_srgb(f);
        to_lin(bs + (fs - bs) * r)
    };
    Color {
        r: mix(bg.r, fg.r),
        g: mix(bg.g, fg.g),
        b: mix(bg.b, fg.b),
        a: 1.0,
    }
}

#[must_use]
pub fn opaque_color(color: Color) -> Color {
    let clamp = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    Color {
        r: clamp(color.r),
        g: clamp(color.g),
        b: clamp(color.b),
        a: 1.0,
    }
}

#[must_use]
pub fn blend_opaque(bg: Color, fg: Color, t: f32) -> Color {
    // Blend in sRGB to match compositor tint perception on linear Rune colors.
    srgb_lerp(bg, fg, t)
}

#[must_use]
pub fn composite_over(fg: Color, bg: Color) -> Color {
    srgb_lerp(bg, fg, fg.a)
}

fn relative_luminance(color: Color) -> f32 {
    let c = opaque_color(color);
    0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b
}

#[must_use]
pub fn contrast_ratio(a: Color, b: Color) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn highest_contrast_candidate(bg: Color, fallback: Color) -> Color {
    [fallback, Color::WHITE, Color::BLACK]
        .into_iter()
        .max_by(|&a, &b| contrast_ratio(a, bg).total_cmp(&contrast_ratio(b, bg)))
        .unwrap_or(fallback)
}

#[must_use]
pub fn readable_foreground(preferred: Color, bg: Color, fallback: Color, min_ratio: f32) -> Color {
    let bg_opaque = opaque_color(bg);
    let pref = composite_over(preferred, bg_opaque);
    if contrast_ratio(pref, bg_opaque) >= min_ratio {
        return pref;
    }
    let fb = composite_over(fallback, bg_opaque);
    (1..=64_u8)
        .map(|step| blend_opaque(pref, fb, f32::from(step) / 64.0))
        .find(|&candidate| contrast_ratio(candidate, bg_opaque) >= min_ratio)
        .unwrap_or_else(|| highest_contrast_candidate(bg_opaque, fb))
}

#[must_use]
pub fn caption_surface_and_border(
    look: &KylverLook,
    selected: bool,
    hovered: bool,
) -> (Color, f32, Color) {
    if selected {
        let bg = blend_opaque(look.bg_elevated, look.accent, 0.14);
        let border = readable_foreground(
            look.border_accent,
            bg,
            look.text_accent,
            MIN_CAPTION_NON_TEXT_CONTRAST,
        );
        (bg, 2.0, border)
    } else if hovered {
        let bg = opaque_color(look.bg_elevated);
        let border = readable_foreground(look.border_base, bg, look.text_base, 1.5);
        (bg, 1.5, border)
    } else {
        (opaque_color(look.bg_raised), 1.0, look.border_subtle)
    }
}

#[must_use]
pub fn caption_text_colors(look: &KylverLook, bg: Color) -> (Color, Color, Color) {
    let extreme = if look.is_light {
        Color::BLACK
    } else {
        Color::WHITE
    };
    // Target extra headroom so 11 px regular AA pixels stay above 4.5:1 across fonts and presets.
    let title_fg =
        readable_foreground(look.text_strong, bg, extreme, CAPTION_TITLE_TARGET_CONTRAST);
    let subtitle_fallback = if contrast_ratio(title_fg, bg) >= CAPTION_AA_TARGET_CONTRAST {
        title_fg
    } else {
        extreme
    };
    let subtitle_fg = readable_foreground(
        look.text_base,
        bg,
        subtitle_fallback,
        CAPTION_AA_TARGET_CONTRAST,
    );
    let focused_fg = readable_foreground(look.text_accent, bg, extreme, CAPTION_AA_TARGET_CONTRAST);
    (title_fg, subtitle_fg, focused_fg)
}

#[must_use]
pub fn protected_preview_surface_and_icon(look: &KylverLook) -> (Color, Color) {
    let bg = blend_opaque(look.bg_base, look.bg_raised, 0.25);
    let icon_fg = readable_foreground(
        look.text_base,
        bg,
        look.text_strong,
        MIN_CAPTION_NON_TEXT_CONTRAST,
    );
    (bg, icon_fg)
}

pub(crate) fn focused_indicator_el(look: &KylverLook, fg: Color, show_text: bool) -> El {
    let base = row()
        .items_center()
        .gap(4.0)
        .shrink()
        .a11y_hidden()
        .child(look.icon_el(IconName::Check, 12.0, fg));
    if !show_text {
        return base;
    }
    base.child(
        text(FOCUSED_BADGE_LABEL)
            .font(
                TextStyle {
                    size: 11.5,
                    weight: 600.0,
                    ..look.kit.ty.small_medium
                }
                .lh(15.0),
            )
            .color(fg),
    )
}

#[must_use]
pub fn overview_card_frame_cache_key(spec: &OverviewCardFrameSpec, theme_revision: u64) -> u64 {
    let size = normalize_card_frame_size(spec.cell_size);
    let flags = u32::from(spec.selected)
        | (u32::from(spec.hovered) << 1)
        | (u32::from(spec.stashed) << 2)
        | (u32::from(spec.protected) << 3);
    let suspend_tag = suspend_state_tag(spec.stashed, spec.suspend_state);

    let mut hasher = Fnv1a::new(b"kylver:overview-card-frame:v2");
    hasher.mix_u32(size);
    hasher.mix_u32(flags);
    hasher.mix_u32(suspend_tag);
    hasher.mix_u64(theme_revision);
    hasher.finish()
}

fn stash_border_color(look: &KylverLook, state: StashSuspendState) -> Color {
    match state {
        StashSuspendState::ProcessFrozen => look.kit.alpha(look.border_accent, 0.50),
        StashSuspendState::WaylandSuspended => look.border_subtle.alpha(0.78),
        StashSuspendState::StashedExempt | StashSuspendState::Active => {
            look.kit.alpha(look.text_success, 0.45)
        }
    }
}

fn card_frame_style(look: &KylverLook, spec: &OverviewCardFrameSpec) -> (Color, f32, Color) {
    let (privacy_bg, _) = protected_preview_surface_and_icon(look);
    let (translucent_bg, border_width, border_color) = if spec.selected {
        let border = readable_foreground(
            look.border_accent,
            privacy_bg,
            look.text_accent,
            MIN_CAPTION_NON_TEXT_CONTRAST,
        );
        (panel_translucent(look.bg_elevated, 0.66), 2.0, border)
    } else if spec.hovered {
        (
            panel_translucent(look.bg_raised, 0.56),
            1.5,
            look.border_subtle.alpha(0.90),
        )
    } else if spec.stashed {
        (
            panel_translucent(look.bg_raised, 0.36),
            1.0,
            stash_border_color(look, spec.suspend_state),
        )
    } else {
        (
            panel_translucent(look.bg_raised, 0.42),
            1.0,
            look.border_subtle.alpha(0.62),
        )
    };
    let bg = if spec.protected {
        privacy_bg
    } else {
        translucent_bg
    };
    (bg, border_width, border_color)
}

pub(crate) fn build_card_frame_el(
    look: &KylverLook,
    spec: &OverviewCardFrameSpec,
    size: u32,
) -> El {
    let side = size as f32;
    let radius = look.round(12.0).min(side * 0.25);
    let (bg_fill, border_width, border_color) = card_frame_style(look, spec);

    let mut card = col()
        .w(side)
        .h(side)
        .radius(radius)
        .clip_rounded(radius)
        .fill(bg_fill)
        .border(border_width, border_color);

    if spec.selected {
        card = card.child(
            el().w_full()
                .h(2.0)
                .fill(look.kit.alpha(look.accent, 0.35))
                .a11y_hidden(),
        );
    }

    if spec.protected {
        let (_, lock_color) = protected_preview_surface_and_icon(look);
        let lock_size = (side * 0.11).clamp(20.0, 32.0);
        let lock_row = row().w_full().center().a11y_hidden().child(look.icon_el(
            IconName::Lock,
            lock_size,
            lock_color,
        ));
        card = card.child(spacer()).child(lock_row).child(spacer());
    } else if spec.stashed {
        card = card.child(spacer());
    }

    if spec.stashed {
        card = card.child(stash_status_bar(look, spec.suspend_state));
    }

    card
}

fn stash_status_bar(look: &KylverLook, state: StashSuspendState) -> El {
    let color = match state {
        StashSuspendState::ProcessFrozen => look.kit.alpha(look.accent, 0.42),
        StashSuspendState::WaylandSuspended => look.border_subtle.alpha(0.55),
        StashSuspendState::StashedExempt | StashSuspendState::Active => {
            look.kit.alpha(look.text_success, 0.45)
        }
    };
    el().w_full().h(2.0).fill(color).a11y_hidden()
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

    const fn finish(self) -> u64 {
        self.state
    }
}
