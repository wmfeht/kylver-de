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
    }

    #[test]
    fn unchanged_size_moves_nothing() {
        let old = rect(0, 0, 2560, 1600);
        assert_eq!(
            reflow_after_resize(old, Size::new(2560, 1600), (2560, 0)),
            None
        );
    }
}
