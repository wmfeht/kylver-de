// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::OutputSummary;

/// Logical pixel snap threshold for [`snap_monitor_position`].
pub const MONITOR_SNAP_THRESHOLD_PX: i32 = 24;

/// Logical monitor rectangle in multi-monitor compositor desktop coordinates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogicalMonitorRect {
    /// Output connector name (e.g. `"eDP-1"`, `"DP-1"`).
    pub name: String,
    /// Logical X coordinate.
    pub x: i32,
    /// Logical Y coordinate.
    pub y: i32,
    /// Logical width in pixels (`>= 1`).
    pub width: i32,
    /// Logical height in pixels (`>= 1`).
    pub height: i32,
}

impl LogicalMonitorRect {
    /// Computes the logical monitor rectangle from an [`OutputSummary`], accounting for
    /// fractional scale (`scale_120`) and quarter-turn rotation (`transform % 2 == 1` swaps
    /// width and height).
    #[must_use]
    pub fn from_output(output: &OutputSummary) -> Self {
        let scale = (f64::from(output.scale_120.max(1)) / 120.0).max(0.25);
        let (phys_w, phys_h) = if output.transform % 2 == 1 {
            (output.height, output.width)
        } else {
            (output.width, output.height)
        };
        let width = ((f64::from(phys_w) / scale).round() as i32).max(1);
        let height = ((f64::from(phys_h) / scale).round() as i32).max(1);
        Self {
            name: output.name.clone(),
            x: output.x,
            y: output.y,
            width,
            height,
        }
    }
}

pub(super) fn rects_overlap_i64(a: [i64; 4], b: [i64; 4]) -> bool {
    a[0] < b[0] + b[2] && a[0] + a[2] > b[0] && a[1] < b[1] + b[3] && a[1] + a[3] > b[1]
}

fn overlaps_any(
    (x, y): (i32, i32),
    dragged: &LogicalMonitorRect,
    others: &[&LogicalMonitorRect],
) -> bool {
    let (w, h) = (dragged.width, dragged.height);
    let a = [
        i64::from(x),
        i64::from(y),
        i64::from(w.max(1)),
        i64::from(h.max(1)),
    ];
    others.iter().any(|o| {
        rects_overlap_i64(
            a,
            [
                i64::from(o.x),
                i64::from(o.y),
                i64::from(o.width.max(1)),
                i64::from(o.height.max(1)),
            ],
        )
    })
}

fn dist_sq_i128(ax: i32, ay: i32, bx: i32, by: i32) -> i128 {
    let dx = i128::from(ax) - i128::from(bx);
    let dy = i128::from(ay) - i128::from(by);
    dx * dx + dy * dy
}

fn snap_axis(start: i32, size: i32, peers: impl Iterator<Item = (i32, i32)>) -> i32 {
    let threshold = i64::from(MONITOR_SNAP_THRESHOLD_PX);
    peers
        .flat_map(|(near, extent)| {
            let far = near.saturating_add(extent.max(1));
            [
                near,
                far.saturating_sub(size),
                far,
                near.saturating_sub(size),
            ]
        })
        .map(|pos| ((i64::from(start) - i64::from(pos)).abs(), pos))
        .filter(|&(distance, _)| distance <= threshold)
        .min()
        .map_or(start, |(_, pos)| pos)
}

fn nearest_free(
    dragged: &LogicalMonitorRect,
    peers: &[&LogicalMonitorRect],
    candidates: impl IntoIterator<Item = (i32, i32)>,
) -> Option<(i32, i32)> {
    candidates
        .into_iter()
        .filter(|&pos| !overlaps_any(pos, dragged, peers))
        .min_by_key(|&(x, y)| (dist_sq_i128(x, y, dragged.x, dragged.y), x, y))
}

/// Computes a snapped, non-overlapping logical `(x, y)` position for `dragged` relative to
/// `others`.
///
/// - Snaps left/right/top/bottom edges (alignment and adjacency) within
///   [`MONITOR_SNAP_THRESHOLD_PX`] (`24` logical px).
/// - Guarantees the returned rectangle does not overlap any rectangle in `others`, pushing to
///   the nearest non-overlapping edge when an overlap would otherwise occur.
#[must_use]
pub fn snap_monitor_position(
    dragged: &LogicalMonitorRect,
    others: &[LogicalMonitorRect],
) -> (i32, i32) {
    let w = dragged.width.max(1);
    let h = dragged.height.max(1);
    let peers: Vec<&LogicalMonitorRect> =
        others.iter().filter(|o| o.name != dragged.name).collect();
    if peers.is_empty() {
        return (dragged.x, dragged.y);
    }

    let snapped_x = snap_axis(dragged.x, w, peers.iter().map(|o| (o.x, o.width)));
    let snapped_y = snap_axis(dragged.y, h, peers.iter().map(|o| (o.y, o.height)));
    if !overlaps_any((snapped_x, snapped_y), dragged, &peers) {
        return (snapped_x, snapped_y);
    }
    // Check single-axis snaps before falling back to full non-overlap edge resolution.
    nearest_free(
        dragged,
        &peers,
        [(snapped_x, dragged.y), (dragged.x, snapped_y)],
    )
    .unwrap_or_else(|| resolve_overlap(dragged, &peers, (snapped_x, snapped_y)))
}

fn resolve_overlap(
    dragged: &LogicalMonitorRect,
    peers: &[&LogicalMonitorRect],
    (snapped_x, snapped_y): (i32, i32),
) -> (i32, i32) {
    let w = dragged.width.max(1);
    let h = dragged.height.max(1);
    let mut candidates: Vec<(i32, i32)> = Vec::with_capacity(peers.len() * 16 + 4);
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;

    for o in peers {
        let ow = o.width.max(1);
        let oh = o.height.max(1);
        let right = o.x.saturating_add(ow);
        let bottom = o.y.saturating_add(oh);
        min_x = min_x.min(o.x);
        min_y = min_y.min(o.y);
        max_x = max_x.max(right);
        max_y = max_y.max(bottom);

        let left_x = o.x.saturating_sub(w);
        let above_y = o.y.saturating_sub(h);
        let align_bottom_y = bottom.saturating_sub(h);
        let align_right_x = right.saturating_sub(w);

        candidates.extend([
            (left_x, snapped_y),
            (left_x, dragged.y),
            (left_x, o.y),
            (left_x, align_bottom_y),
            (right, snapped_y),
            (right, dragged.y),
            (right, o.y),
            (right, align_bottom_y),
            (snapped_x, above_y),
            (dragged.x, above_y),
            (o.x, above_y),
            (align_right_x, above_y),
            (snapped_x, bottom),
            (dragged.x, bottom),
            (o.x, bottom),
            (align_right_x, bottom),
        ]);
    }

    // Guaranteed non-overlapping fallback positions outside the combined bounding box.
    candidates.extend([
        (min_x.saturating_sub(w), snapped_y),
        (max_x, snapped_y),
        (snapped_x, min_y.saturating_sub(h)),
        (snapped_x, max_y),
    ]);

    nearest_free(dragged, peers, candidates).unwrap_or((max_x, dragged.y))
}
