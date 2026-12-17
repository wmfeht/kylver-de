// SPDX-License-Identifier: MIT

//! Core compositor geometry, workspace count bounds, window pose transforms, and size hints.

use crate::layout_contract::TabStripSpec;
use crate::{MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH};

/// Minimum configurable number of persistent workspace slots.
pub const MIN_WORKSPACE_COUNT: u32 = 1;
/// Maximum configurable number of persistent workspace slots.
pub const MAX_WORKSPACE_COUNT: u32 = 10;
/// Default number of persistent workspace slots shown in workspace strips and summaries.
pub const DEFAULT_WORKSPACE_COUNT: u32 = 5;

/// Clamps a configured workspace count into [`MIN_WORKSPACE_COUNT`]..=[`MAX_WORKSPACE_COUNT`]
/// (`1..=10`).
#[must_use]
pub const fn clamp_workspace_count(count: u32) -> u32 {
    if count < MIN_WORKSPACE_COUNT {
        MIN_WORKSPACE_COUNT
    } else if count > MAX_WORKSPACE_COUNT {
        MAX_WORKSPACE_COUNT
    } else {
        count
    }
}

/// Unique compositor-assigned identifier for a managed toplevel window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WindowId(pub u64);

/// Logical rectangle in compositor output coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    /// Left X coordinate in logical pixels.
    pub x: f32,
    /// Top Y coordinate in logical pixels.
    pub y: f32,
    /// Width in logical pixels.
    pub width: f32,
    /// Height in logical pixels.
    pub height: f32,
}

impl Rect {
    /// Creates a new logical rectangle.
    #[must_use]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Returns `true` if logical point `(px, py)` lies within this rectangle.
    #[must_use]
    pub fn contains(&self, px: f32, py: f32) -> bool {
        let in_x = px >= self.x && px < self.x + self.width;
        let in_y = py >= self.y && py < self.y + self.height;
        in_x && in_y
    }

    /// Returns `true` if window-local coordinates `(local_x, local_y)` lie within `[0, width) x [0, height)`.
    #[must_use]
    fn contains_local(&self, local_x: f32, local_y: f32) -> bool {
        let in_x = local_x >= 0.0 && local_x < self.width;
        let in_y = local_y >= 0.0 && local_y < self.height;
        in_x && in_y
    }
}

/// Integer logical size (used for Wayland `xdg_toplevel::configure` and committed buffers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Size {
    /// Width in logical pixels.
    pub width: i32,
    /// Height in logical pixels.
    pub height: i32,
}

impl Size {
    /// Creates a new integer logical size.
    #[must_use]
    pub const fn new(width: i32, height: i32) -> Self {
        Self { width, height }
    }
}

/// Normalized `[0.0, 1.0]` transform anchor inside a window's rect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Anchor {
    /// Horizontal anchor (`0.0` = left edge, `0.5` = center, `1.0` = right edge).
    pub x: f32,
    /// Vertical anchor (`0.0` = top edge, `0.5` = center, `1.0` = bottom edge).
    pub y: f32,
}

impl Default for Anchor {
    fn default() -> Self {
        Self { x: 0.5, y: 0.5 }
    }
}

/// Layout-aware server-side decoration style emitted alongside a [`WindowPose`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DecorationStyle {
    /// No server-side chrome (e.g. fullscreen or CSD override).
    None,
    /// Minimal 1px border for tiled containers.
    #[default]
    TilingBorder,
    /// Tab strip for stacked/tabbed containers.
    TabStrip,
    /// Full titlebar chrome for floating windows.
    FloatingTitlebar,
}

/// Transform-rich visual pose emitted by layout engines and reconciled by springs.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowPose {
    /// Target logical bounds.
    pub rect: Rect,
    /// Uniform visual scale applied in the GPU transform pass without client reflow.
    pub scale: f32,
    /// Normalized anchor point for scaling/expansion.
    pub anchor: Anchor,
    /// Clockwise rotation in radians.
    pub rotation: f32,
    /// Stacking order (higher renders on top).
    pub z_index: i32,
    /// Visual opacity in `[0.0, 1.0]`.
    pub opacity: f32,
    /// Layout-aware decoration hint.
    pub decorations: DecorationStyle,
    /// When `true`, skips rendering and hit-testing without resizing the client (e.g. inactive tab).
    pub hidden: bool,
    /// When `false`, suppresses pointer hover-to-focus on this window (e.g. partially visible
    /// edge columns in scrollable layouts).
    pub hover_focusable: bool,
    /// Optional tab indicator strip metadata rendered by server-side decorations.
    pub tab_strip: Option<TabStripSpec>,
}

impl Default for WindowPose {
    fn default() -> Self {
        Self {
            rect: Rect::default(),
            scale: 1.0,
            anchor: Anchor::default(),
            rotation: 0.0,
            z_index: 0,
            opacity: 1.0,
            decorations: DecorationStyle::TilingBorder,
            hidden: false,
            hover_focusable: true,
            tab_strip: None,
        }
    }
}

impl WindowPose {
    /// Returns `true` when the pose is visible and has a non-degenerate scale for hit-testing.
    #[must_use]
    fn is_hittable(&self) -> bool {
        !self.hidden && self.scale > f32::EPSILON && self.opacity > 0.0
    }

    /// Maps a compositor-space point into window-local coordinates using the inverse pose
    /// transform. Returns `None` if the window is hidden or the point falls outside its logical rect.
    #[must_use]
    pub fn hit_test_local(&self, px: f32, py: f32) -> Option<(f32, f32)> {
        if !self.is_hittable() {
            return None;
        }
        let anchor_offset_x = self.rect.width * self.anchor.x;
        let anchor_offset_y = self.rect.height * self.anchor.y;
        let dx = px - (self.rect.x + anchor_offset_x);
        let dy = py - (self.rect.y + anchor_offset_y);

        let (sin_r, cos_r) = (-self.rotation).sin_cos();
        let unrotated_x = dx * cos_r - dy * sin_r;
        let unrotated_y = dx * sin_r + dy * cos_r;

        let local_x = unrotated_x / self.scale + anchor_offset_x;
        let local_y = unrotated_y / self.scale + anchor_offset_y;

        if self.rect.contains_local(local_x, local_y) {
            Some((local_x, local_y))
        } else {
            None
        }
    }
}

/// Outer-frame size constraints for a managed window (client content `min_size` / `max_size`
/// expanded by any active SSD chrome insets). A value of `0` on any field means unconstrained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WindowSizeHints {
    /// Minimum outer frame width in logical pixels (`0` = unconstrained).
    pub min_width: i32,
    /// Minimum outer frame height in logical pixels (`0` = unconstrained).
    pub min_height: i32,
    /// Maximum outer frame width in logical pixels (`0` = unconstrained).
    pub max_width: i32,
    /// Maximum outer frame height in logical pixels (`0` = unconstrained).
    pub max_height: i32,
}

const fn normalize_axis_bounds(raw_min: i32, raw_max: i32) -> (i32, i32) {
    let min_v = if raw_min > 0 { raw_min } else { 0 };
    let max_v = if raw_max > 0 { raw_max } else { 0 };
    if max_v > 0 && min_v > max_v {
        (min_v, min_v)
    } else {
        (min_v, max_v)
    }
}

impl WindowSizeHints {
    /// Unconstrained size hints (`0` on all axes).
    pub const UNCONSTRAINED: Self = Self {
        min_width: 0,
        min_height: 0,
        max_width: 0,
        max_height: 0,
    };

    /// Sanitizes raw outer-frame hints:
    /// - Negative values become `0` (unconstrained).
    /// - When both `min > 0` and `max > 0` with `min > max`, `max` is raised to `min` so bounds
    ///   never invert.
    #[must_use]
    pub const fn normalized(self) -> Self {
        let (min_width, max_width) = normalize_axis_bounds(self.min_width, self.max_width);
        let (min_height, max_height) = normalize_axis_bounds(self.min_height, self.max_height);
        Self {
            min_width,
            min_height,
            max_width,
            max_height,
        }
    }

    /// Returns `true` when width is fixed (`min_width > 0 && min_width == max_width`).
    #[must_use]
    pub const fn is_fixed_width(self) -> bool {
        let h = self.normalized();
        h.min_width > 0 && h.min_width == h.max_width
    }

    /// Returns `true` when height is fixed (`min_height > 0 && min_height == max_height`).
    #[must_use]
    pub const fn is_fixed_height(self) -> bool {
        let h = self.normalized();
        h.min_height > 0 && h.min_height == h.max_height
    }

    /// Returns `true` when both width and height are fixed (`min == max > 0` on both axes).
    #[must_use]
    pub const fn is_fixed_size(self) -> bool {
        self.is_fixed_width() && self.is_fixed_height()
    }

    /// Clamps a candidate floating width against `[effective_min, effective_max]`, floored by
    /// [`MIN_WINDOW_WIDTH`] unless `max_width` is explicitly smaller than [`MIN_WINDOW_WIDTH`].
    #[must_use]
    pub fn clamp_floating_width(self, candidate: f32) -> f32 {
        let h = self.normalized();
        clamp_axis_floating(candidate, h.min_width, h.max_width, MIN_WINDOW_WIDTH)
    }

    /// Clamps a candidate floating height against `[effective_min, effective_max]`, floored by
    /// [`MIN_WINDOW_HEIGHT`] unless `max_height` is explicitly smaller than [`MIN_WINDOW_HEIGHT`].
    #[must_use]
    pub fn clamp_floating_height(self, candidate: f32) -> f32 {
        let h = self.normalized();
        clamp_axis_floating(candidate, h.min_height, h.max_height, MIN_WINDOW_HEIGHT)
    }
}

fn clamp_axis_floating(candidate: f32, min_px: i32, max_px: i32, core_min: f32) -> f32 {
    if min_px > 0 && min_px == max_px {
        return min_px as f32;
    }
    if max_px <= 0 {
        let lo = if min_px > 0 {
            (min_px as f32).max(core_min)
        } else {
            core_min
        };
        return candidate.max(lo);
    }
    let hi = (max_px as f32).max(1.0);
    let lo = compute_bounded_axis_min(min_px, hi, core_min);
    candidate.clamp(lo, hi)
}

fn compute_bounded_axis_min(min_px: i32, hi: f32, core_min: f32) -> f32 {
    if min_px <= 0 {
        return core_min.min(hi);
    }
    if hi < core_min {
        (min_px as f32).min(hi)
    } else {
        (min_px as f32).max(core_min).min(hi)
    }
}
