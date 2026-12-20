// SPDX-License-Identifier: MIT

//! CPU-side Rune uniform-square overview card frame compiler helpers.
//!
//! Renders the uniform `cell_size × cell_size` square card slot backdrop rendered behind every
//! aspect-fit window preview in global `Mod+O` overview, with subtle state-specific border and
//! fill treatments for normal, hovered, selected, and stashed cards (while crisp text status
//! badges render unoccluded in the underneath label pill).
//!
//! Because every card in the overview grid shares the exact same `cell_size`, all cards with
//! identical `(cell_size, selected, hovered, stashed, suspend_state, theme_revision)` share a
//! single deterministic 64-bit FNV-1a cache key and a single compiled GPU surface.

use kylver_core::StashSuspendState;
use kylver_kit::KylverLook;
use rune::render::Instance;
use rune::{El, col, el, spacer};

use crate::label::panel_translucent;

/// Default uniform square card side length in logical pixels.
pub const DEFAULT_OVERVIEW_CARD_SIZE: u32 = 260;
/// Minimum clamped uniform square card side length in logical pixels.
pub const MIN_OVERVIEW_CARD_SIZE: u32 = 160;
/// Maximum clamped uniform square card side length in logical pixels.
pub const MAX_OVERVIEW_CARD_SIZE: u32 = 400;

/// Declarative specification of a uniform square overview card frame backdrop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverviewCardFrameSpec {
    /// Logical side length (`cell_size × cell_size`) in pixels (`0` falls back to
    /// [`DEFAULT_OVERVIEW_CARD_SIZE`], clamped to
    /// [`MIN_OVERVIEW_CARD_SIZE`]..=[`MAX_OVERVIEW_CARD_SIZE`]).
    pub cell_size: u32,
    /// Whether this card is the active keyboard/overview selection.
    pub selected: bool,
    /// Whether the pointer is currently hovering this card.
    pub hovered: bool,
    /// Whether this card represents a window in the hidden Window Stash.
    pub stashed: bool,
    /// Effective suspension state mirrored for stashed windows (ignored when `stashed == false`).
    pub suspend_state: StashSuspendState,
}

impl Default for OverviewCardFrameSpec {
    fn default() -> Self {
        Self {
            cell_size: DEFAULT_OVERVIEW_CARD_SIZE,
            selected: false,
            hovered: false,
            stashed: false,
            suspend_state: StashSuspendState::Active,
        }
    }
}

/// Compiled Rune GPU instance payload for a uniform square overview card frame.
#[derive(Debug, Clone)]
pub struct CompiledOverviewCardFrame {
    /// Effective logical width in pixels (equal to [`Self::height`]).
    pub width: u32,
    /// Effective logical height in pixels (equal to [`Self::width`]).
    pub height: u32,
    /// Deterministic 64-bit FNV-1a content hash shared by all identical card frame variants.
    pub cache_key: u64,
    /// Direct 128-byte Rune GPU instances referencing the engine's shared glyph
    /// [`rune::text::Atlas`].
    pub instances: Vec<Instance>,
}

/// Normalizes a requested square card side length into
/// `[MIN_OVERVIEW_CARD_SIZE, MAX_OVERVIEW_CARD_SIZE]`, mapping `0` to
/// [`DEFAULT_OVERVIEW_CARD_SIZE`].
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

/// Computes the deterministic 64-bit FNV-1a cache key for an [`OverviewCardFrameSpec`] at
/// `theme_revision` so all cards sharing `(cell_size, selected, hovered, stashed, suspend_state,
/// theme_revision)` map to the exact same compiled surface.
#[must_use]
pub fn overview_card_frame_cache_key(spec: &OverviewCardFrameSpec, theme_revision: u64) -> u64 {
    let size = normalize_card_frame_size(spec.cell_size);
    let flags =
        u32::from(spec.selected) | (u32::from(spec.hovered) << 1) | (u32::from(spec.stashed) << 2);
    let suspend_tag = suspend_state_tag(spec.stashed, spec.suspend_state);

    let mut hasher = Fnv1a::new(b"kylver:overview-card-frame:v1");
    hasher.mix_u32(size);
    hasher.mix_u32(flags);
    hasher.mix_u32(suspend_tag);
    hasher.mix_u64(theme_revision);
    hasher.finish()
}

/// Builds the Rune [`El`] tree for a uniform `size × size` square overview card frame backdrop.
///
/// Stashed cards receive a subtle state-specific border & bottom accent tint (keeping the frame
/// cleanly behind all aspect ratios without occluding text; the textual `Frozen`/`Suspended`/
/// `Active` chip renders unoccluded inside the underneath label pill).
pub(crate) fn build_card_frame_el(
    look: &KylverLook,
    spec: &OverviewCardFrameSpec,
    size: u32,
) -> El {
    let kit = &look.kit;
    let side = size as f32;
    let radius = look.round(12.0).min(side * 0.25);

    let (bg_fill, border_width, border_color) = if spec.selected {
        (
            panel_translucent(look.bg_elevated, 0.66),
            2.0,
            look.border_accent,
        )
    } else if spec.hovered {
        (
            panel_translucent(look.bg_raised, 0.56),
            1.5,
            look.border_subtle.alpha(0.90),
        )
    } else if spec.stashed {
        let stash_border = match spec.suspend_state {
            StashSuspendState::ProcessFrozen => kit.alpha(look.border_accent, 0.50),
            StashSuspendState::WaylandSuspended => look.border_subtle.alpha(0.78),
            StashSuspendState::StashedExempt | StashSuspendState::Active => {
                kit.alpha(look.text_success, 0.45)
            }
        };
        (panel_translucent(look.bg_raised, 0.36), 1.0, stash_border)
    } else {
        (
            panel_translucent(look.bg_raised, 0.42),
            1.0,
            look.border_subtle.alpha(0.62),
        )
    };

    let mut card = col()
        .w(side)
        .h(side)
        .radius(radius)
        .clip_rounded(radius)
        .fill(bg_fill)
        .border(border_width, border_color);

    if spec.selected {
        // Subtle top-edge accent sheen inside the selected square frame.
        card = card.child(
            el().w_full()
                .h(2.0)
                .fill(kit.alpha(look.accent, 0.35))
                .a11y_hidden(),
        );
    }

    if spec.stashed {
        let bar = stash_status_bar(look, spec.suspend_state);
        card = card.child(spacer()).child(bar);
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
