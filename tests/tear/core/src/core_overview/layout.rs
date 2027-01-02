// SPDX-License-Identifier: MIT

use super::OverviewApp;
use kylver_core::{
    OverviewCardGeometry, OverviewLayout, Rect, WindowId, WindowPose, compute_overview_poses,
    derive_overview_cards, hit_test_card_or_label,
};
use tear_host::Failure;

pub(super) fn check(app: &OverviewApp) -> Result<(), Failure> {
    let layout = compute_overview_poses(&app.overview, &app.sizes, app.output_size, app.top_inset);
    check_layout(app, &layout)?;
    check_derived_cards(app, &layout)?;
    // 4. hit_test far outside must return None
    if hit_test_card_or_label(&layout.cards, -1e6, -1e6).is_some() {
        return Err(Failure::assert(
            "overview-hit-test-miss",
            "hit_test(-1e6, -1e6) unexpectedly hit a card",
        ));
    }

    Ok(())
}

fn check_layout(app: &OverviewApp, layout: &OverviewLayout) -> Result<(), Failure> {
    if !layout.camera_x.is_finite() {
        return Err(Failure::assert(
            "overview-camera-finite",
            format!("camera_x is not finite: {}", layout.camera_x),
        ));
    }
    if layout.cards.len() != app.overview.items.len()
        || layout.poses.len() != app.overview.items.len()
    {
        return Err(Failure::assert(
            "overview-card-pose-count",
            format!(
                "cards={} poses={} items={}",
                layout.cards.len(),
                layout.poses.len(),
                app.overview.items.len()
            ),
        ));
    }

    let mut baseline_y: Option<f32> = None;
    for (i, card) in layout.cards.iter().enumerate() {
        let wid = card.window_id().ok_or_else(|| {
            Failure::assert(
                "overview-card-window-id",
                format!("expected window card, got {:?}", card.item),
            )
        })?;
        let pose = layout.poses.get(&wid).ok_or_else(|| {
            Failure::assert(
                "overview-pose-present",
                format!("missing pose for {:?}", wid),
            )
        })?;
        check_geometry(app, wid, pose, card)?;
        check_alignment(card, &mut baseline_y)?;
        check_spacing(layout, i, card)?;
        check_center_hit(layout, card, wid)?;
    }
    Ok(())
}

fn finite_origin(rect: &Rect) -> bool {
    rect.x.is_finite() && rect.y.is_finite()
}

fn invalid_preview(card: &OverviewCardGeometry) -> bool {
    !finite_origin(&card.visual_rect)
        || card.visual_rect.width <= 0.0
        || card.visual_rect.height <= 0.0
        || !finite_origin(&card.label_rect)
}

fn check_geometry(
    app: &OverviewApp,
    wid: WindowId,
    pose: &WindowPose,
    card: &OverviewCardGeometry,
) -> Result<(), Failure> {
    // Zero-reflow check
    if let Some(&(rw, rh)) = app.sizes.get(&wid) {
        let exp_w = rw.max(1.0);
        let exp_h = rh.max(1.0);
        if (pose.rect.width - exp_w).abs() > 1e-4 || (pose.rect.height - exp_h).abs() > 1e-4 {
            return Err(Failure::assert(
                "overview-zero-reflow",
                format!(
                    "logical size changed for {:?}: ({}, {}) != ({exp_w}, {exp_h})",
                    wid, pose.rect.width, pose.rect.height
                ),
            ));
        }
    }
    // Finite & positive geometry
    let invalid_pose = !finite_origin(&pose.rect) || !pose.scale.is_finite() || pose.scale <= 0.0;
    if invalid_pose || invalid_preview(card) {
        return Err(Failure::assert(
            "overview-geometry-finite",
            format!(
                "non-finite or non-positive geometry for {:?}: pose={pose:?}, card={card:?}",
                wid
            ),
        ));
    }
    Ok(())
}

fn check_alignment(
    card: &OverviewCardGeometry,
    baseline_y: &mut Option<f32>,
) -> Result<(), Failure> {
    // Shared bottom baseline
    let bottom = card.visual_rect.y + card.visual_rect.height;
    if let Some(base) = *baseline_y {
        if (bottom - base).abs() > 1e-2 {
            return Err(Failure::assert(
                "overview-shared-baseline",
                format!("card bottom {bottom} != baseline {base}"),
            ));
        }
    } else {
        *baseline_y = Some(bottom);
    }
    // Label below card
    if card.label_rect.y < bottom - 1e-3 {
        return Err(Failure::assert(
            "overview-label-below-card",
            format!("label_rect.y {} < card bottom {bottom}", card.label_rect.y),
        ));
    }
    Ok(())
}

fn check_spacing(
    layout: &OverviewLayout,
    i: usize,
    card: &OverviewCardGeometry,
) -> Result<(), Failure> {
    // Non-overlapping horizontally with previous card
    if i > 0 {
        let prev = &layout.cards[i - 1];
        let prev_right = prev.visual_rect.x + prev.visual_rect.width;
        if prev_right > card.visual_rect.x + 1e-2 {
            return Err(Failure::assert(
                "overview-cards-non-overlapping",
                format!(
                    "card {} right {prev_right} overlaps card {} left {}",
                    i - 1,
                    i,
                    card.visual_rect.x
                ),
            ));
        }
    }
    Ok(())
}

fn check_center_hit(
    layout: &OverviewLayout,
    card: &OverviewCardGeometry,
    wid: WindowId,
) -> Result<(), Failure> {
    // Hit-test at card center must hit this exact card
    let cx = card.visual_rect.x + card.visual_rect.width * 0.5;
    let cy = card.visual_rect.y + card.visual_rect.height * 0.5;
    let hit = layout.hit_test_card_or_label(cx, cy);
    if hit != Some(wid) {
        return Err(Failure::assert(
            "overview-hit-test-center",
            format!("hit_test({cx}, {cy}) = {hit:?}, expected Some({:?})", wid),
        ));
    }
    Ok(())
}

fn origins_differ(a: &Rect, b: &Rect) -> bool {
    (a.x - b.x).abs() > 1e-2 || (a.y - b.y).abs() > 1e-2
}

fn cards_differ(d: &OverviewCardGeometry, c: &OverviewCardGeometry) -> bool {
    d.item != c.item
        || d.selected != c.selected
        || d.hovered != c.hovered
        || origins_differ(&d.visual_rect, &c.visual_rect)
        || (d.visual_rect.width - c.visual_rect.width).abs() > 1e-2
        || (d.visual_rect.height - c.visual_rect.height).abs() > 1e-2
        || origins_differ(&d.label_rect, &c.label_rect)
}

fn check_derived_cards(app: &OverviewApp, layout: &OverviewLayout) -> Result<(), Failure> {
    // 3. derive_overview_cards must agree with compute_overview_poses.cards
    let derived = derive_overview_cards(&app.overview, &layout.poses);
    if derived.len() != layout.cards.len() {
        return Err(Failure::assert(
            "derive-cards-len-match",
            format!("derived {} != layout {}", derived.len(), layout.cards.len()),
        ));
    }
    for (d, c) in derived.iter().zip(layout.cards.iter()) {
        if cards_differ(d, c) {
            return Err(Failure::assert(
                "derive-cards-geometry-match",
                format!("derive_overview_cards disagreed:\n derived={d:?}\n layout={c:?}"),
            ));
        }
    }
    Ok(())
}
