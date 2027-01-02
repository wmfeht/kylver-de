// SPDX-License-Identifier: MIT

use crate::Rect;

pub const SNAP_THRESHOLD_PX: f32 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WidgetAnchor {
    #[default]
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl WidgetAnchor {
    #[must_use]
    pub const fn fractions(self) -> (f32, f32) {
        match self {
            Self::TopLeft => (0.0, 0.0),
            Self::TopCenter => (0.5, 0.0),
            Self::TopRight => (1.0, 0.0),
            Self::CenterLeft => (0.0, 0.5),
            Self::Center => (0.5, 0.5),
            Self::CenterRight => (1.0, 0.5),
            Self::BottomLeft => (0.0, 1.0),
            Self::BottomCenter => (0.5, 1.0),
            Self::BottomRight => (1.0, 1.0),
        }
    }
}

#[must_use]
pub fn compute_widget_origin(
    usable: Rect,
    size: (f32, f32),
    anchor: WidgetAnchor,
    offset: (f32, f32),
) -> (f32, f32) {
    let (ax, ay) = anchor.fractions();
    let ox = usable.x + ax * (usable.width - size.0) + offset.0;
    let oy = usable.y + ay * (usable.height - size.1) + offset.1;
    (ox, oy)
}

#[must_use]
pub fn clamp_widget_rect(usable: Rect, rect: Rect) -> Rect {
    let w = rect.width.max(0.0).min(usable.width.max(0.0));
    let h = rect.height.max(0.0).min(usable.height.max(0.0));
    let max_x = usable.x + (usable.width - w).max(0.0);
    let max_y = usable.y + (usable.height - h).max(0.0);
    Rect::new(
        rect.x.clamp(usable.x, max_x),
        rect.y.clamp(usable.y, max_y),
        w,
        h,
    )
}

#[must_use]
pub fn resolve_widget_rect(
    usable: Rect,
    size: (f32, f32),
    anchor: WidgetAnchor,
    offset: (f32, f32),
) -> Rect {
    let (x, y) = compute_widget_origin(usable, size, anchor, offset);
    clamp_widget_rect(usable, Rect::new(x, y, size.0, size.1))
}

#[must_use]
pub fn aspect_fit_rect(container: Rect, scene_w: f32, scene_h: f32) -> Option<Rect> {
    if !is_positive_rect(container) || !is_positive_pair(scene_w, scene_h) {
        return None;
    }
    let scale = (container.width / scene_w).min(container.height / scene_h);
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let w = scene_w * scale;
    let h = scene_h * scale;
    let x = container.x + (container.width - w) * 0.5;
    let y = container.y + (container.height - h) * 0.5;
    Some(Rect::new(x, y, w, h))
}

fn is_positive_pair(w: f32, h: f32) -> bool {
    w > 0.0 && h > 0.0
}

fn is_positive_rect(r: Rect) -> bool {
    is_positive_pair(r.width, r.height)
}

#[must_use]
pub fn letterbox_hit_test(
    container: Rect,
    scene_size: (f32, f32),
    point: (f32, f32),
) -> Option<(f32, f32)> {
    let fit = aspect_fit_rect(container, scene_size.0, scene_size.1)?;
    if !fit.contains(point.0, point.1) {
        return None;
    }
    let sx = (point.0 - fit.x) * (scene_size.0 / fit.width);
    let sy = (point.1 - fit.y) * (scene_size.1 / fit.height);
    Some((sx, sy))
}

#[derive(Debug, Clone, PartialEq)]
pub struct WidgetHitItem {
    pub id: String,
    pub z: i32,
    pub rect: Rect,
    pub interactive: bool,
    pub visible: bool,
}

pub fn sort_widgets_back_to_front(items: &mut [WidgetHitItem]) {
    items.sort_by(|a, b| a.z.cmp(&b.z).then_with(|| a.id.cmp(&b.id)));
}

#[must_use]
pub fn pick_topmost_widget(items: &[WidgetHitItem], px: f32, py: f32) -> Option<&WidgetHitItem> {
    items
        .iter()
        .filter(|w| w.visible && w.interactive && w.rect.contains(px, py))
        .max_by(|a, b| a.z.cmp(&b.z).then_with(|| a.id.cmp(&b.id)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapAxis {
    Vertical,
    Horizontal,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnapGuide {
    pub axis: SnapAxis,
    pub position: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SnapResult {
    pub x: f32,
    pub y: f32,
    pub guides: Vec<SnapGuide>,
}

#[must_use]
pub fn snap_widget_rect(
    candidate: Rect,
    usable: Rect,
    neighbors: &[Rect],
    alt_held: bool,
) -> SnapResult {
    if alt_held {
        return SnapResult {
            x: candidate.x,
            y: candidate.y,
            guides: Vec::new(),
        };
    }
    let mut x_targets = vec![
        usable.x,
        usable.x + usable.width * 0.5,
        usable.x + usable.width,
    ];
    let mut y_targets = vec![
        usable.y,
        usable.y + usable.height * 0.5,
        usable.y + usable.height,
    ];
    for n in neighbors {
        x_targets.extend([n.x, n.x + n.width * 0.5, n.x + n.width]);
        y_targets.extend([n.y, n.y + n.height * 0.5, n.y + n.height]);
    }
    let mut guides = Vec::new();
    let x = snap_axis(
        (candidate.x, candidate.width),
        &x_targets,
        SnapAxis::Vertical,
        &mut guides,
    );
    let y = snap_axis(
        (candidate.y, candidate.height),
        &y_targets,
        SnapAxis::Horizontal,
        &mut guides,
    );
    SnapResult { x, y, guides }
}

fn snap_axis(
    span: (f32, f32),
    targets: &[f32],
    axis: SnapAxis,
    guides: &mut Vec<SnapGuide>,
) -> f32 {
    let (origin, size) = span;
    let anchors = [0.0, size * 0.5, size];
    let mut best: Option<(f32, f32, f32)> = None;
    for &anchor in &anchors {
        let edge = origin + anchor;
        for &target in targets {
            let delta = target - edge;
            let dist = delta.abs();
            if dist <= SNAP_THRESHOLD_PX && best.is_none_or(|(best_dist, _, _)| dist < best_dist) {
                best = Some((dist, origin + delta, target));
            }
        }
    }
    if let Some((_, snapped, guide_pos)) = best {
        guides.push(SnapGuide {
            axis,
            position: guide_pos,
        });
        snapped
    } else {
        origin
    }
}
