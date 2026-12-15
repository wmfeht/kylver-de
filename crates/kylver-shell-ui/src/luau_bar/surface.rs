//! Standalone bar rendering, hit testing and output placement.
use super::*;
use crate::bar::chrome::{
    FiveZoneBarOptions, FiveZoneSlots, bar_glass_spec, compose_five_zone_bar,
};
use kylver_shell_core::{
    ComponentHost, DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, SurfacePlacement, SurfaceSpec,
    bar_chrome_local_rect, compute_bar_bleed_insets, expand_bar_rect_with_bleed,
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

        let look = crate::look_from_snapshot(&ctx.snapshot);
        let bar_cfg = &ctx.snapshot.config.bar;
        let edge = bar_cfg.position;
        let metrics = BarMetrics::from_look(&look).with_height_scale(bar_cfg.bar_height_scale);
        let render = |section| {
            self.composer.render_section_for::<ComponentHost>(
                ctx,
                &look,
                edge,
                metrics,
                Some(section),
            )
        };
        let zones = FiveZoneSlots {
            left: render(BarSection::Left),
            center_begin: render(BarSection::CenterBegin),
            center: render(BarSection::Center),
            center_end: render(BarSection::CenterEnd),
            right: render(BarSection::Right),
        };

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
            },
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
        if !self.composer.has_bar_extensions() {
            return self.fallback.desired_geometry(ctx, output_size, floating);
        }
        let look = crate::look_from_snapshot(&ctx.snapshot);
        let bar_cfg = &ctx.snapshot.config.bar;
        let edge = bar_cfg.position;
        let metrics = BarMetrics::from_look(&look).with_height_scale(bar_cfg.bar_height_scale);
        let thickness = metrics.bar_thickness(edge);
        let fx = bar_cfg.floating_margin_x;
        let fy = bar_cfg.floating_margin_y;
        let base_rect = SurfacePlacement::Bar {
            edge,
            thickness: thickness.max(1.0),
            floating_margin_x: fx,
            floating_margin_y: fy,
        }
        .resolve_rect(output_size, floating);
        let bleed_px = look.bar_shadow_bleed_px(
            floating,
            bar_cfg.background == crate::BarBackgroundMode::Transparent,
        );
        if bleed_px <= 0.0 {
            return Some(base_rect);
        }
        let insets =
            compute_bar_bleed_insets(edge, output_size, floating.then_some((fx, fy)), bleed_px);
        Some(expand_bar_rect_with_bleed(
            edge,
            base_rect,
            output_size,
            insets,
        ))
    }

    fn desired_exclusive_zone(
        &self,
        ctx: &SurfaceContext,
        visible: bool,
        floating: bool,
    ) -> Option<Option<(BarEdge, u32)>> {
        if !self.composer.has_bar_extensions() {
            return self.fallback.desired_exclusive_zone(ctx, visible, floating);
        }
        if !visible || floating {
            return Some(None);
        }
        let look = crate::look_from_snapshot(&ctx.snapshot);
        let bar_cfg = &ctx.snapshot.config.bar;
        let edge = bar_cfg.position;
        let metrics = BarMetrics::from_look(&look).with_height_scale(bar_cfg.bar_height_scale);
        let thickness = metrics.bar_thickness(edge);
        let zone_px = if thickness.is_finite() && thickness > 0.0 {
            thickness.ceil() as u32
        } else {
            30
        };
        Some(Some((edge, zone_px)))
    }
}
