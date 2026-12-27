// SPDX-License-Identifier: MIT

use std::collections::HashMap;

pub const SHELF_DRAG_ACTIVATE_THRESHOLD_PX: f32 = 6.0;
const SHELF_OUTSIDE_MARGIN_PX: f32 = 24.0;

#[derive(Clone, Debug, PartialEq)]
pub struct ActiveShelfDrag {
    pub item_id: String,
    pub label: String,
    pub source_index: usize,
    pub start_window: [f32; 2],
    pub pointer_window: [f32; 2],
    pub dragging: bool,
    pub target_index: Option<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct PinShelfDragState {
    pub active: Option<ActiveShelfDrag>,
    tile_rects: HashMap<String, [f32; 4]>,
    shelf_rect: Option<[f32; 4]>,
}

impl PinShelfDragState {
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active.is_some()
    }

    #[must_use]
    pub fn is_dragging(&self) -> bool {
        self.active.as_ref().is_some_and(|drag| drag.dragging)
    }

    #[must_use]
    pub fn active_item_id(&self) -> Option<&str> {
        self.active.as_ref().map(|drag| drag.item_id.as_str())
    }

    pub fn cancel(&mut self) -> bool {
        self.active.take().is_some()
    }

    pub fn retain_ids<'a>(&mut self, ids: impl IntoIterator<Item = &'a str>) {
        let keep: std::collections::HashSet<&str> = ids.into_iter().collect();
        self.tile_rects.retain(|id, _| keep.contains(id.as_str()));
    }

    pub fn record_shelf_rect(&mut self, rect: [f32; 4]) -> bool {
        if self.is_dragging() || self.shelf_rect.is_some_and(|prev| rects_close(prev, rect)) {
            return false;
        }
        self.shelf_rect = Some(rect);
        true
    }

    pub fn record_tile_rect(&mut self, id: &str, rect: [f32; 4]) -> bool {
        if self.is_dragging()
            || self
                .tile_rects
                .get(id)
                .is_some_and(|prev| rects_close(*prev, rect))
        {
            return false;
        }
        self.tile_rects.insert(id.to_owned(), rect);
        true
    }

    #[must_use]
    pub fn tile_rect(&self, id: &str) -> Option<[f32; 4]> {
        self.tile_rects.get(id).copied()
    }

    #[must_use]
    pub const fn shelf_rect(&self) -> Option<[f32; 4]> {
        self.shelf_rect
    }

    #[must_use]
    pub fn grab_offset(&self, active: &ActiveShelfDrag) -> [f32; 2] {
        let Some(rect) = self.tile_rects.get(&active.item_id) else {
            return [0.0, 0.0];
        };
        [
            active.start_window[0] - rect[0],
            active.start_window[1] - rect[1],
        ]
    }

    #[must_use]
    pub fn pointer_in_bounds(&self, pointer: [f32; 2]) -> bool {
        if !pointer[0].is_finite() || !pointer[1].is_finite() {
            return false;
        }
        self.shelf_rect
            .is_none_or(|bounds| point_in_expanded_rect(pointer, bounds, SHELF_OUTSIDE_MARGIN_PX))
    }

    fn nearest_slot(&self, ids: &[String], pointer: [f32; 2]) -> Option<(usize, bool)> {
        let mut best: Option<(f32, usize, bool)> = None;
        for (idx, id) in ids.iter().enumerate() {
            let Some(&rect) = self.tile_rects.get(id) else {
                continue;
            };
            let cx = rect[0] + rect[2] * 0.5;
            let cy = rect[1] + rect[3] * 0.5;
            let dist = (pointer[0] - cx).hypot(pointer[1] - cy);
            if best.is_none_or(|(prev_dist, _, _)| dist < prev_dist) {
                best = Some((dist, idx, pointer[0] > cx));
            }
        }
        best.map(|(_, idx, after)| (idx, after))
    }

    #[must_use]
    pub fn resolve_drop_index(&self, ids: &[String], pointer: [f32; 2]) -> Option<usize> {
        if ids.is_empty() || !self.pointer_in_bounds(pointer) {
            return None;
        }
        let (idx, after) = self.nearest_slot(ids, pointer)?;
        Some((idx + usize::from(after)).min(ids.len()))
    }

    #[must_use]
    pub fn compute_drop_target(
        &self,
        source_index: usize,
        ids: &[String],
        pointer: [f32; 2],
    ) -> Option<(String, bool, usize)> {
        let insert = self.resolve_drop_index(ids, pointer)?;
        let final_index = if source_index < insert {
            insert.saturating_sub(1)
        } else {
            insert
        }
        .min(ids.len().saturating_sub(1));
        if final_index == source_index {
            return None;
        }
        let target_id = ids.get(final_index)?.clone();
        let after = final_index > source_index;
        Some((target_id, after, final_index))
    }

    fn active_reorder_pair(&self, len: usize) -> Option<(usize, usize)> {
        let active = self.active.as_ref().filter(|d| d.dragging)?;
        let target = active.target_index?;
        let in_range = active.source_index < len && target < len;
        (in_range && active.source_index != target).then_some((active.source_index, target))
    }

    #[must_use]
    pub fn visual_order(&self, len: usize) -> Vec<usize> {
        let mut order: Vec<usize> = (0..len).collect();
        let Some((src, target)) = self.active_reorder_pair(len) else {
            return order;
        };
        let moved = order.remove(src);
        order.insert(target, moved);
        order
    }
}

fn point_in_expanded_rect(point: [f32; 2], rect: [f32; 4], margin: f32) -> bool {
    point[0] >= rect[0] - margin
        && point[0] <= rect[0] + rect[2] + margin
        && point[1] >= rect[1] - margin
        && point[1] <= rect[1] + rect[3] + margin
}

fn rects_close(a: [f32; 4], b: [f32; 4]) -> bool {
    (a[0] - b[0]).abs() <= 0.5
        && (a[1] - b[1]).abs() <= 0.5
        && (a[2] - b[2]).abs() <= 0.5
        && (a[3] - b[3]).abs() <= 0.5
}

#[must_use]
pub fn shelf_drag_activated(active: &ActiveShelfDrag, pointer: [f32; 2]) -> bool {
    let dx = pointer[0] - active.start_window[0];
    let dy = pointer[1] - active.start_window[1];
    active.dragging || dx.hypot(dy) >= SHELF_DRAG_ACTIVATE_THRESHOLD_PX
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_drop_across_rows_and_cancels_outside_shelf() {
        let mut drag = PinShelfDragState::default();
        drag.record_shelf_rect([0.0, 0.0, 712.0, 180.0]);
        let ids: Vec<String> = (1..=6).map(|n| format!("apps.a{n}")).collect();
        for (i, id) in ids.iter().enumerate() {
            let col = (i % 5) as f32;
            let row = (i / 5) as f32;
            drag.record_tile_rect(id, [col * 140.0, row * 94.0, 132.0, 86.0]);
        }

        // Dropping outside cancels.
        assert_eq!(drag.compute_drop_target(0, &ids, [400.0, 400.0]), None);

        // Dragging tile 0 onto right half of tile 5 (row 2 col 1).
        let target = drag
            .compute_drop_target(0, &ids, [100.0, 130.0])
            .expect("drop target");
        assert_eq!(target, ("apps.a6".to_owned(), true, 5));

        // Visual order shifts intervening pins left.
        drag.active = Some(ActiveShelfDrag {
            item_id: "apps.a1".to_owned(),
            label: "A1".to_owned(),
            source_index: 0,
            start_window: [50.0, 40.0],
            pointer_window: [100.0, 130.0],
            dragging: true,
            target_index: Some(5),
        });
        assert_eq!(drag.visual_order(6), vec![1, 2, 3, 4, 5, 0]);

        // Slot coordinates stay frozen while dragging so preview relayout cannot oscillate.
        let orig_rect = drag.tile_rect("apps.a1");
        assert!(!drag.record_tile_rect("apps.a1", [100.0, 94.0, 132.0, 86.0]));
        assert_eq!(drag.tile_rect("apps.a1"), orig_rect);
    }
}
