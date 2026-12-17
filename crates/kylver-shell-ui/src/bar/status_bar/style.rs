// SPDX-License-Identifier: MIT

//! Responsive title sizing and theme-dependent bar chrome.

use super::render::BarRenderCtx;
use crate::bar::chrome::{BarBackgroundMode, FiveZoneBarOptions};
use kylver_shell_core::{DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, compute_bar_bleed_insets};

#[derive(PartialEq, Eq)]
pub(super) enum TitleMode {
    Hidden,
    Compact,
    Full,
}

impl BarRenderCtx<'_> {
    pub(super) fn title_mode(&self, workspace_count: usize) -> TitleMode {
        let (ctx, params) = (self.ctx, self.params);
        if !params.edge.is_horizontal() || !ctx.snapshot.config.bar.show_window_title {
            return TitleMode::Hidden;
        }
        let bar_width = self.bar_width();
        let compact = bar_width > 0.0 && bar_width < 1180.0 * params.metrics.font_scale;
        if !compact {
            return TitleMode::Full;
        }
        let narrow =
            bar_width < 1120.0 * params.metrics.font_scale && params.right_indicators.is_some();
        if narrow && self.needs_indicator_space(workspace_count) {
            TitleMode::Hidden
        } else {
            TitleMode::Compact
        }
    }

    fn bar_width(&self) -> f32 {
        let width = self.ctx.logical_size.0;
        if width.is_finite() && width > 0.0 {
            width
        } else {
            self.ctx.output_size().0
        }
    }

    fn needs_indicator_space(&self, workspace_count: usize) -> bool {
        let ctx = self.ctx;
        let focused_floating = ctx
            .snapshot
            .compositor
            .focused_window()
            .is_some_and(|w| w.floating);
        workspace_count > 5 || ctx.snapshot.capture.status.recording || focused_floating
    }

    pub(super) fn options(&self) -> FiveZoneBarOptions<'_> {
        let (ctx, look, params) = (self.ctx, self.look, self.params);
        let floating = ctx.snapshot.config.bar.floating;
        let bar_cfg = &ctx.snapshot.config.bar;
        let bar_fx = look.effects.for_bar();
        let shadow_bleed = look.bar_shadow_bleed_px(
            floating,
            params.background == BarBackgroundMode::Transparent,
        );
        let output_size = ctx.output_size();
        let bleed_insets = compute_bar_bleed_insets(
            params.edge,
            (
                output_size.0.max(DEFAULT_OUTPUT_WIDTH.min(output_size.0)),
                output_size.1.max(DEFAULT_OUTPUT_HEIGHT.min(output_size.1)),
            ),
            floating.then_some((bar_cfg.floating_margin_x, bar_cfg.floating_margin_y)),
            shadow_bleed,
        );

        FiveZoneBarOptions {
            key: "status-bar-root",
            edge: params.edge,
            metrics: params.metrics,
            background: params.background,
            floating,
            center_beside_right: false,
            notch_floor: None,
            item_gap: 4.0 * params.metrics.font_scale,
            effects: Some(bar_fx),
            shadow_bleed: bleed_insets.inward,
            shadow_bleed_outer: bleed_insets.outer,
            shadow_bleed_side: bleed_insets.side,
            show_border: bar_fx.bar_border,
        }
        .with_notch(params.notch)
    }
}
