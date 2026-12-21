// SPDX-License-Identifier: MIT

//! Restore state and prepare atomic history and DND writes.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ServiceError;
use crate::config::{kylver_state_dir, write_file_atomic_private};

use super::{NotificationRecord, NotificationStore};

/// Persistent file paths for DND state and history storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationPaths {
    /// Path to `notifications-state.json` (mode `0600`).
    pub state_path: Option<PathBuf>,
    /// Path to `notifications-history.json` (mode `0600`).
    pub history_path: Option<PathBuf>,
}

impl NotificationPaths {
    /// Default Kylver XDG state paths
    /// (`$XDG_STATE_HOME/kylver/notifications-{state,history}.json`).
    #[must_use]
    pub fn default_live() -> Self {
        let base = kylver_state_dir()
            .unwrap_or_else(|| std::env::temp_dir().join(format!("kylver-{}", std::process::id())));
        Self::from_dir(base)
    }

    /// Isolated state paths under `dir` (ideal for deterministic tests).
    #[must_use]
    pub fn from_dir(dir: impl Into<PathBuf>) -> Self {
        let root = dir.into();
        Self {
            state_path: Some(root.join("notifications-state.json")),
            history_path: Some(root.join("notifications-history.json")),
        }
    }

    /// In-memory-only paths that never read or write the filesystem (ideal for `ServiceHub::offline()`).
    #[must_use]
    pub const fn in_memory() -> Self {
        Self {
            state_path: None,
            history_path: None,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedState {
    #[serde(default)]
    dnd: bool,
}

fn read_json<T: serde::de::DeserializeOwned>(path: Option<&std::path::Path>) -> Option<T> {
    let raw = fs::read_to_string(path?).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Serialized dirty state/history payload ready to be written atomically outside the store lock.
#[derive(Clone, Debug, Default)]
pub struct PersistenceBatch {
    state: Option<(PathBuf, Vec<u8>)>,
    history: Option<(PathBuf, Vec<u8>)>,
}

impl PersistenceBatch {
    /// Returns `true` when there are no files to write.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.state.is_none() && self.history.is_none()
    }

    /// Returns `(has_state, has_history)` for restoring dirty flags on write failure.
    #[must_use]
    pub const fn dirty_flags(&self) -> (bool, bool) {
        (self.state.is_some(), self.history.is_some())
    }

    /// Persists all serialized payloads atomically (`0600`) with `sync_all()`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if directory creation, write, sync, or rename fails.
    pub fn write_atomic(self) -> Result<(), ServiceError> {
        if let Some((path, bytes)) = self.state {
            write_file_atomic_private(&path, &bytes)?;
        }
        if let Some((path, bytes)) = self.history {
            write_file_atomic_private(&path, &bytes)?;
        }
        Ok(())
    }
}

impl NotificationStore {
    pub(super) fn load_persisted(&mut self) {
        if let Some(state) = read_json::<PersistedState>(self.paths.state_path.as_deref()) {
            self.dnd = state.dnd;
        }
        if !self.config.persist_history {
            return;
        }
        let Some(records) =
            read_json::<Vec<NotificationRecord>>(self.paths.history_path.as_deref())
        else {
            return;
        };
        let saved_count = records.len();
        let mut max_id = 0u32;
        let mut stripped_actions = false;
        for mut rec in records.into_iter().filter(|r| !r.overlay.transient) {
            max_id = max_id.max(rec.id);
            if rec.app_muted(&self.config, &self.runtime_muted_apps) {
                continue;
            }
            // In-memory screenshot path mappings are lost across restarts.
            let before_actions = rec.actions.len();
            rec.actions
                .retain(|a| a.key != crate::SCREENSHOT_ANNOTATE_ACTION_KEY);
            stripped_actions |= rec.actions.len() != before_actions;
            if !rec.read {
                self.unread_count = self.unread_count.saturating_add(1);
            }
            self.history.push_back(rec);
            if self.history.len() == self.config.history_limit {
                break;
            }
        }
        // Rewrite even when the first muted record was beyond the new limit.
        self.history_dirty |= self.history.len() != saved_count || stripped_actions;
        self.advance_past_id(max_id);
    }

    /// Returns `true` if DND state or history has unflushed changes pending persistence.
    #[must_use]
    pub const fn has_pending_persistence(&self) -> bool {
        self.state_dirty || self.history_dirty
    }

    /// Serializes any dirty state/history into a [`PersistenceBatch`] and clears the dirty flags.
    ///
    /// # Errors
    /// Returns [`ServiceError::Json`] if JSON serialization fails.
    pub fn take_dirty_persistence(&mut self) -> Result<PersistenceBatch, ServiceError> {
        let mut batch = PersistenceBatch::default();
        if self.state_dirty
            && let Some(state_path) = self.paths.state_path.clone()
        {
            let payload = serde_json::to_vec_pretty(&PersistedState { dnd: self.dnd })?;
            batch.state = Some((state_path, payload));
        }
        let save_history = self.history_dirty && self.config.persist_history;
        if save_history && let Some(history_path) = self.paths.history_path.clone() {
            let records: Vec<&NotificationRecord> = self
                .history
                .iter()
                .filter(|r| !r.overlay.transient)
                .collect();
            let payload = serde_json::to_vec_pretty(&records)?;
            batch.history = Some((history_path, payload));
        }
        self.state_dirty = false;
        self.history_dirty = false;
        Ok(batch)
    }

    /// Re-marks dirty persistence flags if an out-of-lock atomic disk write fails.
    pub fn restore_dirty_persistence(&mut self, state_dirty: bool, history_dirty: bool) {
        self.state_dirty |= state_dirty;
        self.history_dirty |= history_dirty;
    }

    /// Flushes dirty state (`0600`) and history (`0600`, excluding transient entries) atomically
    /// to disk.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if serialization or atomic file I/O fails.
    pub fn flush_persistence(&mut self) -> Result<(), ServiceError> {
        let batch = self.take_dirty_persistence()?;
        let (had_state, had_history) = batch.dirty_flags();
        if let Err(err) = batch.write_atomic() {
            self.restore_dirty_persistence(had_state, had_history);
            return Err(err);
        }
        Ok(())
    }
}
