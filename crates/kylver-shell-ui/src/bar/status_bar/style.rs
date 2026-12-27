// SPDX-License-Identifier: MIT

use super::render::BarRenderCtx;
use crate::bar::chrome::{BarBackgroundMode, FiveZoneBarOptions};
use kylver_shell_core::{DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, compute_bar_bleed_insets};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TitleMode {
    Hidden,
    Compact,
    Full,
}

impl BarRenderCtx<'_> {
    pub(super) fn title_mode(&self, workspace_count: usize) -> TitleMode {
        if !self.params.edge.is_horizontal() || !self.ctx.snapshot.config.bar.show_window_title {
            return TitleMode::Hidden;
        }
        let bar_width = self.bar_width();
        let font_scale = self.params.metrics.font_scale;
        let compact = bar_width > 0.0 && bar_width < 1180.0 * font_scale;
        if self.is_crowded(bar_width, font_scale, workspace_count) {
            return TitleMode::Hidden;
        }
        if !compact {
            return TitleMode::Full;
        }
        if self.is_narrow(bar_width, font_scale, workspace_count) {
            TitleMode::Hidden
        } else {
            TitleMode::Compact
        }
    }

    fn is_crowded(&self, bar_width: f32, font_scale: f32, workspace_count: usize) -> bool {
        let many_widgets = self
            .ctx
            .snapshot
            .config
            .bar
            .layout
            .as_ref()
            .is_none_or(|l| l.right.len() + l.center_end.len() >= 8);
        self.params.zone_indicators.is_some()
            && many_widgets
            && bar_width > 0.0
            && bar_width < 1400.0 * font_scale
            && self.needs_indicator_space(workspace_count)
    }

    fn is_narrow(&self, bar_width: f32, font_scale: f32, workspace_count: usize) -> bool {
        let has_ext =
            self.params.right_indicators.is_some() || self.params.zone_indicators.is_some();
        has_ext
            && (bar_width < 960.0 * font_scale
                || (bar_width < 1120.0 * font_scale && self.needs_indicator_space(workspace_count)))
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

    pub(super) fn notch_width(&self) -> f32 {
        let bar_cfg = &self.ctx.snapshot.config.bar;
        self.params
            .notch
            .filter(|_| bar_cfg.display_cutouts_enabled)
            .filter(|n| {
                self.params.edge == kylver_shell_core::BarEdge::Top
                    && n.edge == kylver_shell_core::BarEdge::Top
                    && n.effective_floor() > 0.0
            })
            .map_or(0.0, |n| n.width.max(0.0))
    }

    pub(super) fn options(&self) -> FiveZoneBarOptions<'_> {
        let (ctx, look, params) = (self.ctx, self.look, self.params);
        let floating = ctx.snapshot.config.bar.floating;
        let bar_cfg = &ctx.snapshot.config.bar;
        let active_notch = params.notch.filter(|_| bar_cfg.display_cutouts_enabled);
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
            notch_width: self.notch_width(),
            item_gap: 4.0 * params.metrics.font_scale,
            effects: Some(bar_fx),
            shadow_bleed: bleed_insets.inward,
            shadow_bleed_outer: bleed_insets.outer,
            shadow_bleed_side: bleed_insets.side,
            show_border: bar_fx.bar_border,
        }
        .with_notch(active_notch)
    }
}
