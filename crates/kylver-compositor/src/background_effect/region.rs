// SPDX-License-Identifier: MIT

use kylver_core::Rect;
use smithay::{
    utils::{Logical, Rectangle},
    wayland::compositor::{RectangleKind, RegionAttributes},
};

pub const MAX_BLUR_REGION_RECTS: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct I64Rect {
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
}

impl I64Rect {
    fn from_logical(rect: Rectangle<i32, Logical>) -> Option<Self> {
        if rect.size.w <= 0 || rect.size.h <= 0 {
            return None;
        }
        let x0 = i64::from(rect.loc.x);
        let y0 = i64::from(rect.loc.y);
        Some(Self {
            x0,
            y0,
            x1: x0 + i64::from(rect.size.w),
            y1: y0 + i64::from(rect.size.h),
        })
    }

    fn intersect(self, other: Self) -> Option<Self> {
        let x0 = self.x0.max(other.x0);
        let y0 = self.y0.max(other.y0);
        let x1 = self.x1.min(other.x1);
        let y1 = self.y1.min(other.y1);
        (x1 > x0 && y1 > y0).then_some(Self { x0, y0, x1, y1 })
    }

    fn subtract_into(self, cut: Self, out: &mut Vec<Self>) {
        let Some(inter) = self.intersect(cut) else {
            out.push(self);
            return;
        };
        if inter == self {
            return;
        }
        if inter.y0 > self.y0 {
            out.push(Self {
                x0: self.x0,
                y0: self.y0,
                x1: self.x1,
                y1: inter.y0,
            });
        }
        if inter.y1 < self.y1 {
            out.push(Self {
                x0: self.x0,
                y0: inter.y1,
                x1: self.x1,
                y1: self.y1,
            });
        }
        if inter.x0 > self.x0 {
            out.push(Self {
                x0: self.x0,
                y0: inter.y0,
                x1: inter.x0,
                y1: inter.y1,
            });
        }
        if inter.x1 < self.x1 {
            out.push(Self {
                x0: inter.x1,
                y0: inter.y0,
                x1: self.x1,
                y1: inter.y1,
            });
        }
    }

    fn merge_adjacent(self, other: Self) -> Option<Self> {
        let same_y = self.y0 == other.y0 && self.y1 == other.y1;
        if same_y && (self.x1 == other.x0 || other.x1 == self.x0) {
            return Some(Self {
                x0: self.x0.min(other.x0),
                y0: self.y0,
                x1: self.x1.max(other.x1),
                y1: self.y1,
            });
        }
        let same_x = self.x0 == other.x0 && self.x1 == other.x1;
        if same_x && (self.y1 == other.y0 || other.y1 == self.y0) {
            return Some(Self {
                x0: self.x0,
                y0: self.y0.min(other.y0),
                x1: self.x1,
                y1: self.y1.max(other.y1),
            });
        }
        None
    }

    fn to_core_rect(self) -> Rect {
        Rect::new(
            self.x0 as f32,
            self.y0 as f32,
            (self.x1 - self.x0) as f32,
            (self.y1 - self.y0) as f32,
        )
    }
}

fn coalesce_adjacent_rects(rects: &mut Vec<I64Rect>) {
    let mut merged = true;
    while merged {
        merged = false;
        'outer: for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                if let Some(combined) = rects[i].merge_adjacent(rects[j]) {
                    rects[i] = combined;
                    let _ = rects.swap_remove(j);
                    merged = true;
                    break 'outer;
                }
            }
        }
    }
}

fn apply_region_op(
    rects: &mut Vec<I64Rect>,
    scratch: &mut Vec<I64Rect>,
    kind: RectangleKind,
    clipped: I64Rect,
) {
    scratch.clear();
    for &existing in rects.iter() {
        existing.subtract_into(clipped, scratch);
    }
    if matches!(kind, RectangleKind::Add) {
        scratch.push(clipped);
    }
    std::mem::swap(rects, scratch);
    coalesce_adjacent_rects(rects);
    if rects.len() > MAX_BLUR_REGION_RECTS {
        rects.truncate(MAX_BLUR_REGION_RECTS);
    }
}

#[must_use]
pub fn resolve_clipped_region_rects(region: &RegionAttributes, bounds: (i32, i32)) -> Vec<Rect> {
    if bounds.0 <= 0 || bounds.1 <= 0 || region.rects.is_empty() {
        return Vec::new();
    }
    let clip = I64Rect {
        x0: 0,
        y0: 0,
        x1: i64::from(bounds.0),
        y1: i64::from(bounds.1),
    };
    let mut rects = Vec::new();
    let mut scratch = Vec::new();
    for &(kind, raw) in &region.rects {
        let Some(clipped) = I64Rect::from_logical(raw).and_then(|r| r.intersect(clip)) else {
            continue;
        };
        apply_region_op(&mut rects, &mut scratch, kind, clipped);
    }
    rects.into_iter().map(I64Rect::to_core_rect).collect()
}

#[must_use]
pub fn region_attrs_eq(a: Option<&RegionAttributes>, b: Option<&RegionAttributes>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(ra), Some(rb)) => {
            ra.rects.len() == rb.rects.len()
                && ra
                    .rects
                    .iter()
                    .zip(rb.rects.iter())
                    .all(|((ka, la), (kb, lb))| {
                        std::mem::discriminant(ka) == std::mem::discriminant(kb) && la == lb
                    })
        }
        _ => false,
    }
}
