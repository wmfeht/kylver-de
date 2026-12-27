// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;

use super::NotificationStore;

impl NotificationStore {
    pub fn clear_history(&mut self) -> bool {
        let before = self.history.len();
        self.history
            .retain(|r| r.app_muted(&self.config, &self.runtime_muted_apps));
        let changed = self.history.len() != before || self.unread_count != 0;
        self.unread_count = 0;
        if changed {
            self.history_dirty = true;
        }
        changed
    }

    pub fn remove_history(&mut self, id: u32) -> bool {
        if let Some(pos) = self.history.iter().position(|r| r.id == id) {
            self.history.remove(pos);
            self.recompute_unread_count();
            self.history_dirty = true;
            true
        } else {
            false
        }
    }

    pub fn mark_read(&mut self, id: u32) -> bool {
        let Some(rec) = self.history.iter_mut().find(|r| r.id == id) else {
            return false;
        };
        if rec.read {
            return false;
        }
        rec.read = true;
        self.recompute_unread_count();
        self.history_dirty = true;
        true
    }

    pub fn mark_read_ids(&mut self, ids: &[u32]) -> usize {
        if ids.is_empty() {
            return 0;
        }
        let target: BTreeSet<u32> = ids.iter().copied().collect();
        let mut marked = 0usize;
        for rec in &mut self.history {
            if !rec.read && target.contains(&rec.id) {
                rec.read = true;
                marked += 1;
            }
        }
        if marked > 0 {
            self.recompute_unread_count();
            self.history_dirty = true;
        }
        marked
    }

    pub fn mark_all_read(&mut self) -> bool {
        let mut changed = false;
        for rec in &mut self.history {
            if !rec.read && !rec.app_muted(&self.config, &self.runtime_muted_apps) {
                rec.read = true;
                changed = true;
            }
        }
        if !changed && self.unread_count == 0 {
            return false;
        }
        self.unread_count = 0;
        self.history_dirty |= changed;
        true
    }
}
