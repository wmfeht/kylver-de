// SPDX-License-Identifier: MIT

use std::collections::VecDeque;

use kylver_protocol::ipc::OutputSummary;

use crate::pages::displays::is_independent_output;

use super::snapping::{LogicalMonitorRect, rects_overlap_i64};

#[derive(Clone, Copy)]
enum Axis {
    Horizontal,
    Vertical,
}

impl Axis {
    const fn start(self, r: &LogicalMonitorRect) -> i32 {
        match self {
            Self::Horizontal => r.x,
            Self::Vertical => r.y,
        }
    }

    const fn extent(self, r: &LogicalMonitorRect) -> i32 {
        match self {
            Self::Horizontal => r.width,
            Self::Vertical => r.height,
        }
    }

    const fn end(self, r: &LogicalMonitorRect) -> i32 {
        self.start(r).saturating_add(self.extent(r))
    }

    fn shift(self, r: &mut LogicalMonitorRect, delta: i32) {
        match self {
            Self::Horizontal => r.x = r.x.saturating_add(delta),
            Self::Vertical => r.y = r.y.saturating_add(delta),
        }
    }

    const fn cross(self) -> Self {
        match self {
            Self::Horizontal => Self::Vertical,
            Self::Vertical => Self::Horizontal,
        }
    }

    fn cross_overlaps(self, a: &LogicalMonitorRect, b: &LogicalMonitorRect) -> bool {
        let cross = self.cross();
        let a0 = i64::from(cross.start(a));
        let a1 = a0 + i64::from(cross.extent(a).max(1));
        let b0 = i64::from(cross.start(b));
        let b1 = b0 + i64::from(cross.extent(b).max(1));
        a0 < b1 && b0 < a1
    }

    fn is_flush_after(self, before: &LogicalMonitorRect, after: &LogicalMonitorRect) -> bool {
        self.start(after) == self.end(before) && self.cross_overlaps(before, after)
    }
}

fn rects_overlap(a: &LogicalMonitorRect, b: &LogicalMonitorRect) -> bool {
    rects_overlap_i64(
        [
            i64::from(a.x),
            i64::from(a.y),
            i64::from(a.width.max(1)),
            i64::from(a.height.max(1)),
        ],
        [
            i64::from(b.x),
            i64::from(b.y),
            i64::from(b.width.max(1)),
            i64::from(b.height.max(1)),
        ],
    )
}

fn would_collide(
    idx: usize,
    candidate: &LogicalMonitorRect,
    current: &LogicalMonitorRect,
    placed: &[LogicalMonitorRect],
    target_new: &LogicalMonitorRect,
) -> bool {
    if rects_overlap(candidate, target_new) && !rects_overlap(current, target_new) {
        return true;
    }
    placed.iter().enumerate().any(|(j, other)| {
        j != idx && rects_overlap(candidate, other) && !rects_overlap(current, other)
    })
}

fn is_connected_neighbor(
    cur: &LogicalMonitorRect,
    next: &LogicalMonitorRect,
    old_target: &LogicalMonitorRect,
    axis: Axis,
) -> bool {
    if axis.is_flush_after(cur, next) {
        return true;
    }
    let cross = axis.cross();
    (cross.is_flush_after(cur, next) || cross.is_flush_after(next, cur))
        && axis.start(next) == axis.start(cur)
        && axis.start(next) >= axis.end(old_target)
}

fn collect_flush_chain(
    placed: &[LogicalMonitorRect],
    old_target: &LogicalMonitorRect,
    target_new: &LogicalMonitorRect,
    axis: Axis,
    delta: i32,
) -> Vec<bool> {
    let mut visited = vec![false; placed.len()];
    let mut queue = VecDeque::new();

    for (i, rect) in placed.iter().enumerate() {
        // Guard `start >= old.end` so growing a vertically stacked output never pushes a monitor
        // below it sideways on the horizontal pass before the vertical pass runs.
        let overlaps_grown = delta > 0
            && axis.start(rect) >= axis.end(old_target)
            && !rects_overlap(rect, old_target)
            && rects_overlap(rect, target_new);
        if axis.is_flush_after(old_target, rect) || overlaps_grown {
            visited[i] = true;
            queue.push_back(i);
        }
    }

    while let Some(cur_idx) = queue.pop_front() {
        let cur = &placed[cur_idx];
        for (j, next) in placed.iter().enumerate() {
            if !visited[j] && is_connected_neighbor(cur, next, old_target, axis) {
                visited[j] = true;
                queue.push_back(j);
            }
        }
    }

    visited
}

fn apply_axis_shift(
    placed: &mut [LogicalMonitorRect],
    old_target: &LogicalMonitorRect,
    target_new: &LogicalMonitorRect,
    axis: Axis,
    delta: i32,
) {
    let affected = collect_flush_chain(placed, old_target, target_new, axis, delta);
    let mut order: Vec<usize> = affected
        .iter()
        .enumerate()
        .filter_map(|(i, &hit)| hit.then_some(i))
        .collect();
    order.sort_by_key(|&i| {
        let c = axis.start(&placed[i]);
        if delta < 0 { c } else { c.saturating_neg() }
    });

    for i in order {
        let current = placed[i].clone();
        let mut candidate = current.clone();
        axis.shift(&mut candidate, delta);
        if !would_collide(i, &candidate, &current, placed, target_new) {
            placed[i] = candidate;
        }
    }
}

pub(crate) fn reflow_outputs_after_resize(
    outputs: &mut [OutputSummary],
    target_name: &str,
    old_rect: &LogicalMonitorRect,
    new_rect: &LogicalMonitorRect,
) {
    let dw = new_rect.width.saturating_sub(old_rect.width);
    let dh = new_rect.height.saturating_sub(old_rect.height);
    if dw == 0 && dh == 0 {
        return;
    }

    let indices: Vec<usize> = outputs
        .iter()
        .enumerate()
        .filter_map(|(idx, out)| {
            (out.name != target_name && is_independent_output(out)).then_some(idx)
        })
        .collect();
    let mut placed: Vec<LogicalMonitorRect> = indices
        .iter()
        .map(|&idx| LogicalMonitorRect::from_output(&outputs[idx]))
        .collect();

    let axes = if dw < 0 && dh > 0 {
        [(Axis::Vertical, dh), (Axis::Horizontal, dw)]
    } else {
        [(Axis::Horizontal, dw), (Axis::Vertical, dh)]
    };
    for (axis, delta) in axes {
        if delta != 0 {
            apply_axis_shift(&mut placed, old_rect, new_rect, axis, delta);
        }
    }

    for (idx, next) in indices.into_iter().zip(placed) {
        outputs[idx].x = next.x;
        outputs[idx].y = next.y;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(name: &str, x: i32, y: i32, width: u32, height: u32, scale_120: u32) -> OutputSummary {
        OutputSummary {
            name: name.to_owned(),
            x,
            y,
            width,
            height,
            scale_120,
            enabled: true,
            ..OutputSummary::default()
        }
    }

    fn pos(outputs: &[OutputSummary], name: &str) -> (i32, i32) {
        let found = outputs.iter().find(|o| o.name == name).expect("output");
        (found.x, found.y)
    }

    fn resize(outputs: &mut [OutputSummary], name: &str, mutate: impl FnOnce(&mut OutputSummary)) {
        let idx = outputs.iter().position(|o| o.name == name).expect("target");
        let old = LogicalMonitorRect::from_output(&outputs[idx]);
        mutate(&mut outputs[idx]);
        let new = LogicalMonitorRect::from_output(&outputs[idx]);
        reflow_outputs_after_resize(outputs, name, &old, &new);
    }

    #[test]
    fn horizontal_pair_stays_flush_when_rescaled_up_and_back_down() {
        let mut outputs = vec![
            out("eDP-1", 0, 0, 2560, 1600, 120),
            out("HDMI-A-1", 2560, 0, 3840, 2160, 120),
        ];

        resize(&mut outputs, "eDP-1", |o| o.scale_120 = 180);
        assert_eq!(pos(&outputs, "eDP-1"), (0, 0));
        assert_eq!(pos(&outputs, "HDMI-A-1"), (1707, 0));

        resize(&mut outputs, "eDP-1", |o| o.scale_120 = 120);
        assert_eq!(pos(&outputs, "eDP-1"), (0, 0));
        assert_eq!(pos(&outputs, "HDMI-A-1"), (2560, 0));
    }

    #[test]
    fn three_monitor_horizontal_chain_and_vertical_stack_reflow() {
        let mut row = vec![
            out("DP-1", 0, 0, 1920, 1080, 120),
            out("DP-2", 1920, 0, 1920, 1080, 120),
            out("DP-3", 3840, 0, 1920, 1080, 120),
        ];
        resize(&mut row, "DP-1", |o| o.scale_120 = 180);
        assert_eq!(pos(&row, "DP-2"), (1280, 0));
        assert_eq!(pos(&row, "DP-3"), (3200, 0));
        resize(&mut row, "DP-1", |o| o.scale_120 = 120);
        assert_eq!(pos(&row, "DP-2"), (1920, 0));
        assert_eq!(pos(&row, "DP-3"), (3840, 0));

        resize(&mut row, "DP-2", |o| o.scale_120 = 180);
        assert_eq!(pos(&row, "DP-1"), (0, 0));
        assert_eq!(pos(&row, "DP-2"), (1920, 0));
        assert_eq!(pos(&row, "DP-3"), (3200, 0));

        let mut stack = vec![
            out("eDP-1", 0, 0, 2560, 1440, 120),
            out("DP-1", 0, 1440, 2560, 1440, 120),
        ];
        resize(&mut stack, "eDP-1", |o| o.scale_120 = 180);
        assert_eq!(pos(&stack, "DP-1"), (0, 960));
        resize(&mut stack, "eDP-1", |o| o.scale_120 = 120);
        assert_eq!(pos(&stack, "DP-1"), (0, 1440));
    }

    #[test]
    fn mode_change_and_quarter_turn_rotations_reflow_right_and_bottom() {
        let mut outputs = vec![
            out("eDP-1", 0, 0, 2560, 1600, 120),
            out("DP-1", 2560, 0, 1920, 1080, 120),
            out("HDMI-A-1", 0, 1600, 1920, 1080, 120),
        ];
        resize(&mut outputs, "eDP-1", |o| {
            o.width = 1920;
            o.height = 1200;
        });
        assert_eq!(pos(&outputs, "DP-1"), (1920, 0));
        assert_eq!(pos(&outputs, "HDMI-A-1"), (0, 1200));

        resize(&mut outputs, "eDP-1", |o| o.transform = 1);
        assert_eq!(pos(&outputs, "DP-1"), (1200, 0));
        assert_eq!(pos(&outputs, "HDMI-A-1"), (0, 1920));

        resize(&mut outputs, "eDP-1", |o| o.transform = 3);
        assert_eq!(pos(&outputs, "DP-1"), (1200, 0));
        assert_eq!(pos(&outputs, "HDMI-A-1"), (0, 1920));

        resize(&mut outputs, "eDP-1", |o| o.transform = 0);
        assert_eq!(pos(&outputs, "DP-1"), (1920, 0));
        assert_eq!(pos(&outputs, "HDMI-A-1"), (0, 1200));
    }

    #[test]
    fn unrelated_disabled_and_mirrored_outputs_are_untouched() {
        let mut disabled = out("DP-2", 2560, 0, 1920, 1080, 120);
        disabled.enabled = false;
        let mut mirrored = out("DP-3", 2560, 0, 1920, 1080, 120);
        mirrored.mirror_of = Some("eDP-1".to_owned());

        let mut outputs = vec![
            out("LEFT", -1920, 0, 1920, 1080, 120),
            out("eDP-1", 0, 0, 2560, 1600, 120),
            out("HDMI-A-1", 2560, 0, 3840, 2160, 120),
            out("GAP", 7000, 0, 1920, 1080, 120),
            out("BELOW_OFFSET", 2560, 2500, 1920, 1080, 120),
            disabled,
            mirrored,
        ];

        resize(&mut outputs, "eDP-1", |o| o.scale_120 = 180);
        assert_eq!(pos(&outputs, "LEFT"), (-1920, 0));
        assert_eq!(pos(&outputs, "HDMI-A-1"), (1707, 0));
        assert_eq!(pos(&outputs, "GAP"), (7000, 0));
        assert_eq!(pos(&outputs, "BELOW_OFFSET"), (2560, 2500));
        assert_eq!(pos(&outputs, "DP-2"), (2560, 0));
        assert_eq!(pos(&outputs, "DP-3"), (2560, 0));
    }

    #[test]
    fn growing_past_small_gap_pushes_overlapped_monitor_without_pushing_vertical_neighbour_sideways()
     {
        let mut h_gap = vec![
            out("eDP-1", 0, 0, 2560, 1600, 180),
            out("HDMI-A-1", 2000, 0, 3840, 2160, 120),
            out("DP-2", 5840, 0, 1920, 1080, 120),
        ];
        resize(&mut h_gap, "eDP-1", |o| o.scale_120 = 120);
        assert_eq!(pos(&h_gap, "HDMI-A-1"), (2853, 0));
        assert_eq!(pos(&h_gap, "DP-2"), (6693, 0));

        let mut v_gap = vec![
            out("eDP-1", 0, 0, 2560, 1600, 180),
            out("DP-1", 0, 1200, 1920, 1080, 120),
        ];
        resize(&mut v_gap, "eDP-1", |o| o.scale_120 = 120);
        assert_eq!(pos(&v_gap, "DP-1"), (0, 1733));
    }

    #[test]
    fn rotation_with_taller_right_monitor_keeps_neighbors_flush() {
        let mut outputs = vec![
            out("eDP-1", 0, 0, 1920, 1080, 120),
            out("DP-1", 1920, 0, 2560, 1440, 120),
            out("HDMI-A-1", 0, 1080, 1920, 1080, 120),
        ];

        resize(&mut outputs, "eDP-1", |o| o.transform = 1);
        assert_eq!(pos(&outputs, "DP-1"), (1080, 0));
        assert_eq!(pos(&outputs, "HDMI-A-1"), (0, 1920));

        resize(&mut outputs, "eDP-1", |o| o.transform = 0);
        assert_eq!(pos(&outputs, "DP-1"), (1920, 0));
        assert_eq!(pos(&outputs, "HDMI-A-1"), (0, 1080));
    }

    #[test]
    fn l_shape_stays_flush_and_aligned_on_horizontal_shrink_and_grow() {
        let mut outputs = vec![
            out("A", 0, 0, 1920, 1080, 120),
            out("B", 1920, 0, 1920, 1080, 120),
            out("C", 1920, 1080, 1920, 1080, 120),
            out("GAP", 5000, 0, 1920, 1080, 120),
            out("GAP_BELOW", 1920, 2500, 1920, 1080, 120),
        ];

        resize(&mut outputs, "A", |o| o.width = 1280);
        assert_eq!(pos(&outputs, "B"), (1280, 0));
        assert_eq!(pos(&outputs, "C"), (1280, 1080));
        assert_eq!(pos(&outputs, "GAP"), (5000, 0));
        assert_eq!(pos(&outputs, "GAP_BELOW"), (1920, 2500));

        resize(&mut outputs, "A", |o| o.width = 1920);
        assert_eq!(pos(&outputs, "B"), (1920, 0));
        assert_eq!(pos(&outputs, "C"), (1920, 1080));
        assert_eq!(pos(&outputs, "GAP"), (5000, 0));
        assert_eq!(pos(&outputs, "GAP_BELOW"), (1920, 2500));
    }

    #[test]
    fn rigid_grid_avoids_overlap_when_top_left_shrinks_horizontally() {
        let mut outputs = vec![
            out("A", 0, 0, 1920, 1080, 120),
            out("B", 1920, 0, 1920, 1080, 120),
            out("C", 0, 1080, 1920, 1080, 120),
            out("D", 1920, 1080, 1920, 1080, 120),
            out("GAP", 5000, 1080, 1920, 1080, 120),
        ];

        resize(&mut outputs, "A", |o| o.width = 1280);
        assert_eq!(pos(&outputs, "B"), (1280, 0));
        assert_eq!(pos(&outputs, "C"), (0, 1080));
        assert_eq!(pos(&outputs, "D"), (1920, 1080));
        assert_eq!(pos(&outputs, "GAP"), (5000, 1080));

        let rects: Vec<LogicalMonitorRect> = outputs
            .iter()
            .map(LogicalMonitorRect::from_output)
            .collect();
        for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                assert!(
                    !rects_overlap(&rects[i], &rects[j]),
                    "outputs {} and {} overlap",
                    outputs[i].name,
                    outputs[j].name
                );
            }
        }
    }
}
