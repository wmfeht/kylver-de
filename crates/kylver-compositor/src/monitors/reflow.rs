// SPDX-License-Identifier: MIT

//! Keeps a monitor arrangement intact when one output's logical size changes.
//!
//! Changing an output's scale, mode, or rotation changes its logical size while its top-left
//! corner stays put. Without adjusting the others, a monitor that sat flush against its right or
//! bottom edge is left behind with a gap (or now overlaps it). [`reflow_after_resize`] moves every
//! output that lies past the resized output's old right edge by the width delta, and every output
//! past its old bottom edge by the height delta, so neighbours stay contiguous.

use kylver_core::Size;

/// An output's logical rectangle in global compositor space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogicalOutputRect {
    /// Left edge in logical pixels.
    pub x: i32,
    /// Top edge in logical pixels.
    pub y: i32,
    /// Logical size.
    pub size: Size,
}

impl LogicalOutputRect {
    const fn right(self) -> i32 {
        self.x.saturating_add(self.size.width)
    }

    const fn bottom(self) -> i32 {
        self.y.saturating_add(self.size.height)
    }

    fn with_origin(self, x: i32, y: i32) -> Self {
        Self {
            x,
            y,
            size: self.size,
        }
    }

    fn overlaps(self, other: Self) -> bool {
        let ax1 = i64::from(self.x);
        let ay1 = i64::from(self.y);
        let ax2 = ax1 + i64::from(self.size.width);
        let ay2 = ay1 + i64::from(self.size.height);
        let bx1 = i64::from(other.x);
        let by1 = i64::from(other.y);
        let bx2 = bx1 + i64::from(other.size.width);
        let by2 = by1 + i64::from(other.size.height);
        ax1 < bx2 && bx1 < ax2 && ay1 < by2 && by1 < ay2
    }
}

/// Returns the new `(x, y)` for an output at `(x, y)` after another output's logical rectangle
/// changed from `old` to `new_size` (top-left fixed), or `None` when it does not move.
#[must_use]
pub fn reflow_after_resize(
    old: LogicalOutputRect,
    new_size: Size,
    other: (i32, i32),
) -> Option<(i32, i32)> {
    let dw = new_size.width.saturating_sub(old.size.width);
    let dh = new_size.height.saturating_sub(old.size.height);
    let (x, y) = other;
    let nx = if dw != 0 && x >= old.right() {
        x.saturating_add(dw)
    } else {
        x
    };
    let ny = if dh != 0 && y >= old.bottom() {
        y.saturating_add(dh)
    } else {
        y
    };
    ((nx, ny) != other).then_some((nx, ny))
}

/// Plans non-overlapping new `(x, y)` origins for all `others` after an output resized from `old`
/// to `new_size` (top-left fixed).
///
/// Resolves horizontal then vertical shifts in sweep order (closest-first when shrinking,
/// farthest-first when growing) and skips any individual axis shift that would introduce a new
/// overlap with the resized output or another neighbour (e.g. pulling a monitor stacked below a
/// right-hand neighbour up into it).
#[must_use]
pub fn resolve_reflow_positions(
    old: LogicalOutputRect,
    new_size: Size,
    others: &[LogicalOutputRect],
) -> Vec<Option<(i32, i32)>> {
    let target_new = LogicalOutputRect {
        x: old.x,
        y: old.y,
        size: new_size,
    };
    let mut placed: Vec<LogicalOutputRect> = others.to_vec();
    let dw = new_size.width.saturating_sub(old.size.width);
    let dh = new_size.height.saturating_sub(old.size.height);

    if dw != 0 {
        apply_axis_shift(&mut placed, target_new, old.right(), dw, true);
    }
    if dh != 0 {
        apply_axis_shift(&mut placed, target_new, old.bottom(), dh, false);
    }

    others
        .iter()
        .zip(placed)
        .map(|(orig, next)| ((next.x, next.y) != (orig.x, orig.y)).then_some((next.x, next.y)))
        .collect()
}

fn apply_axis_shift(
    placed: &mut [LogicalOutputRect],
    target_new: LogicalOutputRect,
    edge: i32,
    delta: i32,
    horizontal: bool,
) {
    let coord = |r: LogicalOutputRect| if horizontal { r.x } else { r.y };
    let mut order: Vec<usize> = (0..placed.len()).collect();
    order.sort_by_key(|&i| {
        let c = coord(placed[i]);
        if delta < 0 { c } else { c.saturating_neg() }
    });
    for i in order {
        let current = placed[i];
        if coord(current) < edge {
            continue;
        }
        let candidate = if horizontal {
            current.with_origin(current.x.saturating_add(delta), current.y)
        } else {
            current.with_origin(current.x, current.y.saturating_add(delta))
        };
        let collides_target = candidate.overlaps(target_new) && !current.overlaps(target_new);
        let collides_other = placed
            .iter()
            .enumerate()
            .any(|(j, &other)| j != i && candidate.overlaps(other) && !current.overlaps(other));
        if !collides_target && !collides_other {
            placed[i] = candidate;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> LogicalOutputRect {
        LogicalOutputRect {
            x,
            y,
            size: Size::new(w, h),
        }
    }

    #[test]
    fn right_neighbour_follows_a_shrinking_left_output() {
        // eDP-1 2560x1600 at 0,0 goes to 1.25x (2048x1280); HDMI-A-1 sat flush at x=2560.
        let old = rect(0, 0, 2560, 1600);
        assert_eq!(
            reflow_after_resize(old, Size::new(2048, 1280), (2560, 0)),
            Some((2048, 0))
        );
    }

    #[test]
    fn right_neighbour_follows_a_growing_left_output() {
        let old = rect(0, 0, 2048, 1280);
        assert_eq!(
            reflow_after_resize(old, Size::new(2560, 1600), (2048, 0)),
            Some((2560, 0))
        );
    }

    #[test]
    fn outputs_left_of_or_above_the_resized_output_stay_put() {
        // HDMI-A-1 at x=2560 changes scale; eDP-1 to its left must not move.
        let old = rect(2560, 0, 3840, 2160);
        assert_eq!(
            reflow_after_resize(old, Size::new(2560, 1440), (0, 0)),
            None
        );
    }

    #[test]
    fn bottom_neighbour_follows_a_height_change() {
        let old = rect(0, 0, 2560, 1440);
        assert_eq!(
            reflow_after_resize(old, Size::new(1707, 960), (0, 1440)),
            Some((0, 960))
        );
    }

    #[test]
    fn diagonal_neighbour_moves_on_both_axes() {
        let old = rect(0, 0, 1920, 1080);
        assert_eq!(
            reflow_after_resize(old, Size::new(1280, 720), (1920, 1080)),
            Some((1280, 720))
        );
        assert_eq!(
            resolve_reflow_positions(old, Size::new(1280, 720), &[rect(1920, 1080, 1920, 1080)]),
            vec![Some((1280, 720))]
        );
    }

    #[test]
    fn unchanged_size_moves_nothing() {
        let old = rect(0, 0, 2560, 1600);
        assert_eq!(
            reflow_after_resize(old, Size::new(2560, 1600), (2560, 0)),
            None
        );
    }

    #[test]
    fn multi_row_grid_prevents_pulling_lower_right_monitor_into_upper_right() {
        // 3-monitor L-shape: A(0,0), B(1920,0), D(1920,1080).
        // Shrinking A to 1500x800 shifts B and D left together while keeping D flush below B.
        let old = rect(0, 0, 1920, 1080);
        let l_shape = [rect(1920, 0, 1920, 1080), rect(1920, 1080, 1920, 1080)];
        assert_eq!(
            resolve_reflow_positions(old, Size::new(1500, 800), &l_shape),
            vec![Some((1500, 0)), Some((1500, 1080))]
        );

        // Rigid 2x2 grid of equal-size monitors: A(0,0), B(1920,0), C(0,1080), D(1920,1080).
        // Moving B left to x=1500 makes moving C up (into B) or D left (into C) overlap.
        let grid = [
            rect(1920, 0, 1920, 1080),
            rect(0, 1080, 1920, 1080),
            rect(1920, 1080, 1920, 1080),
        ];
        assert_eq!(
            resolve_reflow_positions(old, Size::new(1500, 800), &grid),
            vec![Some((1500, 0)), None, None]
        );
    }

    #[test]
    fn negative_coordinates_reflow_right_neighbour_and_keep_left_fixed() {
        let old = rect(-2000, 0, 2000, 1000);
        let others = [rect(-4000, 0, 2000, 1000), rect(0, 0, 1920, 1080)];
        assert_eq!(
            resolve_reflow_positions(old, Size::new(1500, 1000), &others),
            vec![None, Some((-500, 0))]
        );
    }
}
