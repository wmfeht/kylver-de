// SPDX-License-Identifier: MIT

use kylver_compositor::background_effect::MAX_BLUR_REGION_RECTS;
use kylver_core::Rect;
use serde::{Deserialize, Serialize};
use wayland_client::QueueHandle;
use wayland_client::protocol::{wl_compositor::WlCompositor, wl_region::WlRegion};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RegionPreset {
    None,
    EmptyRegion,
    SingleRect,
    AddSubtractHole,
    AdjacentCoalesce,
    CancelToEmpty,
    OutOfBounds,
    PartialClip,
    OverflowExtremes,
    OverCapAdd,
    OverCapSubtractSplit,
}

impl RegionPreset {
    pub const ALL: [Self; 11] = [
        Self::None,
        Self::EmptyRegion,
        Self::SingleRect,
        Self::AddSubtractHole,
        Self::AdjacentCoalesce,
        Self::CancelToEmpty,
        Self::OutOfBounds,
        Self::PartialClip,
        Self::OverflowExtremes,
        Self::OverCapAdd,
        Self::OverCapSubtractSplit,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefOp {
    Add(i32, i32, i32, i32),
    Subtract(i32, i32, i32, i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RefRect {
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
}

impl RefRect {
    fn from_xywh(x: i32, y: i32, w: i32, h: i32) -> Option<Self> {
        if w <= 0 || h <= 0 {
            return None;
        }
        let x0 = i64::from(x);
        let y0 = i64::from(y);
        Some(Self {
            x0,
            y0,
            x1: x0 + i64::from(w),
            y1: y0 + i64::from(h),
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

    fn area(self) -> i64 {
        (self.x1 - self.x0) * (self.y1 - self.y0)
    }

    fn contains(self, x: i64, y: i64) -> bool {
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }
}

pub fn preset_ops(preset: RegionPreset) -> Option<Vec<RefOp>> {
    let mut ops = Vec::new();
    match preset {
        RegionPreset::None => return None,
        RegionPreset::EmptyRegion => return Some(Vec::new()),
        RegionPreset::SingleRect => ops.push(RefOp::Add(0, 0, 120, 60)),
        RegionPreset::AddSubtractHole => {
            ops.push(RefOp::Add(0, 0, 100, 80));
            ops.push(RefOp::Subtract(20, 20, 40, 30));
        }
        RegionPreset::AdjacentCoalesce => {
            ops.push(RefOp::Add(0, 0, 40, 40));
            ops.push(RefOp::Add(40, 0, 40, 40));
        }
        RegionPreset::CancelToEmpty => {
            ops.push(RefOp::Add(10, 10, 30, 30));
            ops.push(RefOp::Subtract(10, 10, 30, 30));
        }
        RegionPreset::OutOfBounds => ops.push(RefOp::Add(500, 500, 40, 40)),
        RegionPreset::PartialClip => ops.push(RefOp::Add(-20, -10, 80, 50)),
        RegionPreset::OverflowExtremes => {
            ops.push(RefOp::Add(i32::MIN, 0, i32::MAX, 100));
            ops.push(RefOp::Add(i32::MAX - 5, 0, i32::MAX, 50));
            ops.push(RefOp::Add(-50, -50, i32::MAX, i32::MAX));
            ops.push(RefOp::Add(0, 0, 0, 50));
            ops.push(RefOp::Add(0, 0, -10, 50));
        }
        RegionPreset::OverCapAdd => {
            for i in 0..(MAX_BLUR_REGION_RECTS + 12) {
                let x = ((i % 20) * 3) as i32;
                let y = ((i / 20) * 3) as i32;
                ops.push(RefOp::Add(x, y, 1, 1));
            }
        }
        RegionPreset::OverCapSubtractSplit => {
            for i in 0..MAX_BLUR_REGION_RECTS {
                let x = ((i % 16) * 4) as i32;
                let y = ((i / 16) * 4) as i32;
                ops.push(RefOp::Add(x, y, 3, 3));
            }
            ops.push(RefOp::Subtract(1, 1, 1, 1));
        }
    }
    Some(ops)
}

pub fn build_wl_region<S>(
    comp: &WlCompositor,
    qh: &QueueHandle<S>,
    preset: RegionPreset,
) -> Option<WlRegion>
where
    S: wayland_client::Dispatch<WlRegion, ()> + 'static,
{
    let ops = preset_ops(preset)?;
    let region = comp.create_region(qh, ());
    for op in ops {
        match op {
            RefOp::Add(x, y, w, h) => region.add(x, y, w, h),
            RefOp::Subtract(x, y, w, h) => region.subtract(x, y, w, h),
        }
    }
    Some(region)
}

pub fn resolve_expected_area(preset: Option<RegionPreset>, bounds: (i32, i32)) -> Option<i64> {
    let preset = preset?;
    let ops = preset_ops(preset)?;
    if ops.is_empty() || bounds.0 <= 0 || bounds.1 <= 0 {
        return None;
    }
    if matches!(
        preset,
        RegionPreset::OverCapAdd | RegionPreset::OverCapSubtractSplit
    ) {
        return None;
    }
    let clip = RefRect {
        x0: 0,
        y0: 0,
        x1: i64::from(bounds.0),
        y1: i64::from(bounds.1),
    };
    let mut rects: Vec<RefRect> = Vec::new();
    let mut scratch: Vec<RefRect> = Vec::new();
    for op in ops {
        let (is_add, raw) = match op {
            RefOp::Add(x, y, w, h) => (true, RefRect::from_xywh(x, y, w, h)),
            RefOp::Subtract(x, y, w, h) => (false, RefRect::from_xywh(x, y, w, h)),
        };
        let Some(clipped) = raw.and_then(|r| r.intersect(clip)) else {
            continue;
        };
        scratch.clear();
        for &existing in &rects {
            existing.subtract_into(clipped, &mut scratch);
        }
        if is_add {
            scratch.push(clipped);
        }
        std::mem::swap(&mut rects, &mut scratch);
    }
    let total: i64 = rects.iter().copied().map(RefRect::area).sum();
    (total > 0).then_some(total)
}

pub fn rect_vec_area(rects: &[Rect]) -> i64 {
    rects
        .iter()
        .map(|r| (r.width.round() as i64) * (r.height.round() as i64))
        .sum()
}

pub fn rects_are_disjoint(rects: &[Rect]) -> bool {
    for i in 0..rects.len() {
        for j in (i + 1)..rects.len() {
            let a = rects[i];
            let b = rects[j];
            let ox = (a.x + a.width).min(b.x + b.width) - a.x.max(b.x);
            let oy = (a.y + a.height).min(b.y + b.height) - a.y.max(b.y);
            if ox > 0.0 && oy > 0.0 {
                return false;
            }
        }
    }
    true
}

pub fn preset_expects_non_empty(preset: Option<RegionPreset>, bounds: (i32, i32)) -> bool {
    match preset {
        None
        | Some(
            RegionPreset::None
            | RegionPreset::EmptyRegion
            | RegionPreset::CancelToEmpty
            | RegionPreset::OutOfBounds,
        ) => false,
        Some(RegionPreset::OverCapAdd | RegionPreset::OverCapSubtractSplit) => {
            bounds.0 > 0 && bounds.1 > 0
        }
        Some(_) => resolve_expected_area(preset, bounds).is_some(),
    }
}

pub fn sample_point_matches(preset: RegionPreset, bounds: (i32, i32), x: i32, y: i32) -> bool {
    let Some(ops) = preset_ops(preset) else {
        return false;
    };
    if x < 0 || y < 0 || x >= bounds.0 || y >= bounds.1 {
        return false;
    }
    let px = i64::from(x);
    let py = i64::from(y);
    let mut inside = false;
    for op in ops {
        match op {
            RefOp::Add(rx, ry, rw, rh) => {
                if RefRect::from_xywh(rx, ry, rw, rh).is_some_and(|r| r.contains(px, py)) {
                    inside = true;
                }
            }
            RefOp::Subtract(rx, ry, rw, rh) => {
                if RefRect::from_xywh(rx, ry, rw, rh).is_some_and(|r| r.contains(px, py)) {
                    inside = false;
                }
            }
        }
    }
    inside
}
