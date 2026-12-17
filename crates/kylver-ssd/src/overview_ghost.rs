// SPDX-License-Identifier: MIT

//! CPU-side Rune ghost launcher card compiler for global `Mod+O` overview.
//!
//! Renders the uniform `cell_size × cell_size` ghost card displayed at the front of the centered
//! filter row when typing a query yields no strong open-window match while one or more Start Menu
//! desktop applications match strongly:
//! - Translucent glass fill with a distinct double-ring outline (`border_accent` when selected)
//!   communicating "not yet running — press Enter to launch".
//! - Compact `+ Launch` chip pinned in the top-right corner inside the card.
//! - Centered `64×64` fallback `kylver_kit::icons::resolve_app_icon` branded tile / Lucide SVG
//!   icon when `has_external_icon_texture == false`, or a clean transparent `64×64` center slot
//!   when the compositor composites a decoded `.desktop` PNG icon texture above the frame.

use kylver_kit::KylverLook;
use kylver_kit::icons::{self, IconName};
use rune::render::Instance;
use rune::{El, TextStyle, col, el, row, spacer, text};

use crate::label::panel_translucent;
use crate::overview_card::normalize_card_frame_size;

/// Logical side length of the centered ghost launcher icon tile in pixels.
pub const OVERVIEW_GHOST_ICON_SIZE: f32 = 64.0;

/// Declarative specification of a uniform square overview ghost launcher card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewGhostCardSpec {
    /// Logical side length (`cell_size × cell_size`) in pixels (`0` falls back to
    /// [`crate::DEFAULT_OVERVIEW_CARD_SIZE`], clamped to
    /// [`crate::MIN_OVERVIEW_CARD_SIZE`]..=[`crate::MAX_OVERVIEW_CARD_SIZE`]).
    pub cell_size: u32,
    /// Wayland `app_id` / desktop ID used for fallback vector icon resolution.
    pub app_id: String,
    /// Raw `.desktop` `Icon=` name used for fallback vector icon resolution.
    pub icon_name: String,
    /// Localized application display name used for fallback vector icon resolution.
    pub name: String,
    /// Whether this ghost card is the active keyboard/overview selection.
    pub selected: bool,
    /// Whether the pointer is currently hovering this ghost card.
    pub hovered: bool,
    /// When `true`, leaves the centered `64×64` icon area transparent so the compositor can
    /// composite a decoded `.desktop` PNG `wgpu::Texture` directly above the frame.
    pub has_external_icon_texture: bool,
}

impl Default for OverviewGhostCardSpec {
    fn default() -> Self {
        Self {
            cell_size: crate::DEFAULT_OVERVIEW_CARD_SIZE,
            app_id: String::new(),
            icon_name: String::new(),
            name: String::new(),
            selected: false,
            hovered: false,
            has_external_icon_texture: false,
        }
    }
}

/// Compiled Rune GPU instance payload for a uniform square overview ghost launcher card.
#[derive(Debug, Clone)]
pub struct CompiledOverviewGhostCard {
    /// Effective logical width in pixels (equal to [`Self::height`]).
    pub width: u32,
    /// Effective logical height in pixels (equal to [`Self::width`]).
    pub height: u32,
    /// Deterministic 64-bit FNV-1a content hash for skipping redundant GPU redraws.
    pub cache_key: u64,
    /// Direct 128-byte Rune GPU instances referencing the engine's shared glyph
    /// [`rune::text::Atlas`].
    pub instances: Vec<Instance>,
}

/// Computes the deterministic 64-bit FNV-1a cache key for an [`OverviewGhostCardSpec`] at
/// `theme_revision`.
///
/// When `has_external_icon_texture == true`, the compiled Rune chrome does not embed any
/// app-specific fallback icon, so all ghost cards sharing `(cell_size, selected, hovered,
/// theme_revision)` share a single GPU surface.
#[must_use]
pub fn overview_ghost_card_cache_key(spec: &OverviewGhostCardSpec, theme_revision: u64) -> u64 {
    let size = normalize_card_frame_size(spec.cell_size);
    let flags = u32::from(spec.selected)
        | (u32::from(spec.hovered) << 1)
        | (u32::from(spec.has_external_icon_texture) << 2);

    let mut hasher = Fnv1a::new(b"kylver:overview-ghost-card:v1");
    hasher.mix_u32(size);
    hasher.mix_u32(flags);
    if !spec.has_external_icon_texture {
        hasher.mix_str(&spec.app_id);
        hasher.mix_str(&spec.icon_name);
        hasher.mix_str(&spec.name);
    }
    hasher.mix_u64(theme_revision);
    hasher.finish()
}

/// Builds the Rune [`El`] tree for a uniform `size × size` overview ghost launcher card.
pub(crate) fn build_ghost_card_el(
    look: &KylverLook,
    spec: &OverviewGhostCardSpec,
    size: u32,
) -> El {
    let kit = &look.kit;
    let side = size as f32;
    let outer_radius = look.round(12.0).min(side * 0.25);
    let inner_inset = 5.0_f32;
    let inner_radius = (outer_radius - 3.0).max(2.0);

    let (bg_fill, outer_border_w, outer_border_color, inner_border_color) = if spec.selected {
        (
            panel_translucent(look.bg_elevated, 0.56),
            2.0,
            look.border_accent,
            kit.alpha(look.border_accent, 0.42),
        )
    } else if spec.hovered {
        (
            panel_translucent(look.bg_raised, 0.48),
            1.5,
            look.border_subtle.alpha(0.88),
            look.border_subtle.alpha(0.45),
        )
    } else {
        (
            panel_translucent(look.bg_raised, 0.34),
            1.5,
            look.border_subtle.alpha(0.62),
            look.border_subtle.alpha(0.32),
        )
    };

    let launch_chip = build_launch_chip(look, spec);
    let center_slot = build_icon_slot(look, spec, side);
    let header_bar_h = 26.0_f32;
    let top_row = row()
        .w_full()
        .h(header_bar_h)
        .items_center()
        .child(spacer())
        .child(launch_chip);

    let center_row = row().w_full().center().child(center_slot);

    // Mirror the top bar height on the bottom so the 64x64 icon slot sits mathematically centered
    // inside the uniform square cell (matching `OverviewCardGeometry::visual_rect`).
    let bottom_balance = el().w_full().h(header_bar_h).a11y_hidden();

    let inner_ring = col()
        .w_full()
        .grow(1.0)
        .px(8.0)
        .py(8.0)
        .radius(inner_radius)
        .clip_rounded(inner_radius)
        .border(1.0, inner_border_color)
        .child(top_row)
        .child(spacer())
        .child(center_row)
        .child(spacer())
        .child(bottom_balance);

    col()
        .w(side)
        .h(side)
        .px(inner_inset)
        .py(inner_inset)
        .radius(outer_radius)
        .clip_rounded(outer_radius)
        .fill(bg_fill)
        .border(outer_border_w, outer_border_color)
        .child(inner_ring)
}

fn build_launch_chip(look: &KylverLook, spec: &OverviewGhostCardSpec) -> El {
    let kit = &look.kit;
    let (chip_fill, chip_border, chip_fg) = if spec.selected {
        (
            kit.alpha(look.accent, 0.20),
            kit.alpha(look.border_accent, 0.55),
            look.text_accent,
        )
    } else if spec.hovered {
        (
            look.fill.muted,
            look.border_subtle.alpha(0.80),
            look.text_base,
        )
    } else {
        (
            look.fill.muted,
            look.border_subtle.alpha(0.60),
            look.text_muted,
        )
    };

    row()
        .h(22.0)
        .px(8.0)
        .gap(4.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(chip_fill)
        .border(1.0, chip_border)
        .a11y_hidden()
        .child(look.icon_el(IconName::Plus, 11.0, chip_fg))
        .child(
            text("Launch")
                .font(TextStyle {
                    size: 11.0,
                    weight: 600.0,
                    ..kit.ty.small_medium
                })
                .color(chip_fg),
        )
}

fn build_icon_slot(look: &KylverLook, spec: &OverviewGhostCardSpec, side: f32) -> El {
    let icon_side = OVERVIEW_GHOST_ICON_SIZE.min((side - 56.0).max(24.0));
    if spec.has_external_icon_texture {
        // Leave a clean transparent center slot for the compositor's decoded PNG icon quad.
        el().w(icon_side).h(icon_side).a11y_hidden()
    } else {
        build_fallback_ghost_icon(look, spec, icon_side)
    }
}

fn build_fallback_ghost_icon(look: &KylverLook, spec: &OverviewGhostCardSpec, side: f32) -> El {
    let kit = &look.kit;
    let icon_spec = icons::resolve_app_icon(
        &spec.icon_name,
        &spec.app_id,
        &spec.name,
        false,
        false,
        false,
    );
    let tile_radius = look.round(14.0).min(side * 0.30);
    let glyph_px = (side * 0.54).clamp(16.0, 38.0);

    if icon_spec.branded_tile {
        return row()
            .w(side)
            .h(side)
            .center()
            .radius(tile_radius)
            .fill(look.accent)
            .a11y_hidden()
            .child(icons::render_icon(
                icon_spec.art,
                glyph_px,
                kit.c.text_inverse,
            ));
    }

    let (tile_fill, tile_border, icon_color) = if spec.selected {
        (
            kit.alpha(look.accent, 0.22),
            kit.alpha(look.border_accent, 0.50),
            look.text_accent,
        )
    } else if spec.hovered {
        (
            look.fill.tile,
            look.border_subtle.alpha(0.75),
            look.text_strong,
        )
    } else {
        (
            look.fill.tile,
            look.border_subtle.alpha(0.50),
            if icon_spec.name == IconName::AppWindow {
                look.text_muted
            } else {
                look.text_base
            },
        )
    };

    row()
        .w(side)
        .h(side)
        .center()
        .radius(tile_radius)
        .fill(tile_fill)
        .border(1.0, tile_border)
        .a11y_hidden()
        .child(icons::render_icon(icon_spec.art, glyph_px, icon_color))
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
