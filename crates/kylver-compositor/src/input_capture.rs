// SPDX-License-Identifier: MIT

use std::collections::HashSet;

pub const INPUT_CAPTURE_CAP_KEYBOARD: u32 = 1;
pub const INPUT_CAPTURE_CAP_POINTER: u32 = 2;
pub const INPUT_CAPTURE_CAP_TOUCHSCREEN: u32 = 4;
pub const INPUT_CAPTURE_CAP_MASK: u32 = INPUT_CAPTURE_CAP_KEYBOARD | INPUT_CAPTURE_CAP_POINTER;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputOwner {
    Compositor,
    ShortcutInhibited,
    PortalInputCapture,
    SessionLocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CaptureZone {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl CaptureZone {
    const fn left(self) -> i64 {
        self.x as i64
    }

    const fn top(self) -> i64 {
        self.y as i64
    }

    const fn right(self) -> i64 {
        self.x as i64 + self.width as i64
    }

    const fn bottom(self) -> i64 {
        self.y as i64 + self.height as i64
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BarrierSegment {
    pub id: u32,
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneEdge {
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidatedBarrier {
    pub segment: BarrierSegment,
    pub edge: ZoneEdge,
    pub half_open: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BarrierCrossing {
    pub barrier_id: u32,
    pub x: f64,
    pub y: f64,
}

const fn intervals_overlap(a_lo: i64, a_hi: i64, b_lo: i64, b_hi: i64) -> bool {
    a_lo < b_hi && b_lo < a_hi
}

fn has_adjacent_horizontal_neighbor(
    zones: &[CaptureZone],
    zone_idx: usize,
    edge_y: i64,
    x_lo: i64,
    x_hi: i64,
    above: bool,
) -> bool {
    zones.iter().enumerate().any(|(idx, other)| {
        if idx == zone_idx || other.width == 0 || other.height == 0 {
            return false;
        }
        let touches = if above {
            other.bottom() == edge_y
        } else {
            other.top() == edge_y
        };
        touches && intervals_overlap(x_lo, x_hi, other.left(), other.right())
    })
}

fn has_adjacent_vertical_neighbor(
    zones: &[CaptureZone],
    zone_idx: usize,
    edge_x: i64,
    y_lo: i64,
    y_hi: i64,
    left: bool,
) -> bool {
    zones.iter().enumerate().any(|(idx, other)| {
        if idx == zone_idx || other.width == 0 || other.height == 0 {
            return false;
        }
        let touches = if left {
            other.right() == edge_x
        } else {
            other.left() == edge_x
        };
        touches && intervals_overlap(y_lo, y_hi, other.top(), other.bottom())
    })
}

fn match_horizontal_edge(
    zones: &[CaptureZone],
    zone_idx: usize,
    zone: CaptureZone,
    by: i64,
    x_lo: i64,
    x_hi: i64,
) -> Option<(ZoneEdge, bool)> {
    if x_lo < zone.left() || x_hi > zone.right() {
        return None;
    }
    if by == zone.top()
        && !has_adjacent_horizontal_neighbor(zones, zone_idx, zone.top(), x_lo, x_hi, true)
    {
        return Some((ZoneEdge::Top, false));
    }
    // Accept both inclusive (y + h - 1) and half-open (y + h) outer edge coordinates.
    if (by == zone.bottom() - 1 || by == zone.bottom())
        && !has_adjacent_horizontal_neighbor(zones, zone_idx, zone.bottom(), x_lo, x_hi, false)
    {
        return Some((ZoneEdge::Bottom, by == zone.bottom()));
    }
    None
}

fn match_vertical_edge(
    zones: &[CaptureZone],
    zone_idx: usize,
    zone: CaptureZone,
    bx: i64,
    y_lo: i64,
    y_hi: i64,
) -> Option<(ZoneEdge, bool)> {
    if y_lo < zone.top() || y_hi > zone.bottom() {
        return None;
    }
    if bx == zone.left()
        && !has_adjacent_vertical_neighbor(zones, zone_idx, zone.left(), y_lo, y_hi, true)
    {
        return Some((ZoneEdge::Left, false));
    }
    if (bx == zone.right() - 1 || bx == zone.right())
        && !has_adjacent_vertical_neighbor(zones, zone_idx, zone.right(), y_lo, y_hi, false)
    {
        return Some((ZoneEdge::Right, bx == zone.right()));
    }
    None
}

#[must_use]
pub fn validate_barrier(zones: &[CaptureZone], seg: BarrierSegment) -> Option<ValidatedBarrier> {
    if seg.id == 0 {
        return None;
    }
    let horizontal = seg.y1 == seg.y2 && seg.x1 != seg.x2;
    let vertical = seg.x1 == seg.x2 && seg.y1 != seg.y2;
    if !horizontal && !vertical {
        return None;
    }

    let x_lo = i64::from(seg.x1.min(seg.x2));
    let x_hi = i64::from(seg.x1.max(seg.x2));
    let y_lo = i64::from(seg.y1.min(seg.y2));
    let y_hi = i64::from(seg.y1.max(seg.y2));

    for (idx, &zone) in zones.iter().enumerate() {
        if zone.width == 0 || zone.height == 0 {
            continue;
        }
        let edge = if horizontal {
            match_horizontal_edge(zones, idx, zone, i64::from(seg.y1), x_lo, x_hi)
        } else {
            match_vertical_edge(zones, idx, zone, i64::from(seg.x1), y_lo, y_hi)
        };
        if let Some((edge, half_open)) = edge {
            return Some(ValidatedBarrier {
                segment: seg,
                edge,
                half_open,
            });
        }
    }
    None
}

#[must_use]
pub fn validate_barrier_batch(
    zones: &[CaptureZone],
    segments: &[BarrierSegment],
) -> (Vec<ValidatedBarrier>, Vec<u32>) {
    let mut valid = Vec::with_capacity(segments.len());
    let mut failed = Vec::new();
    let mut seen_ids = HashSet::with_capacity(segments.len());
    for &seg in segments {
        if seg.id == 0 || !seen_ids.insert(seg.id) {
            failed.push(seg.id);
            continue;
        }
        if let Some(barrier) = validate_barrier(zones, seg) {
            valid.push(barrier);
        } else {
            failed.push(seg.id);
        }
    }
    (valid, failed)
}

fn horizontal_crossing(
    prev: (f64, f64),
    delta: (f64, f64),
    barrier: ValidatedBarrier,
    top: bool,
) -> Option<(f64, BarrierCrossing)> {
    let ey = f64::from(barrier.segment.y1);
    let end_y = prev.1 + delta.1;
    let crossed = if top {
        delta.1 < 0.0 && prev.1 >= ey && end_y <= ey
    } else {
        // Clamped pointer stops at bottom - 1, so sub-pixel pushes past bottom - 1 must cross half-open edges.
        delta.1 > 0.0 && ((prev.1 <= ey && end_y >= ey) || (barrier.half_open && end_y > ey - 1.0))
    };
    if !crossed {
        return None;
    }
    let t = if !top && barrier.half_open && end_y < ey {
        if prev.1 >= ey - 1.0 {
            1.0
        } else {
            (((ey - 1.0) - prev.1) / delta.1).clamp(0.0, 1.0)
        }
    } else {
        ((ey - prev.1) / delta.1).clamp(0.0, 1.0)
    };
    let hit_x = prev.0 + delta.0 * t;
    let x_lo = f64::from(barrier.segment.x1.min(barrier.segment.x2));
    let x_hi = f64::from(barrier.segment.x1.max(barrier.segment.x2));
    if hit_x < x_lo - 1e-6 || hit_x > x_hi + 1e-6 {
        return None;
    }
    Some((
        t,
        BarrierCrossing {
            barrier_id: barrier.segment.id,
            x: hit_x.clamp(x_lo, x_hi),
            y: ey,
        },
    ))
}

fn vertical_crossing(
    prev: (f64, f64),
    delta: (f64, f64),
    barrier: ValidatedBarrier,
    left: bool,
) -> Option<(f64, BarrierCrossing)> {
    let ex = f64::from(barrier.segment.x1);
    let end_x = prev.0 + delta.0;
    let crossed = if left {
        delta.0 < 0.0 && prev.0 >= ex && end_x <= ex
    } else {
        delta.0 > 0.0 && ((prev.0 <= ex && end_x >= ex) || (barrier.half_open && end_x > ex - 1.0))
    };
    if !crossed {
        return None;
    }
    let t = if !left && barrier.half_open && end_x < ex {
        if prev.0 >= ex - 1.0 {
            1.0
        } else {
            (((ex - 1.0) - prev.0) / delta.0).clamp(0.0, 1.0)
        }
    } else {
        ((ex - prev.0) / delta.0).clamp(0.0, 1.0)
    };
    let hit_y = prev.1 + delta.1 * t;
    let y_lo = f64::from(barrier.segment.y1.min(barrier.segment.y2));
    let y_hi = f64::from(barrier.segment.y1.max(barrier.segment.y2));
    if hit_y < y_lo - 1e-6 || hit_y > y_hi + 1e-6 {
        return None;
    }
    Some((
        t,
        BarrierCrossing {
            barrier_id: barrier.segment.id,
            x: ex,
            y: hit_y.clamp(y_lo, y_hi),
        },
    ))
}

#[must_use]
pub(crate) fn check_barrier_crossing_with_t(
    prev: (f64, f64),
    dx: f64,
    dy: f64,
    barriers: &[ValidatedBarrier],
) -> Option<(f64, BarrierCrossing)> {
    if !prev.0.is_finite() || !prev.1.is_finite() || !dx.is_finite() || !dy.is_finite() {
        return None;
    }
    let mut best: Option<(f64, BarrierCrossing)> = None;
    for &barrier in barriers {
        let hit = match barrier.edge {
            ZoneEdge::Top => horizontal_crossing(prev, (dx, dy), barrier, true),
            ZoneEdge::Bottom => horizontal_crossing(prev, (dx, dy), barrier, false),
            ZoneEdge::Left => vertical_crossing(prev, (dx, dy), barrier, true),
            ZoneEdge::Right => vertical_crossing(prev, (dx, dy), barrier, false),
        };
        if let Some((t, crossing)) = hit
            && best.is_none_or(|(best_t, _)| t < best_t)
        {
            best = Some((t, crossing));
        }
    }
    best
}

#[must_use]
pub fn check_barrier_crossing(
    prev: (f64, f64),
    dx: f64,
    dy: f64,
    barriers: &[ValidatedBarrier],
) -> Option<BarrierCrossing> {
    check_barrier_crossing_with_t(prev, dx, dy, barriers).map(|(_, crossing)| crossing)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dual_zones() -> [CaptureZone; 2] {
        [
            CaptureZone {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            CaptureZone {
                x: 1920,
                y: 0,
                width: 1920,
                height: 720,
            },
        ]
    }

    #[test]
    fn validates_outer_edges_and_rejects_invalid_and_interior_seams() {
        let zones = dual_zones();
        let batch = [
            BarrierSegment {
                id: 0,
                x1: 0,
                y1: 0,
                x2: 1919,
                y2: 0,
            },
            BarrierSegment {
                id: 1,
                x1: 0,
                y1: 0,
                x2: 1919,
                y2: 0,
            },
            BarrierSegment {
                id: 1,
                x1: 0,
                y1: 0,
                x2: 100,
                y2: 0,
            },
            BarrierSegment {
                id: 2,
                x1: 1920,
                y1: 0,
                x2: 3840,
                y2: 0,
            },
            BarrierSegment {
                id: 3,
                x1: 1919,
                y1: 0,
                x2: 1919,
                y2: 1079,
            },
            BarrierSegment {
                id: 4,
                x1: 1920,
                y1: 0,
                x2: 1920,
                y2: 719,
            },
            BarrierSegment {
                id: 5,
                x1: 1920,
                y1: 720,
                x2: 1920,
                y2: 1079,
            },
            BarrierSegment {
                id: 6,
                x1: 0,
                y1: 500,
                x2: 1000,
                y2: 500,
            },
            BarrierSegment {
                id: 7,
                x1: 0,
                y1: 0,
                x2: 100,
                y2: 100,
            },
            BarrierSegment {
                id: 8,
                x1: 100,
                y1: 0,
                x2: 100,
                y2: 0,
            },
            BarrierSegment {
                id: 9,
                x1: 0,
                y1: 0,
                x2: 3839,
                y2: 0,
            },
        ];

        let (valid, failed) = validate_barrier_batch(&zones, &batch);
        let valid_ids: Vec<u32> = valid.iter().map(|b| b.segment.id).collect();
        assert_eq!(valid_ids, vec![1, 2, 5]);
        assert_eq!(valid[0].edge, ZoneEdge::Top);
        assert_eq!(valid[1].edge, ZoneEdge::Top);
        assert_eq!(valid[2].edge, ZoneEdge::Right);
        assert_eq!(failed, vec![0, 1, 3, 4, 6, 7, 8, 9]);
    }

    #[test]
    fn detects_edge_crossings_and_picks_earliest_hit() {
        let single = [CaptureZone {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        }];
        let (barriers, failed) = validate_barrier_batch(
            &single,
            &[
                BarrierSegment {
                    id: 10,
                    x1: 0,
                    y1: 0,
                    x2: 1919,
                    y2: 0,
                },
                BarrierSegment {
                    id: 11,
                    x1: 0,
                    y1: 1080,
                    x2: 1920,
                    y2: 1080,
                },
                BarrierSegment {
                    id: 12,
                    x1: 0,
                    y1: 0,
                    x2: 0,
                    y2: 1079,
                },
                BarrierSegment {
                    id: 13,
                    x1: 1920,
                    y1: 0,
                    x2: 1920,
                    y2: 1080,
                },
            ],
        );
        assert!(failed.is_empty());

        let top_hit = check_barrier_crossing((500.0, 2.0), 10.0, -5.0, &barriers).expect("top");
        assert_eq!(top_hit.barrier_id, 10);
        assert!((top_hit.x - 504.0).abs() < 1e-6);
        assert_eq!(top_hit.y, 0.0);

        // Already clamped at top edge, pushing further upward triggers.
        let pushed_top =
            check_barrier_crossing((500.0, 0.0), 0.0, -4.0, &barriers).expect("pushed top");
        assert_eq!(pushed_top.barrier_id, 10);

        // Moving inside bottom without reaching 1080 does not prematurely trigger.
        assert!(check_barrier_crossing((500.0, 1070.0), 0.0, 9.0, &barriers).is_none());
        let bottom_hit =
            check_barrier_crossing((500.0, 1079.0), 0.0, 5.0, &barriers).expect("bottom");
        assert_eq!(bottom_hit.barrier_id, 11);
        assert_eq!(bottom_hit.y, 1080.0);

        // Corner motion picks whichever edge is crossed first.
        let corner_left =
            check_barrier_crossing((2.0, 20.0), -10.0, -25.0, &barriers).expect("left first");
        assert_eq!(corner_left.barrier_id, 12);
        assert_eq!(corner_left.x, 0.0);

        // Right half-open boundary crossed by pushing out from 1919.
        let right_hit =
            check_barrier_crossing((1919.0, 300.0), 6.0, 0.0, &barriers).expect("right");
        assert_eq!(right_hit.barrier_id, 13);
        assert_eq!(right_hit.x, 1920.0);

        // Non-finite deltas ignored.
        assert!(check_barrier_crossing((500.0, 0.0), f64::NAN, -1.0, &barriers).is_none());

        // Sub-pixel pushes from clamped edge (right-1, bottom-1) cross half-open barriers.
        let right_sub =
            check_barrier_crossing((1919.0, 300.0), 0.5, 0.0, &barriers).expect("right subpixel");
        assert_eq!(right_sub.barrier_id, 13);
        let bottom_sub =
            check_barrier_crossing((500.0, 1079.0), 0.0, 0.5, &barriers).expect("bottom subpixel");
        assert_eq!(bottom_sub.barrier_id, 11);
        assert!(check_barrier_crossing((500.0, 1079.0), 5.0, 0.0, &barriers).is_none());

        // Sub-pixel push at bottom edge (t=1.0) must lose to earlier orthogonal right-edge crossing (t=0.2).
        let corner_right =
            check_barrier_crossing((1919.0, 1079.0), 5.0, 0.5, &barriers).expect("corner right");
        assert_eq!(corner_right.barrier_id, 13);

        // Inward move entering clamped zone (1079, 1080) crosses bottom half-open barrier.
        let enter_clamp =
            check_barrier_crossing((500.0, 1070.0), 0.0, 9.5, &barriers).expect("enter clamp");
        assert_eq!(enter_clamp.barrier_id, 11);

        assert_eq!(INPUT_CAPTURE_CAP_MASK & INPUT_CAPTURE_CAP_TOUCHSCREEN, 0);
    }
}
