// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_kit::{IconName, KylverLook};
use rune::{El, col, el, row, text};

use crate::controls::{BadgeTone, badge_pill, body_font, row_desc_font};
use crate::host::PinnedItemSummary;

pub const PIN_DRAG_ACTIVATE_THRESHOLD_PX: f32 = 4.0;
const GHOST_MIN_WIDTH: f32 = 220.0;
const GHOST_MAX_WIDTH: f32 = 420.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinDropTarget {
    pub target_id: String,
    pub after: bool,
    pub effective: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActivePinnedItemDrag {
    pub item_id: String,
    pub label: String,
    pub folder_id: Option<String>,
    pub start_window: [f32; 2],
    pub pointer_window: [f32; 2],
    pub grab_offset: [f32; 2],
    pub ghost_width: f32,
    pub dragging: bool,
    pub drop_target: Option<PinDropTarget>,
}

impl ActivePinnedItemDrag {
    #[must_use]
    pub fn is_effective_drop(&self) -> bool {
        self.drop_target.as_ref().is_some_and(|t| t.effective)
    }
}

#[derive(Clone, Debug, Default)]
pub struct PinnedItemDragState {
    pub active: Option<ActivePinnedItemDrag>,
    row_rects: BTreeMap<String, [f32; 4]>,
}

impl PinnedItemDragState {
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    #[must_use]
    pub fn is_dragging(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.dragging)
    }

    #[must_use]
    pub fn active_item_id(&self) -> Option<&str> {
        self.active.as_ref().map(|a| a.item_id.as_str())
    }

    #[must_use]
    pub fn row_rect(&self, id: &str) -> Option<[f32; 4]> {
        self.row_rects.get(id).copied()
    }

    pub fn record_row_rect(&mut self, id: &str, rect: [f32; 4]) -> bool {
        if let Some(prev) = self.row_rects.get(id)
            && rects_close(*prev, rect)
        {
            return false;
        }
        self.row_rects.insert(id.to_owned(), rect);
        true
    }

    pub fn clear_geometry(&mut self) {
        self.row_rects.clear();
    }

    pub fn cancel(&mut self) -> bool {
        self.active.take().is_some()
    }

    #[must_use]
    pub fn resolve_drop_target(
        &self,
        active: &ActivePinnedItemDrag,
        items: &[PinnedItemSummary],
        pointer_y: f32,
    ) -> Option<PinDropTarget> {
        let (src_slot, mut candidates) = match active.folder_id.as_deref() {
            Some(fid) => folder_drop_candidates(&self.row_rects, items, &active.item_id, fid),
            None => top_level_drop_candidates(&self.row_rects, items, &active.item_id),
        };
        if candidates.is_empty() {
            return None;
        }
        candidates.sort_by(|a, b| a.top.total_cmp(&b.top));

        for candidate in &candidates {
            if pointer_y < candidate.mid_y() {
                return Some(build_drop_target(candidate, src_slot, false));
            }
        }
        candidates
            .last()
            .map(|candidate| build_drop_target(candidate, src_slot, true))
    }
}

struct DropCandidate {
    slot_idx: usize,
    first_id: String,
    last_id: String,
    top: f32,
    bottom: f32,
}

impl DropCandidate {
    fn from_group(
        slot_idx: usize,
        items: &[PinnedItemSummary],
        row_rects: &BTreeMap<String, [f32; 4]>,
    ) -> Option<Self> {
        let mut laid_out: Vec<(&str, [f32; 4])> = items
            .iter()
            .filter_map(|item| {
                row_rects
                    .get(&item.id)
                    .map(|rect| (item.id.as_str(), *rect))
            })
            .collect();
        if laid_out.is_empty() {
            return None;
        }
        laid_out.sort_by(|a, b| a.1[1].total_cmp(&b.1[1]));
        let (first_id, first_rect) = laid_out[0];
        let (last_id, last_rect) = laid_out
            .iter()
            .copied()
            .max_by(|a, b| (a.1[1] + a.1[3]).total_cmp(&(b.1[1] + b.1[3])))?;
        Some(Self {
            slot_idx,
            first_id: first_id.to_owned(),
            last_id: last_id.to_owned(),
            top: first_rect[1],
            bottom: last_rect[1] + last_rect[3],
        })
    }

    fn mid_y(&self) -> f32 {
        (self.top + self.bottom) * 0.5
    }
}

fn folder_drop_candidates(
    row_rects: &BTreeMap<String, [f32; 4]>,
    items: &[PinnedItemSummary],
    active_id: &str,
    folder_id: &str,
) -> (Option<usize>, Vec<DropCandidate>) {
    let mut src_slot = None;
    let mut candidates = Vec::new();
    let mut slot = 0;
    for item in items {
        if item.folder_id.as_deref() != Some(folder_id) {
            continue;
        }
        if item.id == active_id {
            src_slot = Some(slot);
        }
        if let Some(candidate) =
            DropCandidate::from_group(slot, std::slice::from_ref(item), row_rects)
        {
            candidates.push(candidate);
        }
        slot += 1;
    }
    (src_slot, candidates)
}

fn top_level_drop_candidates(
    row_rects: &BTreeMap<String, [f32; 4]>,
    items: &[PinnedItemSummary],
    active_id: &str,
) -> (Option<usize>, Vec<DropCandidate>) {
    let mut src_slot = None;
    let mut candidates = Vec::new();
    let mut slot = 0;
    let mut i = 0;
    while i < items.len() {
        let start = i;
        let folder = items[i].folder_id.as_deref();
        i += 1;
        if let Some(fid) = folder {
            while i < items.len() && items[i].folder_id.as_deref() == Some(fid) {
                i += 1;
            }
        }
        let group = &items[start..i];
        if group.iter().any(|item| item.id == active_id) {
            src_slot = Some(slot);
        }
        if let Some(candidate) = DropCandidate::from_group(slot, group, row_rects) {
            candidates.push(candidate);
        }
        slot += 1;
    }
    (src_slot, candidates)
}

fn target_insert(src: usize, dst: usize, after: bool) -> usize {
    let raw = dst + usize::from(after);
    if src < raw { raw - 1 } else { raw }
}

fn build_drop_target(
    candidate: &DropCandidate,
    src_slot: Option<usize>,
    after: bool,
) -> PinDropTarget {
    let target_id = if after {
        candidate.last_id.clone()
    } else {
        candidate.first_id.clone()
    };
    let effective =
        src_slot.is_some_and(|src| target_insert(src, candidate.slot_idx, after) != src);
    PinDropTarget {
        target_id,
        after,
        effective,
    }
}

fn rects_close(a: [f32; 4], b: [f32; 4]) -> bool {
    a.into_iter().zip(b).all(|(x, y)| (x - y).abs() < 0.5)
}

pub(super) fn drag_ghost_overlay(look: &KylverLook, active: &ActivePinnedItemDrag) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let ghost_w = active.ghost_width.clamp(GHOST_MIN_WIDTH, GHOST_MAX_WIDTH);
    let ghost_x = (active.pointer_window[0] - active.grab_offset[0]).max(8.0);
    let ghost_y = (active.pointer_window[1] - active.grab_offset[1]).max(8.0);

    let (status_label, status_tone) = if active.is_effective_drop() {
        ("Reorder", BadgeTone::Accent)
    } else if active.drop_target.is_some() {
        ("Same slot", BadgeTone::Muted)
    } else {
        ("Cancel", BadgeTone::Muted)
    };

    row()
        .key("launcher-pin-drag-ghost")
        .absolute(ghost_x, ghost_y)
        .w(ghost_w)
        .px(12.0)
        .py(8.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.transparency.opaque(c.surface_raised))
        .border(1.5, look.border_accent)
        .shadow(6.0, 16.0, kit.alpha(c.bg_base, 0.65))
        .layer_opacity(0.94)
        .a11y_hidden()
        .child(look.icon_el(IconName::GripVertical, 15.0, c.icon_accent))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(active.label.clone())
                        .font(body_font(look))
                        .color(c.text_base)
                        .truncate(),
                )
                .child(
                    text(active.item_id.clone())
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .truncate(),
                ),
        )
        .child(badge_pill(look, status_label, status_tone))
}

pub(super) fn drop_insertion_indicator(look: &KylverLook, at_top: bool) -> El {
    let accent = look.kit.c.bg_accent;
    el().key(if at_top {
        "launcher-pin-drop-top"
    } else {
        "launcher-pin-drop-bottom"
    })
    .pin(
        Some(14.0),
        at_top.then_some(0.0),
        Some(14.0),
        (!at_top).then_some(0.0),
    )
    .h(3.0)
    .radius(1.5)
    .fill(accent)
    .a11y_hidden()
    .child(
        el().pin(Some(-3.0), Some(-2.0), None, None)
            .size(7.0, 7.0)
            .radius(3.5)
            .fill(accent)
            .a11y_hidden(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pin(id: &str, folder: Option<&str>) -> PinnedItemSummary {
        PinnedItemSummary {
            id: id.to_owned(),
            label: id.to_owned(),
            original_label: None,
            icon_override: None,
            color_override: None,
            folder_id: folder.map(str::to_owned),
            folder_name: folder.map(str::to_owned),
            available: true,
        }
    }

    fn active_drag(item_id: &str, folder: Option<&str>) -> ActivePinnedItemDrag {
        ActivePinnedItemDrag {
            item_id: item_id.to_owned(),
            label: item_id.to_owned(),
            folder_id: folder.map(str::to_owned),
            start_window: [0.0, 0.0],
            pointer_window: [0.0, 0.0],
            grab_offset: [0.0, 0.0],
            ghost_width: 240.0,
            dragging: true,
            drop_target: None,
        }
    }

    fn sample_drag_state() -> (Vec<PinnedItemSummary>, PinnedItemDragState) {
        let items = vec![
            pin("apps.a", None),
            pin("apps.b", None),
            pin("apps.f1", Some("work")),
            pin("apps.f2", Some("work")),
            pin("apps.c", None),
        ];
        let mut drag = PinnedItemDragState::default();
        drag.record_row_rect("apps.a", [0.0, 0.0, 300.0, 40.0]);
        drag.record_row_rect("apps.b", [0.0, 40.0, 300.0, 40.0]);
        drag.record_row_rect("apps.f1", [0.0, 80.0, 300.0, 40.0]);
        drag.record_row_rect("apps.f2", [0.0, 120.0, 300.0, 40.0]);
        drag.record_row_rect("apps.c", [0.0, 160.0, 300.0, 40.0]);
        (items, drag)
    }

    #[test]
    fn top_level_drag_over_multi_item_folder_snaps_outside_boundaries() {
        let (items, drag) = sample_drag_state();
        let active = active_drag("apps.a", None);

        // Folder `work` spans y=[80, 160] with combined midpoint y=120.
        let upper = drag.resolve_drop_target(&active, &items, 110.0);
        assert_eq!(
            upper,
            Some(PinDropTarget {
                target_id: "apps.f1".to_owned(),
                after: false,
                effective: true,
            })
        );

        let lower = drag.resolve_drop_target(&active, &items, 130.0);
        assert_eq!(
            lower,
            Some(PinDropTarget {
                target_id: "apps.c".to_owned(),
                after: false,
                effective: true,
            })
        );
    }

    #[test]
    fn top_level_drag_over_last_folder_snaps_to_last_child_after() {
        let items = vec![
            pin("apps.a", None),
            pin("apps.b", None),
            pin("apps.f1", Some("work")),
            pin("apps.f2", Some("work")),
        ];
        let mut drag = PinnedItemDragState::default();
        drag.record_row_rect("apps.a", [0.0, 0.0, 300.0, 40.0]);
        drag.record_row_rect("apps.b", [0.0, 40.0, 300.0, 40.0]);
        drag.record_row_rect("apps.f1", [0.0, 80.0, 300.0, 40.0]);
        drag.record_row_rect("apps.f2", [0.0, 120.0, 300.0, 40.0]);

        let active = active_drag("apps.a", None);
        let lower = drag.resolve_drop_target(&active, &items, 130.0);
        assert_eq!(
            lower,
            Some(PinDropTarget {
                target_id: "apps.f2".to_owned(),
                after: true,
                effective: true,
            })
        );
    }

    #[test]
    fn top_level_drag_onto_adjacent_folder_is_not_effective() {
        let (items, drag) = sample_drag_state();

        let mut before_folder = active_drag("apps.b", None);
        before_folder.drop_target = drag.resolve_drop_target(&before_folder, &items, 110.0);
        assert_eq!(
            before_folder.drop_target,
            Some(PinDropTarget {
                target_id: "apps.f1".to_owned(),
                after: false,
                effective: false,
            })
        );
        assert!(!before_folder.is_effective_drop());

        let mut after_folder = active_drag("apps.c", None);
        after_folder.drop_target = drag.resolve_drop_target(&after_folder, &items, 130.0);
        assert_eq!(
            after_folder.drop_target,
            Some(PinDropTarget {
                target_id: "apps.c".to_owned(),
                after: false,
                effective: false,
            })
        );
        assert!(!after_folder.is_effective_drop());

        let upper_half = drag.resolve_drop_target(&after_folder, &items, 110.0);
        assert_eq!(
            upper_half,
            Some(PinDropTarget {
                target_id: "apps.f1".to_owned(),
                after: false,
                effective: true,
            })
        );
    }

    #[test]
    fn folder_child_drag_treats_adjacent_sibling_before_as_noop() {
        let items = vec![
            pin("apps.f1", Some("work")),
            pin("apps.f2", Some("work")),
            pin("apps.f3", Some("work")),
        ];
        let mut drag = PinnedItemDragState::default();
        drag.record_row_rect("apps.f1", [0.0, 0.0, 300.0, 40.0]);
        drag.record_row_rect("apps.f2", [0.0, 40.0, 300.0, 40.0]);
        drag.record_row_rect("apps.f3", [0.0, 80.0, 300.0, 40.0]);

        let active = active_drag("apps.f1", Some("work"));
        assert_eq!(
            drag.resolve_drop_target(&active, &items, 50.0),
            Some(PinDropTarget {
                target_id: "apps.f2".to_owned(),
                after: false,
                effective: false,
            })
        );
        assert_eq!(
            drag.resolve_drop_target(&active, &items, 70.0),
            Some(PinDropTarget {
                target_id: "apps.f3".to_owned(),
                after: false,
                effective: true,
            })
        );
    }
}
