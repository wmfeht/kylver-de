// SPDX-License-Identifier: MIT

use super::{
    BROWSE_TARGET_HEIGHT, COMPACT_WIDTH_THRESHOLD, SHELF_BOTTOM_INSET, SHELF_COLUMNS,
    SHELF_FOOTER_HEIGHT, SHELF_GAP, SHELF_HEADER_HEIGHT, SHELF_HEADING_HEIGHT,
    SHELF_ONE_ROW_HEIGHT, SHELF_TILE_HEIGHT, SHELF_TWO_ROW_HEIGHT, SHELF_WIDTH,
};

pub const PANEL_BOTTOM_MARGIN: f32 = 8.0;

fn finite_at_least(value: f32, min: f32) -> f32 {
    if value.is_finite() {
        value.max(min)
    } else {
        min
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PanelAnchor {
    pub viewport_h: f32,
    pub top_inset: f32,
}

impl PanelAnchor {
    #[must_use]
    pub fn new(viewport_h: f32, top_inset: f32) -> Self {
        Self {
            viewport_h,
            top_inset: finite_at_least(top_inset, 0.0),
        }
    }

    #[must_use]
    pub fn top_for_height(self, initial_height: f32) -> f32 {
        if !self.has_valid_height() {
            return self.top_inset;
        }
        let init_h = if initial_height.is_finite() {
            initial_height.max(0.0)
        } else {
            SHELF_ONE_ROW_HEIGHT
        };
        let usable = (self.viewport_h - self.top_inset - PANEL_BOTTOM_MARGIN).max(0.0);
        let top_gap = ((usable - init_h).max(0.0) * 0.5).round();
        self.top_inset + top_gap
    }

    #[must_use]
    pub fn top(self) -> f32 {
        self.top_for_height(SHELF_TWO_ROW_HEIGHT)
    }

    #[must_use]
    pub fn max_height_from(self, anchor_top: f32) -> f32 {
        if !self.has_valid_height() {
            return BROWSE_TARGET_HEIGHT;
        }
        let anchor = if anchor_top.is_finite() {
            anchor_top.max(self.top_inset)
        } else {
            self.top_inset
        };
        (self.viewport_h - anchor - PANEL_BOTTOM_MARGIN)
            .max(SHELF_ONE_ROW_HEIGHT.min((self.viewport_h - self.top_inset).max(160.0)))
    }

    #[must_use]
    pub fn max_height(self) -> f32 {
        self.max_height_from(self.top())
    }

    #[must_use]
    pub fn matches(self, other: Self) -> bool {
        (self.viewport_h - other.viewport_h).abs() <= f32::EPSILON
            && (self.top_inset - other.top_inset).abs() <= f32::EPSILON
    }

    fn has_valid_height(self) -> bool {
        self.viewport_h.is_finite() && self.viewport_h > 0.0
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ShelfMetrics {
    pub pin_count: usize,
    pub font_scale: f32,
}

impl ShelfMetrics {
    #[must_use]
    pub fn new(pin_count: usize, font_scale: f32) -> Self {
        Self {
            pin_count,
            font_scale: finite_at_least(font_scale, 1.0),
        }
    }

    #[must_use]
    pub const fn row_count(self) -> usize {
        if self.pin_count > SHELF_COLUMNS { 2 } else { 1 }
    }

    #[must_use]
    pub fn tile_height(self) -> f32 {
        (SHELF_TILE_HEIGHT * self.font_scale).round()
    }

    #[must_use]
    pub fn panel_height(self) -> f32 {
        let rows = self.row_count();
        let header_h = (SHELF_HEADER_HEIGHT * self.font_scale).round();
        let heading_h = (SHELF_HEADING_HEIGHT * self.font_scale).round();
        let footer_h = (SHELF_FOOTER_HEIGHT * self.font_scale).round();
        let tile_h = self.tile_height();
        let grid_h = rows as f32 * tile_h + rows.saturating_sub(1) as f32 * SHELF_GAP;
        4.0 + header_h + heading_h + grid_h + SHELF_BOTTOM_INSET + footer_h
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PanelWidth(pub f32);

impl PanelWidth {
    #[must_use]
    pub fn effective(self) -> f32 {
        if self.0.is_finite() && self.0 > 0.0 {
            SHELF_WIDTH.min(self.0)
        } else {
            SHELF_WIDTH
        }
    }

    #[must_use]
    pub fn is_compact(self) -> bool {
        self.effective() < COMPACT_WIDTH_THRESHOLD
    }
}
