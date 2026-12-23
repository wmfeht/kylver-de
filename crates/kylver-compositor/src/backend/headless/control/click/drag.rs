// SPDX-License-Identifier: MIT

use super::Pixel;

const MAX_SPAN: u32 = 4096;
const MAX_MOTIONS: u32 = 32;

pub(super) fn valid([x, y]: Pixel, [end_x, end_y]: Pixel) -> bool {
    (1..=MAX_SPAN).contains(&x.abs_diff(end_x).max(y.abs_diff(end_y)))
}

fn step(value: u32, end: u32) -> u32 {
    if value < end { value + 1 } else { value - 1 }
}

pub(super) fn path<T>(
    start: Pixel,
    end: Pixel,
    mut check: impl FnMut(Pixel) -> Option<T>,
) -> Option<Vec<T>> {
    let dx = start[0].abs_diff(end[0]);
    let dy = start[1].abs_diff(end[1]);
    let stride = (dx + dy).div_ceil(MAX_MOTIONS);
    let mut motions = Vec::new();
    let mut point = start;
    let mut count = 0u32;
    while point != end {
        // Compare the next two grid crossings on a line between pixel centers.
        let x = (2 * point[0].abs_diff(start[0]) + 1) * dy;
        let y = (2 * point[1].abs_diff(start[1]) + 1) * dx;
        if x <= y {
            point[0] = step(point[0], end[0]);
        }
        if y <= x {
            point[1] = step(point[1], end[1]);
        }
        let location = check(point)?;
        count += 1;
        if count.is_multiple_of(stride) || point == end {
            motions.push(location);
        }
    }
    Some(motions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_thin_diagonal_obstacles_in_both_directions() {
        let points = [[0, 0], [1, 0], [1, 1], [2, 1]];
        assert_eq!(
            path(points[0], points[3], Some).as_deref(),
            Some(&points[1..])
        );
        assert!(path(points[3], points[0], |p| (p != [1, 0]).then_some(p)).is_none());
        assert_eq!(path([2, 1], [0, 3], Some), Some(vec![[1, 2], [0, 3]]));
    }

    #[test]
    fn bounds_motion_count_without_skipping_hit_tests() {
        assert!(!valid([0, 0], [0, 0]));
        assert!(!valid([u32::MAX, 0], [1, 0]));
        let end = [0, MAX_SPAN];
        assert!(valid([0, 0], end));
        let mut checked = 0;
        let motions = path([0, 0], end, |point| {
            checked += 1;
            Some(point)
        })
        .expect("accepted path");
        assert_eq!(checked, MAX_SPAN);
        assert_eq!(motions.len(), MAX_MOTIONS as usize);
        assert_eq!(motions.last(), Some(&end));
    }
}
