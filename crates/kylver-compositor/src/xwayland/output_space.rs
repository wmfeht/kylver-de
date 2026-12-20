// SPDX-License-Identifier: MIT

//! Deterministic placement and bidirectional lookup in native X11 pixel space.

use kylver_core::{OutputId, Rect};
use smithay::utils::{Logical, Rectangle};

/// Pure specification of one independent output for [`XWaylandOutputSpace`] construction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct XWaylandOutputSpec {
    /// Stable compositor output identifier.
    pub output_id: OutputId,
    /// Global logical bounding rectangle `(x, y, logical_w, logical_h)` in compositor space.
    pub logical_rect: Rect,
    /// Native physical oriented pixel dimensions `(phys_w, phys_h)` (already reflecting
    /// 90°/270° rotation transforms).
    pub physical_size: (i32, i32),
    /// Output scale factor in 1/120th units (`>= 60`, e.g. `180` for `1.5×`).
    pub scale_120: u32,
}

/// One independent output's bidirectional mapping between compositor logical coordinates and
/// XWayland native physical pixel coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct XWaylandOutputEntry {
    /// Stable compositor output identifier.
    pub output_id: OutputId,
    /// Global logical bounding rectangle `(x, y, logical_w, logical_h)` in compositor space.
    pub logical_rect: Rect,
    /// Non-overlapping native physical oriented rectangle `(x, y, phys_w, phys_h)` in X11 root
    /// pixel coordinates (advertised via `zxdg_output_v1` to XWayland).
    pub x11_rect: Rectangle<i32, Logical>,
    /// Exact horizontal X11-pixels-per-logical-unit ratio (`x11_w / logical_w`).
    pub scale_x: f64,
    /// Exact vertical X11-pixels-per-logical-unit ratio (`x11_h / logical_h`).
    pub scale_y: f64,
    /// Nominal output scale factor (`scale_120 / 120.0`).
    pub scale: f64,
}

/// Per-output physical X11 coordinate space laying out all independent outputs without overlap at
/// their exact native oriented pixel resolutions and providing exact bidirectional logical ↔ X11
/// coordinate conversion.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct XWaylandOutputSpace {
    entries: Vec<XWaylandOutputEntry>,
}

pub(super) const fn x11_rects_overlap(
    a: Rectangle<i32, Logical>,
    b: Rectangle<i32, Logical>,
) -> bool {
    a.loc.x < b.loc.x + b.size.w
        && b.loc.x < a.loc.x + a.size.w
        && a.loc.y < b.loc.y + b.size.h
        && b.loc.y < a.loc.y + a.size.h
}

pub(super) fn rounded_rect(rect: Rect) -> Rectangle<i32, Logical> {
    Rectangle::new(
        (rect.x.round() as i32, rect.y.round() as i32).into(),
        (
            (rect.width.round() as i32).max(1),
            (rect.height.round() as i32).max(1),
        )
            .into(),
    )
}

pub(super) fn unscaled_rect(rect: Rectangle<i32, Logical>) -> Rect {
    Rect::new(
        rect.loc.x as f32,
        rect.loc.y as f32,
        rect.size.w.max(1) as f32,
        rect.size.h.max(1) as f32,
    )
}

// Keep subpixel distances in f64 in both spaces, including the nearest-output fallback.
type Bounds = (f64, f64, f64, f64);

fn logical_bounds(rect: Rect) -> Bounds {
    (
        f64::from(rect.x),
        f64::from(rect.y),
        f64::from(rect.width.max(1.0)),
        f64::from(rect.height.max(1.0)),
    )
}

fn pixel_bounds(rect: Rectangle<i32, Logical>) -> Bounds {
    (
        f64::from(rect.loc.x),
        f64::from(rect.loc.y),
        f64::from(rect.size.w.max(1)),
        f64::from(rect.size.h.max(1)),
    )
}

fn point_to_rect_dist_sq(px: f64, py: f64, (rx, ry, rw, rh): Bounds) -> f64 {
    let cx = px.clamp(rx, rx + rw);
    let cy = py.clamp(ry, ry + rh);
    let dx = px - cx;
    let dy = py - cy;
    dx * dx + dy * dy
}

fn rect_intersection_area(a: Bounds, b: Bounds) -> f64 {
    let (ax, ay, aw, ah) = a;
    let (bx, by, bw, bh) = b;
    let x0 = ax.max(bx);
    let y0 = ay.max(by);
    let x1 = (ax + aw).min(bx + bw);
    let y1 = (ay + ah).min(by + bh);
    if x1 > x0 && y1 > y0 {
        (x1 - x0) * (y1 - y0)
    } else {
        0.0
    }
}

fn adjacent_origin(
    logical: Rect,
    minimum: (i32, i32),
    placed: &[XWaylandOutputEntry],
) -> (i32, i32) {
    let rect = rounded_rect(logical);
    let (lx, ly) = (rect.loc.x, rect.loc.y);
    let (lw, lh) = (rect.size.w, rect.size.h);
    let mut left_bound: Option<i32> = None;
    let mut top_bound: Option<i32> = None;
    for prev in placed {
        let other = rounded_rect(prev.logical_rect);
        let (prev_lx, prev_ly) = (other.loc.x, other.loc.y);
        let (prev_lw, prev_lh) = (other.size.w, other.size.h);
        let v_overlap = ly < prev_ly + prev_lh && prev_ly < ly + lh;
        let h_overlap = lx < prev_lx + prev_lw && prev_lx < lx + lw;
        if prev_lx + prev_lw <= lx + 1 && v_overlap {
            let gap = (lx - (prev_lx + prev_lw)).max(0);
            let req_x = prev
                .x11_rect
                .loc
                .x
                .saturating_add(prev.x11_rect.size.w)
                .saturating_add(gap);
            left_bound = Some(left_bound.map_or(req_x, |cur| cur.max(req_x)));
        }
        if prev_ly + prev_lh <= ly + 1 && h_overlap {
            let gap = (ly - (prev_ly + prev_lh)).max(0);
            let req_y = prev
                .x11_rect
                .loc
                .y
                .saturating_add(prev.x11_rect.size.h)
                .saturating_add(gap);
            top_bound = Some(top_bound.map_or(req_y, |cur| cur.max(req_y)));
        }
    }
    (
        left_bound.unwrap_or(lx.saturating_sub(minimum.0)),
        top_bound.unwrap_or(ly.saturating_sub(minimum.1)),
    )
}

fn place_output(
    spec: XWaylandOutputSpec,
    minimum: (i32, i32),
    placed: &[XWaylandOutputEntry],
) -> XWaylandOutputEntry {
    let pw = spec.physical_size.0.max(1);
    let ph = spec.physical_size.1.max(1);
    let origin = adjacent_origin(spec.logical_rect, minimum, placed);
    let mut candidate = Rectangle::new(origin.into(), (pw, ph).into());
    // Strictly eliminate any residual overlap against previously placed outputs.
    while let Some(collider) = placed
        .iter()
        .find(|p| x11_rects_overlap(candidate, p.x11_rect))
    {
        let dx = (f64::from(spec.logical_rect.x) + f64::from(spec.logical_rect.width) * 0.5)
            - (f64::from(collider.logical_rect.x) + f64::from(collider.logical_rect.width) * 0.5);
        let dy = (f64::from(spec.logical_rect.y) + f64::from(spec.logical_rect.height) * 0.5)
            - (f64::from(collider.logical_rect.y) + f64::from(collider.logical_rect.height) * 0.5);
        if dx.abs() >= dy.abs() {
            candidate.loc.x = collider
                .x11_rect
                .loc
                .x
                .saturating_add(collider.x11_rect.size.w);
        } else {
            candidate.loc.y = collider
                .x11_rect
                .loc
                .y
                .saturating_add(collider.x11_rect.size.h);
        }
    }

    let logical_w = f64::from(spec.logical_rect.width.max(1.0));
    let logical_h = f64::from(spec.logical_rect.height.max(1.0));
    let scale_x = f64::from(pw) / logical_w;
    let scale_y = f64::from(ph) / logical_h;
    let scale = f64::from(spec.scale_120.max(60)) / 120.0;
    XWaylandOutputEntry {
        output_id: spec.output_id,
        logical_rect: spec.logical_rect,
        x11_rect: candidate,
        scale_x,
        scale_y,
        scale,
    }
}

fn normalize_origin(placed: &mut [XWaylandOutputEntry]) {
    // Normalize bounding origin to `(0, 0)` so all X11 CRTC positions are non-negative.
    let min_xx = placed.iter().map(|e| e.x11_rect.loc.x).min().unwrap_or(0);
    let min_xy = placed.iter().map(|e| e.x11_rect.loc.y).min().unwrap_or(0);
    if min_xx != 0 || min_xy != 0 {
        for entry in placed {
            entry.x11_rect.loc.x = entry.x11_rect.loc.x.saturating_sub(min_xx);
            entry.x11_rect.loc.y = entry.x11_rect.loc.y.saturating_sub(min_xy);
        }
    }
}

impl XWaylandOutputSpace {
    /// Builds an [`XWaylandOutputSpace`] from all independent enabled outputs in `outputs`.
    #[must_use]
    pub fn from_registry(outputs: &crate::output_registry::OutputRegistry) -> Self {
        let specs: Vec<XWaylandOutputSpec> = outputs
            .iter()
            .filter(|out| out.is_independent())
            .map(|out| {
                let raw_w = i32::try_from(out.info.width.max(1)).unwrap_or(1);
                let raw_h = i32::try_from(out.info.height.max(1)).unwrap_or(1);
                let physical_size = if out.info.transform % 2 == 1 {
                    (raw_h, raw_w)
                } else {
                    (raw_w, raw_h)
                };
                XWaylandOutputSpec {
                    output_id: out.id,
                    logical_rect: out.logical_rect,
                    physical_size,
                    scale_120: out.info.scale_120.max(60),
                }
            })
            .collect();
        Self::from_specs(&specs)
    }

    /// Builds a deterministic, non-overlapping, non-negative X11 physical output layout from pure
    /// [`XWaylandOutputSpec`] entries, preserving left-to-right and top-to-bottom adjacency.
    #[must_use]
    pub fn from_specs(specs: &[XWaylandOutputSpec]) -> Self {
        if specs.is_empty() {
            return Self::default();
        }

        let mut sorted: Vec<XWaylandOutputSpec> = specs.to_vec();
        sorted.sort_by_key(|s| {
            (
                s.logical_rect.x.round() as i32,
                s.logical_rect.y.round() as i32,
                s.output_id.0,
            )
        });

        let min_lx = sorted
            .iter()
            .map(|s| s.logical_rect.x.round() as i32)
            .min()
            .unwrap_or(0);
        let min_ly = sorted
            .iter()
            .map(|s| s.logical_rect.y.round() as i32)
            .min()
            .unwrap_or(0);

        let mut placed: Vec<XWaylandOutputEntry> = Vec::with_capacity(sorted.len());
        for spec in sorted {
            placed.push(place_output(spec, (min_lx, min_ly), &placed));
        }
        normalize_origin(&mut placed);
        Self { entries: placed }
    }

    /// Returns all mapped independent outputs in XWayland pixel space.
    #[must_use]
    pub fn entries(&self) -> &[XWaylandOutputEntry] {
        &self.entries
    }

    /// Looks up the XWayland output entry for `output_id`.
    #[must_use]
    pub fn entry_for_output(&self, output_id: OutputId) -> Option<&XWaylandOutputEntry> {
        self.entries.iter().find(|e| e.output_id == output_id)
    }

    fn entry_for_point(
        &self,
        px: f64,
        py: f64,
        bounds: impl Fn(&XWaylandOutputEntry) -> Bounds,
    ) -> Option<&XWaylandOutputEntry> {
        if let Some(hit) = self.entries.iter().find(|entry| {
            let (rx, ry, rw, rh) = bounds(entry);
            px >= rx && py >= ry && px < rx + rw && py < ry + rh
        }) {
            return Some(hit);
        }
        self.entries.iter().min_by(|a, b| {
            let da = point_to_rect_dist_sq(px, py, bounds(a));
            let db = point_to_rect_dist_sq(px, py, bounds(b));
            da.total_cmp(&db)
        })
    }

    fn entry_for_rect(
        &self,
        rect: Bounds,
        bounds: impl Fn(&XWaylandOutputEntry) -> Bounds,
    ) -> Option<&XWaylandOutputEntry> {
        let mut best_area = 0.0;
        let mut best = None;
        for entry in &self.entries {
            let area = rect_intersection_area(rect, bounds(entry));
            if area > best_area {
                best_area = area;
                best = Some(entry);
            }
        }
        let (x, y, w, h) = rect;
        best.or_else(|| self.entry_for_point(x + w * 0.5, y + h * 0.5, bounds))
    }

    /// Finds the output entry containing logical point `(px, py)`, falling back to the nearest
    /// output entry when outside all output rectangles.
    #[must_use]
    pub fn entry_for_logical_point(&self, px: f64, py: f64) -> Option<&XWaylandOutputEntry> {
        self.entry_for_point(px, py, |e| logical_bounds(e.logical_rect))
    }

    /// Finds the output entry with the largest overlap against logical `rect`, falling back to
    /// the entry nearest its center.
    #[must_use]
    pub fn entry_for_logical_rect(&self, rect: Rect) -> Option<&XWaylandOutputEntry> {
        self.entry_for_rect(logical_bounds(rect), |e| logical_bounds(e.logical_rect))
    }

    /// Finds the output entry containing X11 pixel point `(x, y)`, falling back to the nearest
    /// output entry when outside all X11 output rectangles.
    #[must_use]
    pub fn entry_for_x11_point(&self, x: f64, y: f64) -> Option<&XWaylandOutputEntry> {
        self.entry_for_point(x, y, |e| pixel_bounds(e.x11_rect))
    }

    /// Finds the output entry with the largest overlap against X11 pixel `rect`, falling back to
    /// the entry nearest its center.
    #[must_use]
    pub fn entry_for_x11_rect(
        &self,
        rect: Rectangle<i32, Logical>,
    ) -> Option<&XWaylandOutputEntry> {
        self.entry_for_rect(pixel_bounds(rect), |e| pixel_bounds(e.x11_rect))
    }

    /// Maps a compositor logical rectangle `rect` into X11 physical pixel coordinates on
    /// `preferred_output` (falling back to the output overlapping `rect`).
    ///
    /// Edge-based rounding (`round(x1) - round(x0)`) guarantees that fullscreen and adjacent tiled
    /// windows align exactly with native output boundaries without 1px gaps or overflows.
    #[must_use]
    pub fn logical_rect_to_x11(
        &self,
        rect: Rect,
        preferred_output: Option<OutputId>,
    ) -> Rectangle<i32, Logical> {
        let Some(entry) = preferred_output
            .and_then(|oid| self.entry_for_output(oid))
            .or_else(|| self.entry_for_logical_rect(rect))
        else {
            return rounded_rect(rect);
        };
        let x0 = f64::from(entry.x11_rect.loc.x)
            + (f64::from(rect.x) - f64::from(entry.logical_rect.x)) * entry.scale_x;
        let y0 = f64::from(entry.x11_rect.loc.y)
            + (f64::from(rect.y) - f64::from(entry.logical_rect.y)) * entry.scale_y;
        let x1 = f64::from(entry.x11_rect.loc.x)
            + (f64::from(rect.x + rect.width.max(1.0)) - f64::from(entry.logical_rect.x))
                * entry.scale_x;
        let y1 = f64::from(entry.x11_rect.loc.y)
            + (f64::from(rect.y + rect.height.max(1.0)) - f64::from(entry.logical_rect.y))
                * entry.scale_y;
        let ix0 = x0.round() as i32;
        let iy0 = y0.round() as i32;
        let iw = (x1.round() as i32 - ix0).max(1);
        let ih = (y1.round() as i32 - iy0).max(1);
        Rectangle::new((ix0, iy0).into(), (iw, ih).into())
    }

    /// Maps an X11 physical pixel rectangle `rect` back into compositor logical coordinates.
    ///
    /// Selects the output containing `rect` in X11 space (preferring `preferred_output` only when
    /// `rect` does not intersect any other output or when `preferred_output` itself contains
    /// `rect`), ensuring menus and floating requests map accurately on their actual output.
    #[must_use]
    pub fn x11_rect_to_logical(
        &self,
        rect: Rectangle<i32, Logical>,
        preferred_output: Option<OutputId>,
    ) -> Rect {
        let hit_entry = self.entry_for_x11_rect(rect);
        let entry = match (
            preferred_output.and_then(|oid| self.entry_for_output(oid)),
            hit_entry,
        ) {
            (Some(pref), Some(hit)) => {
                // Keep `preferred_output` when `rect` overlaps it, or when `rect` is outside all
                // X11 outputs; switch to `hit` when the X11 rect genuinely lives on another output.
                let pref_area =
                    rect_intersection_area(pixel_bounds(rect), pixel_bounds(pref.x11_rect));
                if pref_area > 0.0 {
                    Some(pref)
                } else {
                    Some(hit)
                }
            }
            (Some(pref), None) => Some(pref),
            (None, hit) => hit,
        };

        let Some(entry) = entry else {
            return unscaled_rect(rect);
        };
        let lx = f64::from(entry.logical_rect.x)
            + f64::from(rect.loc.x - entry.x11_rect.loc.x) / entry.scale_x;
        let ly = f64::from(entry.logical_rect.y)
            + f64::from(rect.loc.y - entry.x11_rect.loc.y) / entry.scale_y;
        let lw = (f64::from(rect.size.w.max(1)) / entry.scale_x).max(1.0);
        let lh = (f64::from(rect.size.h.max(1)) / entry.scale_y).max(1.0);
        Rect::new(lx as f32, ly as f32, lw as f32, lh as f32)
    }

    pub(super) fn logical_size(
        &self,
        (width, height): (i32, i32),
        preferred_output: Option<OutputId>,
        preserve_zero: bool,
    ) -> (i32, i32) {
        let Some(entry) = preferred_output
            .and_then(|oid| self.entry_for_output(oid))
            .or_else(|| self.entries.first())
        else {
            return (width, height);
        };
        let map_dim = |v: i32, s: f64| -> i32 {
            if preserve_zero && v <= 0 {
                0
            } else {
                (f64::from(v.max(1)) / s).round().max(1.0) as i32
            }
        };
        (
            map_dim(width, entry.scale_x),
            map_dim(height, entry.scale_y),
        )
    }
}
