// SPDX-License-Identifier: MIT

use kylver_core::Rect;
use smithay::{
    utils::{Logical, Rectangle},
    wayland::compositor::{RectangleKind, RegionAttributes},
};

pub const MAX_BLUR_REGION_RECTS: usize = 128;
pub const MAX_RAW_BLUR_REGION_OPS: usize = 1024;
const MAX_INTERMEDIATE_BLUR_RECTS: usize = MAX_BLUR_REGION_RECTS * 4;
const UNION_SEARCH_WINDOW: usize = 16;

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

    fn from_core(rect: Rect) -> Option<Self> {
        if !rect.x.is_finite()
            || !rect.y.is_finite()
            || !rect.width.is_finite()
            || !rect.height.is_finite()
            || rect.width <= 0.0
            || rect.height <= 0.0
        {
            return None;
        }
        let x0 = rect.x.floor() as i64;
        let y0 = rect.y.floor() as i64;
        let x1 = (rect.x + rect.width).ceil() as i64;
        let y1 = (rect.y + rect.height).ceil() as i64;
        (x1 > x0 && y1 > y0).then_some(Self { x0, y0, x1, y1 })
    }

    fn area(self) -> i128 {
        (i128::from(self.x1) - i128::from(self.x0))
            .saturating_mul(i128::from(self.y1) - i128::from(self.y0))
    }

    fn union(self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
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

    fn to_core_rect(self) -> Rect {
        Rect::new(
            self.x0 as f32,
            self.y0 as f32,
            (self.x1 - self.x0) as f32,
            (self.y1 - self.y0) as f32,
        )
    }
}

fn sweep_merge_horizontal(rects: &mut Vec<I64Rect>) -> bool {
    rects.sort_unstable_by_key(|r| (r.y0, r.y1, r.x0, r.x1));
    let mut write = 0;
    let mut merged = false;
    for read in 0..rects.len() {
        let cur = rects[read];
        if write > 0 {
            let prev = &mut rects[write - 1];
            if prev.y0 == cur.y0 && prev.y1 == cur.y1 && prev.x1 >= cur.x0 {
                prev.x1 = prev.x1.max(cur.x1);
                merged = true;
                continue;
            }
        }
        rects[write] = cur;
        write += 1;
    }
    rects.truncate(write);
    merged
}

fn sweep_merge_vertical(rects: &mut Vec<I64Rect>) -> bool {
    rects.sort_unstable_by_key(|r| (r.x0, r.x1, r.y0, r.y1));
    let mut write = 0;
    let mut merged = false;
    for read in 0..rects.len() {
        let cur = rects[read];
        if write > 0 {
            let prev = &mut rects[write - 1];
            if prev.x0 == cur.x0 && prev.x1 == cur.x1 && prev.y1 >= cur.y0 {
                prev.y1 = prev.y1.max(cur.y1);
                merged = true;
                continue;
            }
        }
        rects[write] = cur;
        write += 1;
    }
    rects.truncate(write);
    merged
}

fn coalesce_adjacent_rects(rects: &mut Vec<I64Rect>) {
    if rects.len() < 2 {
        return;
    }
    for _ in 0..2 {
        let h = sweep_merge_horizontal(rects);
        let v = sweep_merge_vertical(rects);
        if !h && !v {
            break;
        }
    }
}

fn reduce_i64_rects_by_union(rects: &mut Vec<I64Rect>, max_len: usize) {
    if rects.len() <= max_len || max_len == 0 {
        if max_len == 0 {
            rects.clear();
        }
        return;
    }
    rects.sort_unstable_by_key(|r| (r.y0, r.x0, r.y1, r.x1));
    while rects.len() > max_len {
        let mut best_pair = (0, 1);
        let mut best_cost = (i128::MAX, i128::MAX);
        for i in 0..rects.len() {
            let end = (i + 1 + UNION_SEARCH_WINDOW).min(rects.len());
            let ri = rects[i];
            let area_i = ri.area();
            for (j, &rj) in rects.iter().enumerate().take(end).skip(i + 1) {
                let u = ri.union(rj);
                let union_area = u.area();
                let growth = union_area.saturating_sub(area_i).saturating_sub(rj.area());
                let cost = (growth, union_area);
                if cost < best_cost {
                    best_cost = cost;
                    best_pair = (i, j);
                }
            }
        }
        let (i, j) = best_pair;
        rects[i] = rects[i].union(rects[j]);
        let _ = rects.remove(j);
    }
}

pub fn cap_raw_region_attributes(mut attrs: RegionAttributes) -> RegionAttributes {
    if attrs.rects.len() > MAX_RAW_BLUR_REGION_OPS {
        attrs.rects.truncate(MAX_RAW_BLUR_REGION_OPS);
    }
    attrs
}

#[must_use]
pub fn coalesce_rects_to_cap(rects: &[Rect], max_len: usize) -> Vec<Rect> {
    if rects.len() <= max_len {
        return rects.to_vec();
    }
    let mut converted: Vec<I64Rect> = rects
        .iter()
        .copied()
        .filter_map(I64Rect::from_core)
        .collect();
    coalesce_adjacent_rects(&mut converted);
    reduce_i64_rects_by_union(&mut converted, max_len);
    converted.into_iter().map(I64Rect::to_core_rect).collect()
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
    if rects.len() > MAX_INTERMEDIATE_BLUR_RECTS {
        reduce_i64_rects_by_union(rects, MAX_INTERMEDIATE_BLUR_RECTS);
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
    for &(kind, raw) in region.rects.iter().take(MAX_RAW_BLUR_REGION_OPS) {
        let Some(clipped) = I64Rect::from_logical(raw).and_then(|r| r.intersect(clip)) else {
            continue;
        };
        apply_region_op(&mut rects, &mut scratch, kind, clipped);
    }
    coalesce_adjacent_rects(&mut rects);
    reduce_i64_rects_by_union(&mut rects, MAX_BLUR_REGION_RECTS);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i64_rect_area_widens_before_subtracting_and_saturates_extreme_bounds() {
        let wide = I64Rect {
            x0: i64::MIN / 2,
            y0: -10,
            x1: i64::MAX / 2,
            y1: 10,
        };
        assert_eq!(
            wide.area(),
            (i128::from(i64::MAX / 2) - i128::from(i64::MIN / 2)) * 20
        );

        let extreme = I64Rect {
            x0: i64::MIN,
            y0: i64::MIN,
            x1: i64::MAX,
            y1: i64::MAX,
        };
        assert_eq!(extreme.area(), i128::MAX);
        let mut rects = vec![
            extreme,
            I64Rect {
                x0: 0,
                y0: 0,
                x1: 10,
                y1: 10,
            },
        ];
        reduce_i64_rects_by_union(&mut rects, 1);
        assert_eq!(rects, vec![extreme]);
    }

    #[test]
    fn reduce_i64_rects_by_union_preserves_sorted_y0_order() {
        let mut rects = vec![
            I64Rect {
                x0: 0,
                y0: 0,
                x1: 10,
                y1: 10,
            },
            I64Rect {
                x0: 0,
                y0: 1,
                x1: 10,
                y1: 11,
            },
            I64Rect {
                x0: 0,
                y0: 100,
                x1: 10,
                y1: 110,
            },
            I64Rect {
                x0: 0,
                y0: 200,
                x1: 10,
                y1: 210,
            },
            I64Rect {
                x0: 0,
                y0: 300,
                x1: 10,
                y1: 310,
            },
        ];
        reduce_i64_rects_by_union(&mut rects, 3);
        assert_eq!(rects.len(), 3);
        assert!(rects.windows(2).all(|w| w[0].y0 <= w[1].y0));
    }
}
