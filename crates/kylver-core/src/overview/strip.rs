// SPDX-License-Identifier: MIT

use super::*;

/// Deterministically derives [`OverviewCardGeometry`] entries (`visual_rect` and underneath
/// `label_rect`) from sanitized overview [`WindowPose`]s for `overview.items`.
#[must_use]
pub fn derive_overview_cards(
    overview: &OverviewState,
    poses: &BTreeMap<WindowId, WindowPose>,
) -> Vec<OverviewCardGeometry> {
    let label_gap = overview.label_gap.max(0.0);
    let label_height = overview.label_height.max(0.0);
    let mut cards = Vec::with_capacity(overview.items.len());

    for (idx, &id) in overview.items.iter().enumerate() {
        let Some(pose) = poses.get(&id) else {
            continue;
        };
        let w = pose.rect.width.max(1.0);
        let h = pose.rect.height.max(1.0);
        let vis_w = (w * pose.scale).max(1.0);
        let vis_h = (h * pose.scale).max(1.0);
        let origin_x = pose.rect.x + w * pose.anchor.x;
        let origin_y = pose.rect.y + h * pose.anchor.y;
        let vis_x = origin_x - vis_w * pose.anchor.x;
        let vis_y = origin_y - vis_h * pose.anchor.y;

        let label_w = vis_w.min(OVERVIEW_MAX_LABEL_WIDTH);
        let label_x = vis_x + (vis_w - label_w) * 0.5;
        let label_y = vis_y + vis_h + label_gap;
        let visual_rect = Rect::new(vis_x, vis_y, vis_w, vis_h);

        cards.push(OverviewCardGeometry {
            item: OverviewItemId::Window(id),
            cell_rect: visual_rect,
            visual_rect,
            label_rect: Rect::new(label_x, label_y, label_w, label_height),
            section_idx: 0,
            row_in_section: 0,
            col_in_row: idx,
            selected: overview.selected == Some(id),
            hovered: overview.hovered == Some(id),
            stashed: false,
            suspend_state: StashSuspendState::Active,
            origin_badge: None,
        });
    }

    cards
}

struct CardMetrics {
    id: WindowId,
    idx: usize,
    w: f32,
    h: f32,
    scale: f32,
    vis_w: f32,
    vis_h: f32,
    strip_x: f32,
    selected: bool,
    hovered: bool,
}

struct StripMetrics {
    cards: Vec<CardMetrics>,
    total_w: f32,
    max_vis_h: f32,
    selected_center_x: Option<f32>,
}

fn measure_strip(
    overview: &OverviewState,
    window_sizes: &BTreeMap<WindowId, (f32, f32)>,
    fallback: (f32, f32),
    base_scale: f32,
) -> StripMetrics {
    let card_gap = overview.card_gap.max(0.0);
    let mut metrics = Vec::with_capacity(overview.items.len());
    let mut cursor_x = 0.0_f32;
    let mut max_vis_h = 0.0_f32;
    let mut selected_center_x: Option<f32> = None;

    for (idx, &id) in overview.items.iter().enumerate() {
        let (raw_w, raw_h) = window_sizes.get(&id).copied().unwrap_or(fallback);
        let w = raw_w.max(1.0);
        let h = raw_h.max(1.0);
        let selected = overview.selected == Some(id);
        let hovered = overview.hovered == Some(id);
        let scale = if selected {
            base_scale * OVERVIEW_SELECTED_SCALE_BOOST
        } else {
            base_scale
        };
        let vis_w = (w * scale).max(1.0);
        let vis_h = (h * scale).max(1.0);
        let strip_x = cursor_x;

        if selected {
            selected_center_x = Some(strip_x + vis_w * 0.5);
        }
        max_vis_h = max_vis_h.max(vis_h);

        metrics.push(CardMetrics {
            id,
            idx,
            w,
            h,
            scale,
            vis_w,
            vis_h,
            strip_x,
            selected,
            hovered,
        });

        cursor_x += vis_w + card_gap;
    }

    let total_w = (cursor_x - card_gap).max(0.0);
    StripMetrics {
        cards: metrics,
        total_w,
        max_vis_h,
        selected_center_x,
    }
}

/// Computes legacy horizontal strip overview [`WindowPose`]s for `overview.items`.
///
/// Retained for compatibility with existing callers/plugins; global multi-workspace overview uses
/// [`compute_global_overview_layout`].
#[must_use]
pub fn compute_overview_poses(
    overview: &OverviewState,
    window_sizes: &BTreeMap<WindowId, (f32, f32)>,
    output_size: Size,
    top_inset: i32,
) -> OverviewLayout {
    if overview.items.is_empty() {
        return OverviewLayout::default();
    }

    let out_w = output_size.width.max(1) as f32;
    let out_h = output_size.height.max(1) as f32;
    let top_inset_f = top_inset.max(0) as f32;
    let top_hud_inset = if overview.filter_query.is_empty() {
        0.0
    } else {
        OVERVIEW_FILTER_HUD_INSET
    };
    let usable_h = (out_h - top_inset_f).max(1.0);

    let label_gap = overview.label_gap.max(0.0);
    let label_height = overview.label_height.max(0.0);
    let label_space = label_gap + label_height;

    let stage_h =
        (usable_h - top_hud_inset - OVERVIEW_TOP_MARGIN - label_space - OVERVIEW_BOTTOM_HUD_MARGIN)
            .max(1.0);
    let base_scale = overview
        .zoom
        .min(stage_h / usable_h)
        .clamp(OVERVIEW_MIN_SCALE, OVERVIEW_MAX_SCALE);

    let strip = measure_strip(overview, window_sizes, (out_w * 0.5, usable_h), base_scale);
    let camera_x = HorizontalViewport {
        width: out_w,
        padding: OVERVIEW_EDGE_PADDING,
    }
    .camera(
        strip.total_w,
        overview.manual_pan.then_some(overview.camera_x),
        strip.selected_center_x,
    );
    let max_vis_h = strip.max_vis_h;
    let avail_v_top = top_inset_f + top_hud_inset + OVERVIEW_TOP_MARGIN;
    let avail_v_h = (out_h - OVERVIEW_BOTTOM_HUD_MARGIN - avail_v_top).max(1.0);
    let block_h = max_vis_h + label_space;
    let block_top = avail_v_top + ((avail_v_h - block_h) * 0.5).max(0.0);
    let card_baseline_y = block_top + max_vis_h;
    let label_y = card_baseline_y + label_gap;
    place_strip(
        strip.cards,
        camera_x,
        card_baseline_y,
        (label_y, label_height),
    )
}

fn place_strip(
    metrics: Vec<CardMetrics>,
    camera_x: f32,
    card_baseline_y: f32,
    (label_y, label_height): (f32, f32),
) -> OverviewLayout {
    let mut poses = BTreeMap::new();
    let mut cards = Vec::with_capacity(metrics.len());

    for m in metrics {
        let vis_x = m.strip_x - camera_x;
        let vis_y = card_baseline_y - m.vis_h;

        let rect_x = vis_x - (m.w - m.vis_w) * 0.5;
        let rect_y = vis_y - (m.h - m.vis_h) * 0.5;

        poses.insert(
            m.id,
            preview_pose(
                Rect::new(rect_x, rect_y, m.w, m.h),
                m.scale,
                m.selected,
                m.idx,
            ),
        );
        let label_w = m.vis_w.min(OVERVIEW_MAX_LABEL_WIDTH);
        let label_x = vis_x + (m.vis_w - label_w) * 0.5;
        let visual_rect = Rect::new(vis_x, vis_y, m.vis_w, m.vis_h);

        cards.push(OverviewCardGeometry {
            item: OverviewItemId::Window(m.id),
            cell_rect: visual_rect,
            visual_rect,
            label_rect: Rect::new(label_x, label_y, label_w, label_height),
            section_idx: 0,
            row_in_section: 0,
            col_in_row: m.idx,
            selected: m.selected,
            hovered: m.hovered,
            stashed: false,
            suspend_state: StashSuspendState::Active,
            origin_badge: None,
        });
    }

    OverviewLayout {
        poses,
        cards,
        camera_x,
    }
}
