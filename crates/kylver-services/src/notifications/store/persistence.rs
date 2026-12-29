// SPDX-License-Identifier: MIT

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ServiceError;
use crate::config::{kylver_state_dir, write_file_atomic_private};

use super::{NotificationRecord, NotificationStore};
use crate::notifications::rules::strip_desktop_suffix;
use crate::notifications::store::muting::same_mute_key;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationPaths {
    pub state_path: Option<PathBuf>,
    pub history_path: Option<PathBuf>,
}

impl NotificationPaths {
    #[must_use]
    pub fn default_live() -> Self {
        let base = kylver_state_dir()
            .unwrap_or_else(|| std::env::temp_dir().join(format!("kylver-{}", std::process::id())));
        Self::from_dir(base)
    }

    #[must_use]
    pub fn from_dir(dir: impl Into<PathBuf>) -> Self {
        let root = dir.into();
        Self {
            state_path: Some(root.join("notifications-state.json")),
            history_path: Some(root.join("notifications-history.json")),
        }
    }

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    muted_apps: Vec<String>,
}

fn read_json<T: serde::de::DeserializeOwned>(path: Option<&std::path::Path>) -> Option<T> {
    let path = path?;
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "failed to read notification persistence file"
            );
            return None;
        }
    };
    match serde_json::from_str(&raw) {
        Ok(parsed) => Some(parsed),
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "failed to parse notification persistence file; keeping file untouched"
            );
            None
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct PersistenceBatch {
    state: Option<(PathBuf, Vec<u8>)>,
    history: Option<(PathBuf, Vec<u8>)>,
}

impl PersistenceBatch {
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.state.is_none() && self.history.is_none()
    }

    #[must_use]
    pub const fn dirty_flags(&self) -> (bool, bool) {
        (self.state.is_some(), self.history.is_some())
    }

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
    fn restore_muted_apps(&mut self, apps: Vec<String>) {
        for raw_app in apps {
            let key = raw_app.trim();
            if strip_desktop_suffix(key).is_empty() || self.is_app_already_muted(key) {
                continue;
            }
            self.runtime_muted_apps.insert(key.to_owned());
        }
    }

    fn is_app_already_muted(&self, key: &str) -> bool {
        self.config
            .muted_apps
            .iter()
            .any(|cfg| same_mute_key(cfg, key))
            || self
                .runtime_muted_apps
                .iter()
                .any(|rt| same_mute_key(rt, key))
    }

    pub(super) fn load_persisted(&mut self) {
        if let Some(state) = read_json::<PersistedState>(self.paths.state_path.as_deref()) {
            self.dnd = state.dnd;
            self.restore_muted_apps(state.muted_apps);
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
            // In-memory screenshot path mappings are lost across restarts.
            let before_actions = rec.actions.len();
            rec.actions
                .retain(|a| a.key != crate::SCREENSHOT_ANNOTATE_ACTION_KEY);
            stripped_actions |= rec.actions.len() != before_actions;
            self.history.push_back(rec);
            if self.history.len() == self.config.history_limit {
                break;
            }
        }
        self.recompute_unread_count();
        self.history_dirty |= self.history.len() != saved_count || stripped_actions;
        self.advance_past_id(max_id);
    }

    #[must_use]
    pub const fn has_pending_persistence(&self) -> bool {
        self.state_dirty || self.history_dirty
    }

    pub fn take_dirty_persistence(&mut self) -> Result<PersistenceBatch, ServiceError> {
        let mut batch = PersistenceBatch::default();
        if self.state_dirty
            && let Some(state_path) = self.paths.state_path.clone()
        {
            let payload = serde_json::to_vec_pretty(&PersistedState {
                dnd: self.dnd,
                muted_apps: self.runtime_muted_apps.iter().cloned().collect(),
            })?;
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

    pub fn restore_dirty_persistence(&mut self, state_dirty: bool, history_dirty: bool) {
        self.state_dirty |= state_dirty;
        self.history_dirty |= history_dirty;
    }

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
