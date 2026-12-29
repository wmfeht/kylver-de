// SPDX-License-Identifier: MIT

use kylver_kit::look::KylverLook;
use kylver_shell_core::SurfaceContext;
use rune::El;

use super::anchors::BarAnchorTransform;
use super::layout::BarLayout;
use super::style::TitleMode;
use super::{
    RenderBarParams, StatusBarActionSink, WorkspacePillItem, ZoneIndicatorsBatch,
    build_workspace_slots,
};
use crate::bar::chrome::{
    BarBackgroundMode, FiveZoneSlots, apply_bar_background_look, compose_five_zone_bar,
};

pub(super) struct BarRenderCtx<'a> {
    pub(super) ctx: &'a SurfaceContext,
    pub(super) look: &'a KylverLook,
    pub(super) params: &'a RenderBarParams<'a>,
    pub(super) transform: BarAnchorTransform,
}

pub(super) fn render_status_bar<S: StatusBarActionSink>(
    ctx: &SurfaceContext,
    look: &KylverLook,
    params: &RenderBarParams<'_>,
) -> El {
    let bar_look_override =
        apply_bar_background_look(look, &ctx.snapshot.theme.tokens, params.background);
    let look = bar_look_override.as_ref().unwrap_or(look);
    let config = &ctx.snapshot.config.bar;
    let layout = (!params.output_local_layout)
        .then(|| BarLayout::configured(params.edge, params.metrics, params.notch, config));
    let transparent = params.background == BarBackgroundMode::Transparent;
    let bleed = look.bar_shadow_bleed_px(config.floating, transparent);
    let transform = BarAnchorTransform::new(ctx, layout, bleed);
    if let (Some(anchors), Some(cache)) = (params.bar_anchors, params.local_rects) {
        let guard = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (key, local) in guard.iter() {
            transform.record(anchors, key, *local);
        }
    }
    let bar = BarRenderCtx {
        ctx,
        look,
        params,
        transform,
    };
    let slots = build_workspace_slots(
        &ctx.snapshot.compositor,
        ctx.output_name(),
        params.min_workspaces,
    );
    let initial_title = bar.title_mode(slots.len());
    let active_window_width = bar.active_window_max_width(initial_title);
    let extensions = bar.extensions(active_window_width);
    let active_window = (!extensions.hide_active_window && initial_title != TitleMode::Hidden)
        .then_some(active_window_width);
    let zones = bar.zones::<S>(extensions.slots, slots, active_window);
    compose_five_zone_bar(bar.options(), zones, look)
}

impl BarRenderCtx<'_> {
    fn extensions(&self, active_window_width: f32) -> ZoneIndicatorsBatch {
        let Some(hook) = self.params.zone_indicators else {
            return ZoneIndicatorsBatch::default();
        };
        hook(
            self.ctx,
            self.look,
            self.params.edge,
            self.params.metrics,
            active_window_width,
            self.notch_width(),
        )
    }

    fn zones<S: StatusBarActionSink>(
        &self,
        ext: FiveZoneSlots,
        slots: Vec<WorkspacePillItem>,
        active_window_max_width: Option<f32>,
    ) -> FiveZoneSlots {
        let bar_cfg = &self.ctx.snapshot.config.bar;
        let provided = |widget: &str, zone: &[El]| match bar_cfg.layout.as_ref() {
            Some(layout) => layout.contains(widget).is_some(),
            None => !zone.is_empty(),
        };
        let has_workspaces = provided("kylver.workspaces", &ext.left);
        let has_clock = provided("kylver.clock", &ext.center);
        let mut left = vec![self.brand_launcher_button::<S>()];
        if !has_workspaces {
            left.push(self.workspace_strip::<S>(slots));
        }
        left.extend(ext.left);
        let mut center_begin = Vec::new();
        if let Some(max_width) = active_window_max_width {
            center_begin.extend(self.active_window_chip::<S>(max_width));
        }
        center_begin.extend(ext.center_begin);
        let mut center = Vec::new();
        if bar_cfg.show_clock && !has_clock {
            center.push(self.clock_chip::<S>());
        }
        center.extend(ext.center);
        FiveZoneSlots {
            left,
            center_begin,
            center,
            center_end: ext.center_end,
            right: self.right_zone::<S>(ext.right),
        }
    }

    fn right_zone<S: StatusBarActionSink>(&self, extension: Vec<El>) -> Vec<El> {
        // Even an empty zone hook takes precedence over the right-only hook and fallback controls.
        if self.params.zone_indicators.is_some() {
            extension
        } else if let Some(hook) = self.params.right_indicators {
            hook(self.ctx, self.look, self.params.edge, self.params.metrics)
        } else {
            vec![self.fallback_capture_controls::<S>()]
        }
    }
}
