// SPDX-License-Identifier: MIT

use super::{BarEdge, LogicalRect};
use crate::surface::{DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH};

fn nonnegative(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

/// Outward shadow/glow bleed padding (in logical pixels) around a bar strip.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BarBleedInsets {
    /// Bleed facing inward toward the desktop workspace.
    pub inward: f32,
    /// Bleed facing outward toward the screen edge.
    pub outer: f32,
    /// Symmetric bleed along both ends of the bar's main axis.
    pub side: f32,
}

/// Computes `(inward, outer, side)` shadow/glow bleed padding for a bar on `edge`.
#[must_use]
pub fn compute_bar_bleed_insets(
    edge: BarEdge,
    monitor_size: (f32, f32),
    floating_margins: Option<(f32, f32)>,
    shadow_bleed: f32,
) -> BarBleedInsets {
    let bleed = nonnegative(shadow_bleed);
    if bleed <= 0.0 {
        return BarBleedInsets::default();
    }
    let Some((fx_raw, fy_raw)) = floating_margins else {
        return BarBleedInsets {
            inward: bleed,
            outer: 0.0,
            side: 0.0,
        };
    };
    let fx = nonnegative(fx_raw);
    let fy = nonnegative(fy_raw);
    let mon_w = if monitor_size.0.is_finite() && monitor_size.0 >= 320.0 {
        monitor_size.0
    } else {
        DEFAULT_OUTPUT_WIDTH
    };
    let mon_h = if monitor_size.1.is_finite() && monitor_size.1 >= 240.0 {
        monitor_size.1
    } else {
        DEFAULT_OUTPUT_HEIGHT
    };

    match edge {
        BarEdge::Top | BarEdge::Bottom => {
            let bar_w = (mon_w - 2.0 * fx).max(320.0).min(mon_w);
            let avail_side = ((mon_w - bar_w) * 0.5).max(0.0);
            BarBleedInsets {
                inward: bleed,
                outer: bleed.min(fy),
                side: bleed.min(avail_side),
            }
        }
        BarEdge::Left | BarEdge::Right => {
            let bar_h = (mon_h - 2.0 * fy).max(240.0).min(mon_h);
            let avail_side = ((mon_h - bar_h) * 0.5).max(0.0);
            BarBleedInsets {
                inward: bleed,
                outer: bleed.min(fx),
                side: bleed.min(avail_side),
            }
        }
    }
}

/// Expands a bar's visible output-local [`LogicalRect`] (`base_rect`) to include transparent
/// shadow/glow bleed margins (`insets`) clamped within `output_size`.
#[must_use]
pub fn expand_bar_rect_with_bleed(
    edge: BarEdge,
    base_rect: LogicalRect,
    output_size: (f32, f32),
    insets: BarBleedInsets,
) -> LogicalRect {
    let inward = nonnegative(insets.inward);
    let outer = nonnegative(insets.outer);
    let side = nonnegative(insets.side);
    if [inward, outer, side].into_iter().all(|value| value <= 0.0) {
        return base_rect;
    }

    let mon_w = if output_size.0.is_finite() && output_size.0 >= 1.0 {
        output_size.0
    } else {
        DEFAULT_OUTPUT_WIDTH
    };
    let mon_h = if output_size.1.is_finite() && output_size.1 >= 1.0 {
        output_size.1
    } else {
        DEFAULT_OUTPUT_HEIGHT
    };

    let (left, top) = match edge {
        BarEdge::Top => (side, outer),
        BarEdge::Bottom => (side, inward),
        BarEdge::Left => (outer, side),
        BarEdge::Right => (inward, side),
    };
    let x = (base_rect.x - left).max(0.0);
    let y = (base_rect.y - top).max(0.0);
    let (width, height) = if edge.is_horizontal() {
        (
            base_rect.width + 2.0 * side,
            base_rect.height + outer + inward,
        )
    } else {
        (
            base_rect.width + outer + inward,
            base_rect.height + 2.0 * side,
        )
    };
    LogicalRect {
        x,
        y,
        width: width.min((mon_w - x).max(1.0)),
        height: height.min((mon_h - y).max(1.0)),
    }
}

/// Computes the surface-local [`LogicalRect`] of the visible bar chrome inside a surface expanded
/// via [`expand_bar_rect_with_bleed`] so `wl_surface.set_input_region` restricts pointer input
/// strictly to the bar pill while transparent shadow/glow bleed remains click-through.
#[must_use]
pub fn bar_chrome_local_rect(
    edge: BarEdge,
    base_rect: LogicalRect,
    output_size: (f32, f32),
    insets: BarBleedInsets,
) -> LogicalRect {
    let expanded = expand_bar_rect_with_bleed(edge, base_rect, output_size, insets);
    LogicalRect {
        x: (base_rect.x - expanded.x).max(0.0),
        y: (base_rect.y - expanded.y).max(0.0),
        width: base_rect.width.max(1.0),
        height: base_rect.height.max(1.0),
    }
}
