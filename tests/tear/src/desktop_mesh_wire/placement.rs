// SPDX-License-Identifier: MIT

use kylver_core::Rect;
use kylver_core::desktop_widgets::{
    SNAP_THRESHOLD_PX, WidgetAnchor, WidgetHitItem, aspect_fit_rect, clamp_widget_rect,
    compute_widget_origin, letterbox_hit_test, pick_topmost_widget, resolve_widget_rect,
    snap_widget_rect, sort_widgets_back_to_front,
};

use super::mesh_oracle::{CheckErr, fail};
use super::rng::Rng64;

pub struct PlacementSpec {
    pub seed: u64,
    pub alt_held: bool,
}

struct AnchorCase {
    anchor: WidgetAnchor,
    expected_frac: (f32, f32),
}

pub fn check_placement_invariants(spec: PlacementSpec) -> Result<(), CheckErr> {
    let mut rng = Rng64::new(spec.seed);
    let usable = Rect::new(40.0, 32.0, 1200.0, 700.0);
    check_anchors_and_clamp(usable, &mut rng)?;
    check_aspect_fit_and_letterbox(usable)?;
    check_ordering_and_pick(&mut rng)?;
    check_snap_behavior(usable, spec.alt_held)
}

fn anchor_cases() -> [AnchorCase; 9] {
    [
        AnchorCase {
            anchor: WidgetAnchor::TopLeft,
            expected_frac: (0.0, 0.0),
        },
        AnchorCase {
            anchor: WidgetAnchor::TopCenter,
            expected_frac: (0.5, 0.0),
        },
        AnchorCase {
            anchor: WidgetAnchor::TopRight,
            expected_frac: (1.0, 0.0),
        },
        AnchorCase {
            anchor: WidgetAnchor::CenterLeft,
            expected_frac: (0.0, 0.5),
        },
        AnchorCase {
            anchor: WidgetAnchor::Center,
            expected_frac: (0.5, 0.5),
        },
        AnchorCase {
            anchor: WidgetAnchor::CenterRight,
            expected_frac: (1.0, 0.5),
        },
        AnchorCase {
            anchor: WidgetAnchor::BottomLeft,
            expected_frac: (0.0, 1.0),
        },
        AnchorCase {
            anchor: WidgetAnchor::BottomCenter,
            expected_frac: (0.5, 1.0),
        },
        AnchorCase {
            anchor: WidgetAnchor::BottomRight,
            expected_frac: (1.0, 1.0),
        },
    ]
}

fn rect_within(inner: Rect, outer: Rect) -> bool {
    inner.x >= outer.x - 1e-3
        && inner.y >= outer.y - 1e-3
        && inner.x + inner.width <= outer.x + outer.width + 1e-3
        && inner.y + inner.height <= outer.y + outer.height + 1e-3
}

fn verify_anchor_case(
    usable: Rect,
    size: (f32, f32),
    offset: (f32, f32),
    case: &AnchorCase,
) -> Result<(), CheckErr> {
    let saved = offset;
    let (ax, ay) = case.expected_frac;
    if case.anchor.fractions() != case.expected_frac {
        return Err(fail("anchor-fraction", format!("{:?}", case.anchor)));
    }
    let (ox, oy) = compute_widget_origin(usable, size, case.anchor, offset);
    let ex = usable.x + ax * (usable.width - size.0) + offset.0;
    let ey = usable.y + ay * (usable.height - size.1) + offset.1;
    if (ox - ex).abs() > 1e-3 || (oy - ey).abs() > 1e-3 {
        return Err(fail("origin-formula", format!("{:?}", case.anchor)));
    }
    let clamped = resolve_widget_rect(usable, size, case.anchor, offset);
    if !rect_within(clamped, usable) || offset != saved {
        return Err(fail("clamp-inside-usable", format!("{clamped:?}")));
    }
    Ok(())
}

fn check_anchors_and_clamp(usable: Rect, rng: &mut Rng64) -> Result<(), CheckErr> {
    let size = (rng.range_f32(100.0, 1400.0), rng.range_f32(100.0, 900.0));
    let offset = (
        rng.range_f32(-2000.0, 2000.0),
        rng.range_f32(-2000.0, 2000.0),
    );
    for case in &anchor_cases() {
        verify_anchor_case(usable, size, offset, case)?;
    }
    let big = clamp_widget_rect(usable, Rect::new(-10.0, -10.0, 5000.0, 5000.0));
    if (big.width - usable.width).abs() > 1e-3 || (big.height - usable.height).abs() > 1e-3 {
        return Err(fail("clamp-oversized-size", format!("{big:?}")));
    }
    Ok(())
}

fn check_aspect_fit_and_letterbox(usable: Rect) -> Result<(), CheckErr> {
    let container = Rect::new(usable.x, usable.y, 400.0, 200.0);
    let fit = aspect_fit_rect(container, 100.0, 100.0)
        .ok_or_else(|| fail("aspect-fit-some", "expected rect"))?;
    let ratio_diff = (fit.width / 100.0 - fit.height / 100.0).abs();
    if ratio_diff > 1e-4 {
        return Err(fail(
            "aspect-fit-uniform",
            format!("ratio_diff={ratio_diff}"),
        ));
    }
    check_letterbox_margins(container, fit)?;
    check_letterbox_center(container, fit)
}

fn check_letterbox_margins(container: Rect, fit: Rect) -> Result<(), CheckErr> {
    let margins = [
        (fit.x - 5.0, fit.y + 50.0),
        (fit.x + fit.width + 5.0, fit.y + 50.0),
    ];
    let hit = margins
        .into_iter()
        .any(|pt| letterbox_hit_test(container, (100.0, 100.0), pt).is_some());
    if hit {
        return Err(fail("letterbox-margin-excluded", "margin hit"));
    }
    Ok(())
}

fn check_letterbox_center(container: Rect, fit: Rect) -> Result<(), CheckErr> {
    let center = (fit.x + fit.width * 0.5, fit.y + fit.height * 0.5);
    let inside = letterbox_hit_test(container, (100.0, 100.0), center)
        .ok_or_else(|| fail("letterbox-center-hit", "center missed"))?;
    let close = (inside.0 - 50.0).abs() <= 1e-3 && (inside.1 - 50.0).abs() <= 1e-3;
    if !close {
        return Err(fail("letterbox-map", format!("{inside:?}")));
    }
    Ok(())
}

fn build_hit_items(rng: &mut Rng64) -> Vec<WidgetHitItem> {
    let rect = Rect::new(0.0, 0.0, 100.0, 100.0);
    vec![
        WidgetHitItem {
            id: "b".to_owned(),
            z: (rng.next_u64() % 3) as i32,
            rect,
            interactive: true,
            visible: true,
        },
        WidgetHitItem {
            id: "a".to_owned(),
            z: (rng.next_u64() % 3) as i32,
            rect,
            interactive: true,
            visible: true,
        },
        WidgetHitItem {
            id: "hidden".to_owned(),
            z: 99,
            rect,
            interactive: true,
            visible: false,
        },
        WidgetHitItem {
            id: "passthrough".to_owned(),
            z: 100,
            rect,
            interactive: false,
            visible: true,
        },
    ]
}

fn check_ordering_and_pick(rng: &mut Rng64) -> Result<(), CheckErr> {
    let mut items = build_hit_items(rng);
    sort_widgets_back_to_front(&mut items);
    let sorted = items
        .windows(2)
        .all(|pair| (pair[0].z, &pair[0].id) <= (pair[1].z, &pair[1].id));
    if !sorted {
        return Err(fail("sort-order-z-id", "not sorted ascending by (z, id)"));
    }
    let rev_expected = items
        .iter()
        .rev()
        .find(|w| w.visible && w.interactive && w.rect.contains(50.0, 50.0))
        .map(|w| w.id.as_str());
    let picked = pick_topmost_widget(&items, 50.0, 50.0).map(|w| w.id.as_str());
    if picked != rev_expected {
        return Err(fail(
            "pick-matches-reverse-sort",
            format!("picked={picked:?} expected={rev_expected:?}"),
        ));
    }
    Ok(())
}

fn check_snap_behavior(usable: Rect, alt_held: bool) -> Result<(), CheckErr> {
    let cand = Rect::new(
        usable.x + SNAP_THRESHOLD_PX - 1.0,
        usable.y + 40.0,
        100.0,
        100.0,
    );
    let neighbor = Rect::new(usable.x + 200.0, usable.y + 143.0, 80.0, 80.0);
    let res = snap_widget_rect(cand, usable, &[neighbor], alt_held);
    if alt_held {
        let unchanged = res.x == cand.x && res.y == cand.y && res.guides.is_empty();
        return if unchanged {
            Ok(())
        } else {
            Err(fail("snap-alt-bypass", format!("{res:?}")))
        };
    }
    let expected_y = neighbor.y - cand.height;
    let snapped_ok = (res.x - usable.x).abs() <= 1e-4 && (res.y - expected_y).abs() <= 1e-4;
    if !snapped_ok || res.guides.is_empty() {
        return Err(fail("snap-within-8px", format!("{res:?}")));
    }
    Ok(())
}
