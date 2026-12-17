// SPDX-License-Identifier: MIT

use super::{BarEdge, LogicalRect, TooltipRequest, compute_tooltip_rect};
use crate::surface::{DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH};

/// Gap between a hovered bar element's rect and the floating tooltip panel.
pub const TOOLTIP_OFFSET_PX: f32 = 6.0;
/// Maximum finite coordinate/dimension accepted by tooltip geometry math so additions and
/// subtractions can never overflow to `f32::INFINITY` or `NaN`.
const MAX_SAFE_TOOLTIP_COORD: f32 = 1_000_000.0;

fn bounded(value: f32, min: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, MAX_SAFE_TOOLTIP_COORD)
    } else {
        fallback
    }
}

fn monitor_extent(value: f32, fallback: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value.min(MAX_SAFE_TOOLTIP_COORD)
    } else {
        fallback
    }
}

pub(super) struct TooltipBounds {
    anchor: LogicalRect,
    width: f32,
    height: f32,
    offset: f32,
    monitor_height: f32,
    max_x: f32,
    max_y: f32,
}

impl TooltipBounds {
    pub(super) fn new(
        anchor: LogicalRect,
        tooltip_size: (f32, f32),
        monitor_size: (f32, f32),
        offset: f32,
    ) -> Self {
        let width = bounded(tooltip_size.0, 24.0, 24.0);
        let height = bounded(tooltip_size.1, 20.0, 20.0);
        let offset = bounded(offset, 0.0, TOOLTIP_OFFSET_PX);
        let monitor_width = monitor_extent(monitor_size.0, DEFAULT_OUTPUT_WIDTH);
        let monitor_height = monitor_extent(monitor_size.1, DEFAULT_OUTPUT_HEIGHT);
        let pad = TOOLTIP_OFFSET_PX;
        Self {
            width,
            height,
            offset,
            monitor_height,
            max_x: (monitor_width - width - pad).max(pad),
            max_y: (monitor_height - height - pad).max(pad),
            anchor: LogicalRect {
                x: bounded(anchor.x, -MAX_SAFE_TOOLTIP_COORD, 0.0),
                y: bounded(anchor.y, -MAX_SAFE_TOOLTIP_COORD, 0.0),
                width: bounded(anchor.width, 0.0, 0.0),
                height: bounded(anchor.height, 0.0, 0.0),
            },
        }
    }

    fn centered_x(&self) -> f32 {
        self.anchor.x + self.anchor.width * 0.5 - self.width * 0.5
    }

    fn centered_y(&self) -> f32 {
        self.anchor.y + self.anchor.height * 0.5 - self.height * 0.5
    }

    pub(super) fn at_edge(&self, edge: BarEdge) -> LogicalRect {
        let anchor = self.anchor;
        let position = match edge {
            BarEdge::Top => (self.centered_x(), anchor.y + anchor.height + self.offset),
            BarEdge::Bottom => (self.centered_x(), anchor.y - self.offset - self.height),
            BarEdge::Left => (anchor.x + anchor.width + self.offset, self.centered_y()),
            BarEdge::Right => (anchor.x - self.offset - self.width, self.centered_y()),
        };
        self.clamped_rect(position)
    }

    fn for_panel(&self) -> LogicalRect {
        let x = self.centered_x();
        let below_y = self.anchor.y + self.anchor.height + self.offset;
        let y = if below_y + self.height <= self.monitor_height - TOOLTIP_OFFSET_PX {
            below_y
        } else {
            self.anchor.y - self.offset - self.height
        };
        self.clamped_rect((x, y))
    }

    fn clamped_rect(&self, (x, y): (f32, f32)) -> LogicalRect {
        LogicalRect {
            x: clamp_finite_coord(x, self.max_x),
            y: clamp_finite_coord(y, self.max_y),
            width: self.width,
            height: self.height,
        }
    }
}

#[inline]
fn clamp_finite_coord(raw: f32, max_bound: f32) -> f32 {
    if raw.is_finite() {
        raw.round().clamp(TOOLTIP_OFFSET_PX, max_bound)
    } else {
        TOOLTIP_OFFSET_PX
    }
}

/// Computes the clamped floating tooltip rectangle for a panel control (below by default, flipping
/// above near the bottom edge of `monitor_size`).
#[must_use]
pub fn compute_panel_tooltip_rect(
    anchor_rect: LogicalRect,
    tooltip_size: (f32, f32),
    monitor_size: (f32, f32),
    offset: f32,
) -> LogicalRect {
    TooltipBounds::new(anchor_rect, tooltip_size, monitor_size, offset).for_panel()
}

/// Computes the output-local tooltip rectangle for a [`TooltipRequest`].
#[must_use]
pub fn compute_request_tooltip_rect(
    req: &TooltipRequest,
    tooltip_size: (f32, f32),
    offset: f32,
) -> LogicalRect {
    if req.is_panel {
        compute_panel_tooltip_rect(req.anchor_rect, tooltip_size, req.monitor_size, offset)
    } else {
        compute_tooltip_rect(
            req.anchor_rect,
            tooltip_size,
            req.bar_edge,
            req.monitor_size,
            offset,
        )
    }
}
