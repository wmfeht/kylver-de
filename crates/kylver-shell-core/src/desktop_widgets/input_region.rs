// SPDX-License-Identifier: MIT

use kylver_core::Rect;
use kylver_core::desktop_widgets::placement::aspect_fit_rect;
use kylver_luau::desktop::HitRect;

use crate::overlay_host::LogicalRect;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WidgetInputContext {
    pub bounds: Rect,
    pub scene_size: (f32, f32),
    pub opacity: f32,
    pub interactive: bool,
    pub visible: bool,
    pub locked: bool,
    pub editing: bool,
    pub fading_out: bool,
}

impl WidgetInputContext {
    #[must_use]
    pub fn accepts_input(self) -> bool {
        self.interactive
            && self.visible
            && !self.locked
            && !self.editing
            && !self.fading_out
            && self.opacity.is_finite()
            && self.opacity > 0.0
    }
}

#[must_use]
pub fn compute_widget_hit_rects(ctx: WidgetInputContext, hits: &[HitRect]) -> Vec<LogicalRect> {
    if !ctx.accepts_input() {
        return Vec::new();
    }
    let Some(fit) = aspect_fit_rect(ctx.bounds, ctx.scene_size.0, ctx.scene_size.1) else {
        return Vec::new();
    };
    let sx = fit.width / ctx.scene_size.0;
    let sy = fit.height / ctx.scene_size.1;
    hits.iter()
        .filter(|h| !h.disabled)
        .filter_map(|h| project_and_clip_hit(h.box_rect, fit, (sx, sy)))
        .collect()
}

fn is_positive_finite_box(local: [f32; 4]) -> bool {
    local.into_iter().all(f32::is_finite) && local[2] > 0.0 && local[3] > 0.0
}

fn project_and_clip_hit(local: [f32; 4], fit: Rect, (sx, sy): (f32, f32)) -> Option<LogicalRect> {
    if !is_positive_finite_box(local) {
        return None;
    }
    let [lx, ly, lw, lh] = local;
    let x0 = (fit.x + lx * sx).max(fit.x);
    let y0 = (fit.y + ly * sy).max(fit.y);
    let x1 = (fit.x + (lx + lw) * sx).min(fit.x + fit.width);
    let y1 = (fit.y + (ly + lh) * sy).min(fit.y + fit.height);
    let width = x1 - x0;
    let height = y1 - y0;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some(LogicalRect {
        x: x0,
        y: y0,
        width,
        height,
    })
}

#[must_use]
pub fn compute_plane_input_region(
    entries: &[(WidgetInputContext, &[HitRect])],
) -> Vec<LogicalRect> {
    let mut rects = Vec::new();
    for (ctx, hits) in entries {
        rects.extend(compute_widget_hit_rects(*ctx, hits));
    }
    rects
}

// Always returns Some(...) so an empty input region commits an explicit empty
// wl_region (click-through) instead of None (which restores full-surface input).
#[must_use]
pub fn to_protocol_input_region(rects: &[LogicalRect]) -> Vec<(i32, i32, i32, i32)> {
    rects
        .iter()
        .copied()
        .filter_map(LogicalRect::to_protocol_input_rect)
        .collect()
}
