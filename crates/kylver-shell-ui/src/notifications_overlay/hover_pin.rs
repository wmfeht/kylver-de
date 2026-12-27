// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};

use kylver_services::notifications::ActiveToast;

pub(super) struct OrderedGroups<'a> {
    pub(super) pinned: Vec<Vec<&'a ActiveToast>>,
    pub(super) fresh: Vec<Vec<&'a ActiveToast>>,
}

#[derive(Default)]
struct HoverPinState {
    hovered_ids: BTreeSet<u32>,
    pinned_leaders: Vec<u32>,
    displayed_leaders: Vec<u32>,
}

impl HoverPinState {
    fn is_hovered(&self) -> bool {
        !self.hovered_ids.is_empty()
    }

    fn enter(&mut self, toast_id: u32) -> bool {
        let was_hovered = self.is_hovered();
        let _ = self.hovered_ids.insert(toast_id);
        if !was_hovered {
            self.pinned_leaders = self.displayed_leaders.clone();
            if !self.pinned_leaders.contains(&toast_id) {
                self.pinned_leaders.push(toast_id);
            }
        }
        !was_hovered
    }

    fn leave(&mut self, toast_id: u32) -> bool {
        let was_hovered = self.is_hovered();
        let _ = self.hovered_ids.remove(&toast_id);
        if was_hovered && !self.is_hovered() {
            self.pinned_leaders.clear();
            return true;
        }
        false
    }

    fn release(&mut self, toast_id: u32) -> bool {
        self.pinned_leaders.retain(|id| *id != toast_id);
        self.displayed_leaders.retain(|id| *id != toast_id);
        self.leave(toast_id)
    }

    fn prune_missing(&mut self, live_ids: &BTreeSet<u32>) -> bool {
        let was_hovered = self.is_hovered();
        self.hovered_ids.retain(|id| live_ids.contains(id));
        self.pinned_leaders.retain(|id| live_ids.contains(id));
        self.displayed_leaders.retain(|id| live_ids.contains(id));
        if was_hovered && !self.is_hovered() {
            self.pinned_leaders.clear();
            return true;
        }
        false
    }

    fn clear(&mut self) {
        self.hovered_ids.clear();
        self.pinned_leaders.clear();
        self.displayed_leaders.clear();
    }

    fn order_groups<'a>(&self, active: &'a [ActiveToast]) -> OrderedGroups<'a> {
        let groups = group_toasts(active);
        if self.pinned_leaders.is_empty() {
            return OrderedGroups {
                pinned: Vec::new(),
                fresh: groups,
            };
        }

        let mut remaining: Vec<Option<Vec<&ActiveToast>>> = groups.into_iter().map(Some).collect();
        let mut pinned = Vec::new();
        for &leader_id in &self.pinned_leaders {
            let Some(group_idx) = remaining.iter().position(|slot| {
                slot.as_ref()
                    .is_some_and(|group| group.iter().any(|t| t.id() == leader_id))
            }) else {
                continue;
            };
            if let Some(mut group) = remaining[group_idx].take() {
                promote_leader(&mut group, leader_id);
                pinned.push(group);
            }
        }
        let fresh = remaining.into_iter().flatten().collect();
        OrderedGroups { pinned, fresh }
    }
}

#[derive(Clone, Default)]
pub(super) struct ToastHoverPin {
    state: Arc<Mutex<HoverPinState>>,
}

impl ToastHoverPin {
    fn lock(&self) -> MutexGuard<'_, HoverPinState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn enter(&self, toast_id: u32) -> bool {
        self.lock().enter(toast_id)
    }

    pub(super) fn leave(&self, toast_id: u32) -> bool {
        self.lock().leave(toast_id)
    }

    pub(super) fn release(&self, toast_id: u32) -> bool {
        self.lock().release(toast_id)
    }

    pub(super) fn prune_missing(&self, live_ids: &BTreeSet<u32>) -> bool {
        self.lock().prune_missing(live_ids)
    }

    pub(super) fn clear(&self) {
        self.lock().clear();
    }

    pub(super) fn set_displayed(&self, leaders: Vec<u32>) {
        self.lock().displayed_leaders = leaders;
    }

    pub(super) fn order_groups<'a>(&self, active: &'a [ActiveToast]) -> OrderedGroups<'a> {
        self.lock().order_groups(active)
    }
}

fn promote_leader(group: &mut [&ActiveToast], leader_id: u32) {
    if let Some(pos) = group.iter().position(|t| t.id() == leader_id)
        && pos > 0
    {
        group[..=pos].rotate_right(1);
    }
}

fn group_toasts(toasts: &[ActiveToast]) -> Vec<Vec<&ActiveToast>> {
    let mut indices = BTreeMap::new();
    let mut groups: Vec<Vec<&ActiveToast>> = Vec::new();
    for toast in toasts {
        let key = toast.record.display_source().to_ascii_lowercase();
        let index = indices.entry(key).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[*index].push(toast);
    }
    groups
}
