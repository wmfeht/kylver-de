// SPDX-License-Identifier: MIT

use kylver_shell_core::{ComponentHost, LogicalRect, SurfaceContext};
use rune::El;

pub(super) const CARD_INSET: f32 = 15.0;

pub(super) struct PanelLayout {
    pub(super) output_size: (f32, f32),
    pub(super) outer_width: f32,
    pub(super) card_x: f32,
    pub(super) card_y: f32,
    pub(super) available_outer_height: f32,
    pub(super) bottom_aligned: bool,
    pub(super) bar_thickness: f32,
    pub(super) inner_content_width: f32,
    pub(super) inner_max_height: f32,
    pub(super) full_bleed: bool,
}

impl PanelLayout {
    pub(super) fn viewport(
        &self,
        card_key: &str,
        body: El,
        look: &kylver_kit::look::KylverLook,
    ) -> El {
        let scroll_key = format!("luau-panel-scroll:{card_key}");
        let clip_gutter = if self.full_bleed {
            0.0
        } else {
            crate::luau_scroll::PANEL_SCROLL_CLIP_GUTTER_PX
        };
        let vp = rune::col()
            .key(scroll_key.clone())
            .w(self.inner_content_width + clip_gutter)
            .pr(clip_gutter)
            .min_h(0.0)
            .max_h(self.inner_max_height)
            .scroll(rune::el::ScrollSpec::default())
            .child(body);
        crate::luau_scroll::wrap_vertical_scroll::<ComponentHost>(
            vp,
            &scroll_key,
            look,
            crate::luau_scroll::ScrollBarPlacement::INSIDE,
        )
    }

    pub(super) fn new(
        ctx: &SurfaceContext,
        card_rect: LogicalRect,
        bar_edge: kylver_shell_core::BarEdge,
        bar_clearance: f32,
    ) -> Self {
        let raw_output_size = ctx.output_size();
        let safe_output_w = if raw_output_size.0.is_finite() && raw_output_size.0 > 0.0 {
            raw_output_size.0
        } else {
            kylver_shell_core::DEFAULT_OUTPUT_WIDTH
        };
        let safe_output_h = if raw_output_size.1.is_finite() && raw_output_size.1 > 0.0 {
            raw_output_size.1
        } else {
            kylver_shell_core::DEFAULT_OUTPUT_HEIGHT
        };
        let output_size = (safe_output_w, safe_output_h);
        let left = if bar_edge == kylver_shell_core::BarEdge::Left {
            bar_clearance
        } else {
            0.0
        };
        let right = if bar_edge == kylver_shell_core::BarEdge::Right {
            bar_clearance
        } else {
            0.0
        };
        let available_width = (safe_output_w - left - right - 16.0).max(0.0);
        let outer_width = card_rect.width.max(0.0).min(available_width).min(2400.0);
        let card_x = card_rect
            .x
            .max(left + 8.0)
            .min(left + 8.0 + available_width - outer_width);
        let inner_content_width = (outer_width - 2.0 * CARD_INSET).max(0.0);
        let (card_y, available_outer_height, inner_max_height) =
            compute_panel_vertical_bounds(card_rect.y, raw_output_size.1, bar_edge, bar_clearance);
        Self {
            output_size,
            outer_width,
            card_x,
            card_y,
            available_outer_height,
            bottom_aligned: bar_edge == kylver_shell_core::BarEdge::Bottom,
            bar_thickness: bar_clearance,
            inner_content_width,
            inner_max_height,
            full_bleed: false,
        }
    }

    pub(super) fn with_full_bleed(mut self, bar_edge: kylver_shell_core::BarEdge) -> Self {
        self.full_bleed = true;
        self.inner_content_width = self.outer_width;
        self.inner_max_height = self.available_outer_height;
        if bar_edge.is_horizontal() {
            self.card_x = (self.output_size.0 - self.outer_width - 8.0).max(8.0);
        }
        self
    }

    pub(super) fn card_padding(&self) -> (f32, f32, f32) {
        if self.full_bleed {
            (0.0, 0.0, 0.0)
        } else {
            (
                CARD_INSET,
                CARD_INSET,
                CARD_INSET - crate::luau_scroll::PANEL_SCROLL_CLIP_GUTTER_PX,
            )
        }
    }
}

pub(super) fn compute_panel_vertical_bounds(
    raw_card_y: f32,
    raw_output_height: f32,
    bar_edge: kylver_shell_core::BarEdge,
    bar_thickness: f32,
) -> (f32, f32, f32) {
    let safe_output_h = if raw_output_height.is_finite() && raw_output_height > 0.0 {
        raw_output_height
    } else {
        kylver_shell_core::DEFAULT_OUTPUT_HEIGHT
    };
    let safe_bar_thickness = if bar_thickness.is_finite() {
        bar_thickness.max(0.0)
    } else {
        30.0
    };
    let top_margin = 8.0_f32;
    let bottom_margin = match bar_edge {
        kylver_shell_core::BarEdge::Bottom => safe_bar_thickness + 8.0,
        _ => 8.0,
    };
    let max_bottom = (safe_output_h - bottom_margin).max(top_margin);
    let max_usable_height = (max_bottom - top_margin).max(0.0);
    let min_outer_height = 60.0_f32.min(max_usable_height);
    let max_card_y = (max_bottom - min_outer_height).max(top_margin);
    // A bottom anchor's y is derived from the requested (provisional) height.
    // Lay out from the top margin and align the measured card to the bottom.
    let initial_y = if bar_edge == kylver_shell_core::BarEdge::Bottom {
        top_margin
    } else if raw_card_y.is_finite() {
        raw_card_y.max(0.0)
    } else {
        38.0
    };
    let card_y = initial_y.clamp(top_margin, max_card_y);
    let available_outer_height = (max_bottom - card_y).max(min_outer_height);
    let inner_max_height = (available_outer_height - 2.0 * CARD_INSET).max(0.0);
    (card_y, available_outer_height, inner_max_height)
}
