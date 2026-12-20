// SPDX-License-Identifier: MIT

//! Niri-style tabbed-column indicator strip compiler and pointer hit-tester.
//!
//! Compiles a [`kylver_core::TabStripSpec`] into sleek rounded capsule [`rune::render::Instance`]
//! segments (`KIND_RECT`) positioned along the configured window edge (`Left`, `Right`, `Top`, or
//! `Bottom`, inside or outside the column rect) alongside window-relative [`kylver_core::Rect`]
//! hit-test regions so clicks switch tabs directly.

use kylver_core::{Rect, TabEntrySpec, TabPosition, TabStripSpec, WindowId};
use kylver_kit::KylverLook;
use rune::render::{Instance, KIND_RECT, NO_CLIP};

/// Cross-axis capsule thickness in logical pixels.
pub const TAB_BAR_THICKNESS_PX: u32 = 4;
/// Spacing between adjacent tab capsules in logical pixels.
pub const TAB_SEGMENT_GAP_PX: f32 = 4.0;
/// Distance between the window edge and the tab indicator bar in logical pixels.
pub const TAB_EDGE_OFFSET_PX: i32 = 5;
/// Default fraction of the window edge spanned by the centered tab indicator strip.
pub const TAB_TOTAL_PROPORTION: f32 = 0.5;
/// Anti-aliasing surface padding in logical pixels on every side of the capsule strip.
const AA_PAD_PX: u32 = 1;
/// Minimum per-segment main-axis length before clamping to the available window edge.
const MIN_SEGMENT_LEN_PX: f32 = 12.0;
/// Opacity applied to inactive non-urgent tab capsules.
const INACTIVE_TAB_OPACITY: f32 = 0.50;

/// Compiled Rune GPU payload and click hit-test geometry for a tabbed column's indicator strip.
#[derive(Debug, Clone)]
pub struct CompiledTabIndicator {
    /// Target decoration texture width in logical pixels.
    pub width: u32,
    /// Target decoration texture height in logical pixels.
    pub height: u32,
    /// Horizontal offset relative to the window's `clip_rect` top-left (may be negative when
    /// rendered outside the left edge).
    pub offset_x: i32,
    /// Vertical offset relative to the window's `clip_rect` top-left (may be negative when
    /// rendered outside the top edge).
    pub offset_y: i32,
    /// Deterministic 64-bit content hash for zero-redraw GPU surface caching.
    pub cache_key: u64,
    /// Direct 128-byte Rune `KIND_RECT` capsule instances ready for `DecorationRenderHost`.
    pub instances: Vec<Instance>,
    /// Per-tab hit-test rectangles relative to the window's `clip_rect` top-left.
    pub segments: Vec<(WindowId, Rect)>,
}

/// Compiles a [`TabStripSpec`] for a window of pixel size `(window_w, window_h)` using `look` at
/// `theme_revision`.
///
/// Returns `None` if `spec.tabs` is empty or either window dimension is zero.
#[must_use]
pub fn compile_tab_indicator(
    spec: &TabStripSpec,
    window_w: u32,
    window_h: u32,
    look: &KylverLook,
    theme_revision: u64,
) -> Option<CompiledTabIndicator> {
    if spec.tabs.is_empty() {
        return None;
    }
    if window_w == 0 || window_h == 0 {
        return None;
    }

    let axes = match spec.position {
        TabPosition::Left | TabPosition::Right => StripAxes {
            edge: window_h,
            cross: window_w,
            vertical: true,
        },
        TabPosition::Top | TabPosition::Bottom => StripAxes {
            edge: window_w,
            cross: window_h,
            vertical: false,
        },
    };
    let tab_count = spec.tabs.len();
    let span = axes.span(tab_count);
    let surface = StripSurface::new(spec, &axes, span);
    let layout = SegmentLayout::new(span, spec, &axes);
    let mut instances = Vec::with_capacity(tab_count);
    let mut segments = Vec::with_capacity(tab_count);

    for (idx, tab) in spec.tabs.iter().enumerate() {
        let instance = layout.capsule(idx, tab, look);
        let hit_rect = surface.window_rect(instance.rect);
        instances.push(instance);
        segments.push((tab.id, hit_rect));
    }

    let cache_key = hash_tab_indicator(spec, &surface, theme_revision, &instances);
    Some(CompiledTabIndicator {
        width: surface.width,
        height: surface.height,
        offset_x: surface.offset_x,
        offset_y: surface.offset_y,
        cache_key,
        instances,
        segments,
    })
}

struct StripAxes {
    edge: u32,
    cross: u32,
    vertical: bool,
}

impl StripAxes {
    fn span(&self, tab_count: usize) -> u32 {
        let desired_span = (self.edge as f32 * TAB_TOTAL_PROPORTION).round();
        let min_needed = (tab_count as f32 * MIN_SEGMENT_LEN_PX
            + (tab_count.saturating_sub(1) as f32) * TAB_SEGMENT_GAP_PX)
            .round();
        let max_span = (self.edge as f32 - 8.0).max(4.0);
        (desired_span.max(min_needed).min(max_span).max(4.0).round() as u32).max(1)
    }
}

struct StripSurface {
    width: u32,
    height: u32,
    offset_x: i32,
    offset_y: i32,
}

impl StripSurface {
    fn new(spec: &TabStripSpec, axes: &StripAxes, span: u32) -> Self {
        let breadth = TAB_BAR_THICKNESS_PX + AA_PAD_PX * 2;
        let length = span + AA_PAD_PX * 2;
        let main_start = (i32::try_from(axes.edge).unwrap_or(i32::MAX)
            - i32::try_from(span).unwrap_or(i32::MAX))
            / 2;
        let thickness = TAB_BAR_THICKNESS_PX as i32;
        let far_edge = i32::try_from(axes.cross).unwrap_or(i32::MAX);
        let cross_start = match (spec.position, spec.place_within_column) {
            (TabPosition::Left | TabPosition::Top, true) => TAB_EDGE_OFFSET_PX,
            (TabPosition::Left | TabPosition::Top, false) => -(TAB_EDGE_OFFSET_PX + thickness),
            (TabPosition::Right | TabPosition::Bottom, true) => {
                far_edge - TAB_EDGE_OFFSET_PX - thickness
            }
            (TabPosition::Right | TabPosition::Bottom, false) => far_edge + TAB_EDGE_OFFSET_PX,
        };
        let main = main_start - AA_PAD_PX as i32;
        let cross = cross_start - AA_PAD_PX as i32;
        if axes.vertical {
            Self {
                width: breadth,
                height: length,
                offset_x: cross,
                offset_y: main,
            }
        } else {
            Self {
                width: length,
                height: breadth,
                offset_x: main,
                offset_y: cross,
            }
        }
    }

    fn window_rect(&self, rect: [f32; 4]) -> Rect {
        Rect::new(
            self.offset_x as f32 + rect[0],
            self.offset_y as f32 + rect[1],
            rect[2],
            rect[3],
        )
    }
}

struct SegmentLayout {
    span: f32,
    length: f32,
    gap: f32,
    vertical: bool,
}

impl SegmentLayout {
    fn new(span: u32, spec: &TabStripSpec, axes: &StripAxes) -> Self {
        let tab_count = spec.tabs.len();
        let span = span as f32;
        let gaps_count = tab_count.saturating_sub(1) as f32;
        let gap = if tab_count > 1 {
            ((span - tab_count as f32 * 2.0) / gaps_count).clamp(0.0, TAB_SEGMENT_GAP_PX)
        } else {
            0.0
        };
        let length = ((span - gaps_count * gap) / tab_count as f32).max(0.0);
        Self {
            span,
            length,
            gap,
            vertical: axes.vertical,
        }
    }

    fn capsule(&self, idx: usize, tab: &TabEntrySpec, look: &KylverLook) -> Instance {
        let thickness_f = TAB_BAR_THICKNESS_PX as f32;
        let pad_f = AA_PAD_PX as f32;
        let seg_offset = (idx as f32 * (self.length + self.gap)).min(self.span);
        let seg_end = (seg_offset + self.length).min(self.span);
        let clamped_len = (seg_end - seg_offset).max(0.0);
        let radius = (thickness_f * 0.5).min(clamped_len * 0.5);
        let rect = if self.vertical {
            [pad_f, pad_f + seg_offset, thickness_f, clamped_len]
        } else {
            [pad_f + seg_offset, pad_f, clamped_len, thickness_f]
        };

        let fill = if tab.active {
            look.border_accent.premul_srgb(1.0)
        } else if tab.urgent {
            look.border_danger.premul_srgb(1.0)
        } else {
            look.text_muted.premul_srgb(INACTIVE_TAB_OPACITY)
        };

        Instance {
            rect,
            radii: [radius; 4],
            fill,
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.5, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        }
    }
}

/// Hit-tests a window-local pointer coordinate `(local_x, local_y)` (relative to the window's
/// `clip_rect` top-left) against `compiled.segments`, returning the clicked tab's [`WindowId`].
#[must_use]
pub fn hit_test_tab_segment(
    compiled: &CompiledTabIndicator,
    local_x: f32,
    local_y: f32,
) -> Option<WindowId> {
    if !local_x.is_finite() || !local_y.is_finite() {
        return None;
    }
    compiled
        .segments
        .iter()
        .find(|(_, rect)| rect.contains(local_x, local_y))
        .map(|(id, _)| *id)
}

fn hash_tab_indicator(
    spec: &TabStripSpec,
    surface: &StripSurface,
    theme_revision: u64,
    instances: &[Instance],
) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix_bytes = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    let mix_u32 = |h: &mut u64, v: u32| mix_bytes(h, &v.to_le_bytes());
    let mix_i32 = |h: &mut u64, v: i32| mix_bytes(h, &v.to_le_bytes());
    let mix_u64 = |h: &mut u64, v: u64| mix_bytes(h, &v.to_le_bytes());

    mix_u32(
        &mut h,
        match spec.position {
            TabPosition::Left => 0,
            TabPosition::Right => 1,
            TabPosition::Top => 2,
            TabPosition::Bottom => 3,
        },
    );
    mix_u32(&mut h, u32::from(spec.place_within_column));
    mix_u32(&mut h, surface.width);
    mix_u32(&mut h, surface.height);
    mix_i32(&mut h, surface.offset_x);
    mix_i32(&mut h, surface.offset_y);
    mix_u64(&mut h, theme_revision);
    let inst_bytes: &[u8] = bytemuck::cast_slice(instances);
    mix_bytes(&mut h, inst_bytes);
    h
}
