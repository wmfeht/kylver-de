// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;

use super::NotificationStore;

impl NotificationStore {
    /// Clears all Notification Center history and resets `unread_count` to `0`.
    pub fn clear_history(&mut self) -> bool {
        if self.history.is_empty() && self.unread_count == 0 {
            return false;
        }
        self.history.clear();
        self.unread_count = 0;
        self.history_dirty = true;
        true
    }

    /// Removes a single history entry by `id`.
    pub fn remove_history(&mut self, id: u32) -> bool {
        if let Some(pos) = self.history.iter().position(|r| r.id == id) {
            if let Some(removed) = self.history.remove(pos)
                && !removed.read
            {
                self.unread_count = self.unread_count.saturating_sub(1);
            }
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
        self.unread_count = self.unread_count.saturating_sub(1);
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
            self.unread_count = self.unread_count.saturating_sub(marked);
            self.history_dirty = true;
        }
        marked
    }

    /// Marks every history entry as read and resets `unread_count` to `0`.
    pub fn mark_all_read(&mut self) -> bool {
        if self.unread_count == 0 && self.history.iter().all(|r| r.read) {
            return false;
        }
        for rec in &mut self.history {
            rec.read = true;
        }
        self.unread_count = 0;
        self.history_dirty = true;
        true
    }
}
