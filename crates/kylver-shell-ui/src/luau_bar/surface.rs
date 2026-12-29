// SPDX-License-Identifier: MIT

use super::*;
use crate::bar::chrome::{FiveZoneBarOptions, bar_glass_spec, compose_five_zone_bar};
use kylver_shell_core::{
    ComponentHost, DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, SurfacePlacement, SurfaceSpec,
    bar_chrome_local_rect, compute_bar_bleed_insets,
};
use rune::Cx;

fn valid_bar_rect(r: &LogicalRect) -> bool {
    r.x.is_finite()
        && r.y.is_finite()
        && r.width.is_finite()
        && r.height.is_finite()
        && r.width > 0.0
        && r.height > 0.0
}

impl ShellComponent for LuauStatusBar {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec::bar(self.panel_id.clone(), BarEdge::Top, BAR_HEIGHT)
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        LUAU_BAR_SLICES
    }

    fn glass_spec(&self, ctx: &SurfaceContext) -> PanelGlassSpec {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        bar_glass_spec(ctx.snapshot.config.bar.background, &look)
    }

    fn font_families(&self, ctx: &SurfaceContext) -> Option<(String, String)> {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        Some(crate::shell_font_families_for_look(&look, None))
    }

    fn view(&self, ctx: &SurfaceContext, cx: &mut Cx<ComponentHost>) -> El {
        if !self.composer.has_bar_extensions() {
            return self.fallback.view(ctx, cx);
        }

        let look = crate::bar::chrome::bar_look_from_snapshot(
            &ctx.snapshot,
            ctx.snapshot.config.bar.background,
        );
        let bar_cfg = &ctx.snapshot.config.bar;
        let edge = bar_cfg.position;
        let active_notch = self
            .notch
            .as_ref()
            .filter(|_| bar_cfg.display_cutouts_enabled);
        let notch_width = active_notch
            .filter(|n| edge == BarEdge::Top && n.edge == BarEdge::Top && n.effective_floor() > 0.0)
            .map_or(0.0, |n| n.width.max(0.0));
        let metrics = BarMetrics::from_look(&look).with_height_scale(bar_cfg.bar_height_scale);
        let zones = self
            .composer
            .render_all_zones_for::<ComponentHost>(super::layout_plan::ZoneBatchParams {
                ctx,
                look: &look,
                edge,
                metrics,
                has_builtin_launcher: false,
                active_window_width: 0.0,
                notch_width,
            })
            .slots;

        let bar_fx = look.effects.for_bar();
        let shadow_bleed = look.bar_shadow_bleed_px(
            bar_cfg.floating,
            bar_cfg.background == crate::BarBackgroundMode::Transparent,
        );
        let output_size = ctx.output_size();
        let bleed_insets = compute_bar_bleed_insets(
            edge,
            (
                output_size.0.max(DEFAULT_OUTPUT_WIDTH.min(output_size.0)),
                output_size.1.max(DEFAULT_OUTPUT_HEIGHT.min(output_size.1)),
            ),
            bar_cfg
                .floating
                .then_some((bar_cfg.floating_margin_x, bar_cfg.floating_margin_y)),
            shadow_bleed,
        );

        compose_five_zone_bar(
            FiveZoneBarOptions {
                key: &self.panel_id,
                edge,
                metrics,
                background: bar_cfg.background,
                floating: bar_cfg.floating,
                effects: Some(bar_fx),
                shadow_bleed: bleed_insets.inward,
                shadow_bleed_outer: bleed_insets.outer,
                shadow_bleed_side: bleed_insets.side,
                show_border: bar_fx.bar_border,
                ..FiveZoneBarOptions::default()
            }
            .with_notch(active_notch),
            zones,
            &look,
        )
    }

    fn has_custom_input_region(&self) -> bool {
        true
    }

    fn input_region(
        &self,
        ctx: &SurfaceContext,
        elements: &[rune::ElementInfo],
    ) -> Option<Vec<LogicalRect>> {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        let bar_cfg = &ctx.snapshot.config.bar;
        let bleed_px = look.bar_shadow_bleed_px(
            bar_cfg.floating,
            bar_cfg.background == crate::BarBackgroundMode::Transparent,
        );
        if bleed_px <= 0.0 {
            return None;
        }
        if !ctx.visible {
            return Some(Vec::new());
        }
        let target_key = if self.composer.has_bar_extensions() {
            self.panel_id.as_str()
        } else {
            "status-bar-root"
        };
        if let Some(bar_rect) = elements
            .iter()
            .find(|el| !el.exiting && el.key.as_deref() == Some(target_key))
            .map(|el| LogicalRect::from_array(el.rect))
            .filter(valid_bar_rect)
        {
            return Some(vec![bar_rect]);
        }
        let edge = bar_cfg.position;
        let metrics = BarMetrics::from_look(&look).with_height_scale(bar_cfg.bar_height_scale);
        let thickness = metrics.bar_thickness(edge);
        let output_size = ctx.output_size();
        let base_rect = SurfacePlacement::Bar {
            edge,
            thickness: thickness.max(1.0),
            floating_margin_x: bar_cfg.floating_margin_x,
            floating_margin_y: bar_cfg.floating_margin_y,
        }
        .resolve_rect(output_size, bar_cfg.floating);
        let insets = compute_bar_bleed_insets(
            edge,
            output_size,
            bar_cfg
                .floating
                .then_some((bar_cfg.floating_margin_x, bar_cfg.floating_margin_y)),
            bleed_px,
        );
        Some(vec![bar_chrome_local_rect(
            edge,
            base_rect,
            output_size,
            insets,
        )])
    }

    fn desired_geometry(
        &self,
        ctx: &SurfaceContext,
        output_size: (f32, f32),
        floating: bool,
    ) -> Option<LogicalRect> {
        // Extensions replace the contents, not the bar's placement or shadow bleed.
        self.fallback.desired_geometry(ctx, output_size, floating)
    }

    fn desired_exclusive_zone(
        &self,
        ctx: &SurfaceContext,
        visible: bool,
        floating: bool,
    ) -> Option<Option<(BarEdge, u32)>> {
        self.fallback.desired_exclusive_zone(ctx, visible, floating)
    }
}
