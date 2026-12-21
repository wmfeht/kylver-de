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
        self.drop_target
            .as_ref()
            .is_some_and(|t| t.target_id != self.item_id)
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
        let mut candidates: Vec<(&PinnedItemSummary, [f32; 4])> = items
            .iter()
            .filter(|item| match active.folder_id.as_deref() {
                Some(fid) => item.folder_id.as_deref() == Some(fid),
                None => true,
            })
            .filter_map(|item| self.row_rects.get(&item.id).map(|rect| (item, *rect)))
            .collect();
        if candidates.is_empty() {
            return None;
        }
        candidates.sort_by(|a, b| a.1[1].total_cmp(&b.1[1]));

        for (item, rect) in &candidates {
            let mid_y = rect[1] + rect[3] * 0.5;
            if pointer_y < mid_y {
                return Some(PinDropTarget {
                    target_id: item.id.clone(),
                    after: false,
                });
            }
        }
        candidates.last().map(|(item, _)| PinDropTarget {
            target_id: item.id.clone(),
            after: true,
        })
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
