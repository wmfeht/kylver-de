//! Compose built-in and extension controls in the five ordered bar zones.

use kylver_kit::look::KylverLook;
use kylver_shell_core::{BarSection, SurfaceContext};
use rune::El;

use super::anchors::BarAnchorTransform;
use super::layout::BarLayout;
use super::style::TitleMode;
use super::{RenderBarParams, StatusBarActionSink, WorkspacePillItem, build_workspace_slots};
use crate::bar::chrome::{BarBackgroundMode, FiveZoneSlots, compose_five_zone_bar};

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
    let config = &ctx.snapshot.config.bar;
    let layout = BarLayout::configured(params.edge, params.metrics, params.notch, config);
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
    let slots = build_workspace_slots(&ctx.snapshot.compositor, params.min_workspaces);
    let title = bar.title_mode(slots.len());
    let extensions = bar.extensions();
    let zones = bar.zones::<S>(extensions, slots, title);
    compose_five_zone_bar(bar.options(), zones, look)
}

impl BarRenderCtx<'_> {
    fn extensions(&self) -> FiveZoneSlots {
        let Some(hook) = self.params.zone_indicators else {
            return FiveZoneSlots::default();
        };
        let section = |zone| {
            hook(
                self.ctx,
                self.look,
                self.params.edge,
                self.params.metrics,
                zone,
            )
        };
        FiveZoneSlots {
            left: section(BarSection::Left),
            center_begin: section(BarSection::CenterBegin),
            center: section(BarSection::Center),
            center_end: section(BarSection::CenterEnd),
            right: section(BarSection::Right),
        }
    }

    fn zones<S: StatusBarActionSink>(
        &self,
        ext: FiveZoneSlots,
        slots: Vec<WorkspacePillItem>,
        title: TitleMode,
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
        if title != TitleMode::Hidden {
            center_begin.extend(self.active_window_chip::<S>(title == TitleMode::Compact));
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
        let mut right = Vec::new();
        right.extend(self.floating_indicator_badge::<S>());
        // Even an empty zone hook takes precedence over the right-only hook and fallback controls.
        if self.params.zone_indicators.is_some() {
            right.extend(extension);
        } else if let Some(hook) = self.params.right_indicators {
            right.extend(hook(
                self.ctx,
                self.look,
                self.params.edge,
                self.params.metrics,
            ));
        } else {
            right.push(self.fallback_capture_controls::<S>());
        }
        right
    }
}
