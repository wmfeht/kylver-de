// SPDX-License-Identifier: MIT

use std::collections::{BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::images::{NotificationImageData, RawImageData};
use super::markup::MarkupSpan;
use super::rules::SuppressionReason;
use super::{NotificationUrgency, NotificationsConfig};

mod history;
mod ingest;
mod muting;
mod persistence;

pub use muting::same_mute_key;

pub use persistence::{NotificationPaths, PersistenceBatch};

pub const MAX_APP_NAME_BYTES: usize = 256;
pub const MAX_SUMMARY_BYTES: usize = 2048;
pub const MAX_BODY_BYTES: usize = 32 * 1024;
pub const MAX_ACTION_PAIRS: usize = 16;
pub const MAX_LIVE_TOASTS: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u32)]
pub enum NotificationCloseReason {
    Expired = 1,
    DismissedByUser = 2,
    ClosedByCall = 3,
    Undefined = 4,
}

impl NotificationCloseReason {
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationAction {
    pub key: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_name: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationOverlayHint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<u8>,
    #[serde(default)]
    pub action_icons: bool,
    #[serde(default)]
    pub transient: bool,
    #[serde(default)]
    pub resident: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound_file: Option<String>,
    #[serde(default)]
    pub suppress_sound: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationRecord {
    pub id: u32,
    pub app_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    pub app_icon: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_icon_path: Option<String>,
    #[serde(default)]
    pub app_icon_symbolic: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_path: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub body_spans: Vec<MarkupSpan>,
    pub body_plain: String,
    pub urgency: NotificationUrgency,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_urgency: Option<NotificationUrgency>,
    #[serde(default)]
    pub actions: Vec<NotificationAction>,
    #[serde(default)]
    pub overlay: NotificationOverlayHint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_pid: Option<u32>,
    pub created_at_ms: i64,
    #[serde(default)]
    pub silenced: bool,
    #[serde(default)]
    pub read: bool,
}

impl NotificationRecord {
    #[must_use]
    pub fn display_source(&self) -> &str {
        if let Some(origin) = self.source_origin.as_deref()
            && !origin.is_empty()
        {
            return origin;
        }
        if !self.app_name.trim().is_empty() {
            return self.app_name.trim();
        }
        if let Some(entry) = self.desktop_entry.as_deref()
            && !entry.trim().is_empty()
        {
            return entry.trim();
        }
        "Notification"
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveToast {
    #[serde(flatten)]
    pub record: NotificationRecord,
    #[serde(skip)]
    pub image_data: Option<NotificationImageData>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_ms: Option<u64>,
}

impl ActiveToast {
    #[must_use]
    pub const fn id(&self) -> u32 {
        self.record.id
    }

    #[must_use]
    pub fn app_name(&self) -> &str {
        &self.record.app_name
    }

    #[must_use]
    pub fn summary(&self) -> &str {
        &self.record.summary
    }

    #[must_use]
    pub const fn urgency(&self) -> NotificationUrgency {
        self.record.urgency
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NotificationSnapshot {
    pub dbus_owned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_name: Option<String>,
    pub dnd: bool,
    pub fullscreen_quiet_active: bool,
    pub timers_paused: bool,
    pub active_toasts: Vec<ActiveToast>,
    pub history: Vec<NotificationRecord>,
    pub unread_count: usize,
    pub muted_apps: Vec<String>,
    pub config: NotificationsConfig,
}

#[derive(Clone, Debug, Default)]
pub struct IncomingNotification {
    pub app_name: String,
    pub replaces_id: u32,
    pub app_icon: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<String>,
    pub expire_timeout: i32,
    pub urgency: NotificationUrgency,
    pub value: Option<i32>,
    pub sync_tag: Option<String>,
    pub transient: bool,
    pub resident: bool,
    pub desktop_entry: Option<String>,
    pub category: Option<String>,
    pub action_icons: bool,
    pub image_data: Option<RawImageData>,
    pub image_path: Option<String>,
    pub sender_pid: Option<u32>,
    pub sound_name: Option<String>,
    pub sound_file: Option<String>,
    pub suppress_sound: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvokeTarget {
    pub id: u32,
    pub dbus_action_key: Option<String>,
    pub sender_pid: Option<u32>,
    pub desktop_entry: Option<String>,
    pub app_name: String,
    pub resident: bool,
    pub dismissed_toast: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotifyOutcome {
    pub id: u32,
    pub ignored: bool,
    pub shown_toast: bool,
    pub suppression: Option<SuppressionReason>,
    pub should_play_sound: bool,
    pub sound_name: Option<String>,
    pub sound_file: Option<String>,
    pub evicted_ids: Vec<u32>,
}

#[must_use]
pub fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

struct ActiveToastEntry {
    toast: ActiveToast,
    expires_at: Option<Instant>,
    deferred: bool,
}

impl ActiveToastEntry {
    fn freeze(&mut self, now: Instant) {
        if let Some(deadline) = self.expires_at.take() {
            let rem = deadline.saturating_duration_since(now).as_millis();
            self.toast.remaining_ms = Some(u64::try_from(rem).unwrap_or(u64::MAX).max(1));
        }
    }

    fn resume(&mut self, now: Instant) {
        if !self.deferred {
            self.expires_at = self
                .toast
                .remaining_ms
                .map(|ms| now + Duration::from_millis(ms));
        }
    }
}

pub struct NotificationStore {
    config: NotificationsConfig,
    paths: NotificationPaths,
    next_id: u32,
    dbus_owned: bool,
    owner_name: Option<String>,
    dnd: bool,
    fullscreen_active: bool,
    timers_paused: bool,
    runtime_muted_apps: BTreeSet<String>,
    active: VecDeque<ActiveToastEntry>,
    history: VecDeque<NotificationRecord>,
    unread_count: usize,
    history_dirty: bool,
    state_dirty: bool,
}

impl NotificationStore {
    #[must_use]
    pub fn new(config: NotificationsConfig, paths: NotificationPaths) -> Self {
        let clamped = config.clamped();
        let mut store = Self {
            config: clamped,
            paths,
            next_id: 1,
            dbus_owned: false,
            owner_name: None,
            dnd: false,
            fullscreen_active: false,
            timers_paused: false,
            runtime_muted_apps: BTreeSet::new(),
            active: VecDeque::new(),
            history: VecDeque::new(),
            unread_count: 0,
            history_dirty: false,
            state_dirty: false,
        };
        store.load_persisted();
        store
    }

    fn advance_past_id(&mut self, id: u32) {
        if let Some(next) = id.checked_add(1) {
            self.next_id = self.next_id.max(next);
        }
    }

    fn id_in_use(&self, id: u32) -> bool {
        self.active.iter().any(|e| e.toast.record.id == id)
            || self.history.iter().any(|h| h.id == id)
    }

    fn alloc_id(&mut self) -> u32 {
        let max_probes = self.active.len() + self.history.len() + 2;
        for _ in 0..max_probes {
            let candidate = self.next_id.max(1);
            self.next_id = candidate.checked_add(1).unwrap_or(1);
            if !self.id_in_use(candidate) {
                return candidate;
            }
        }
        self.next_id.max(1)
    }

    pub fn set_dbus_ownership(&mut self, owned: bool, owner_name: Option<String>) -> bool {
        if self.dbus_owned == owned && self.owner_name == owner_name {
            return false;
        }
        self.dbus_owned = owned;
        self.owner_name = owner_name;
        true
    }

    pub fn update_config(&mut self, next: NotificationsConfig) -> bool {
        self.update_config_at(next, Instant::now())
    }

    pub fn update_config_at(&mut self, next: NotificationsConfig, now: Instant) -> bool {
        self.apply_config(next, now).is_some()
    }

    pub(super) fn apply_config(
        &mut self,
        next: NotificationsConfig,
        now: Instant,
    ) -> Option<Vec<u32>> {
        let clamped = next.clamped();
        if self.config == clamped {
            return None;
        }
        let mutes_changed =
            self.config.muted_apps != clamped.muted_apps || self.config.rules != clamped.rules;
        self.config = clamped;
        let dismissed = if mutes_changed {
            self.reconcile_app_mutes()
        } else {
            Vec::new()
        };
        self.trim_history();
        if !self.config.pause_on_hover && self.timers_paused {
            self.resume_timers(now);
        }
        Some(dismissed)
    }

    fn trim_history(&mut self) {
        let mut trimmed = false;
        while self.history.len() > self.config.history_limit {
            let _ = self.history.pop_back();
            trimmed = true;
            self.history_dirty = true;
        }
        if trimmed {
            self.recompute_unread_count();
        }
    }

    pub fn set_fullscreen_active(&mut self, active: bool) -> bool {
        if self.fullscreen_active == active {
            return false;
        }
        self.fullscreen_active = active;
        true
    }

    pub fn set_dnd(&mut self, enabled: bool) -> bool {
        if self.dnd != enabled {
            self.dnd = enabled;
            self.state_dirty = true;
        }
        self.dnd
    }

    pub fn toggle_dnd(&mut self) -> bool {
        self.set_dnd(!self.dnd)
    }

    #[must_use]
    pub const fn is_dnd(&self) -> bool {
        self.dnd
    }

    fn clear_pause_if_empty(&mut self) {
        if self.active.is_empty() {
            self.timers_paused = false;
        }
    }

    pub(super) fn defer_toasts(&mut self, ids: &[u32], now: Instant) -> bool {
        let mut changed = false;
        for entry in &mut self.active {
            let deferred = ids.contains(&entry.toast.id());
            if entry.deferred == deferred {
                continue;
            }
            entry.deferred = deferred;
            changed = true;
            if deferred {
                entry.freeze(now);
            } else if !self.timers_paused {
                entry.resume(now);
            }
        }
        changed
    }

    pub fn pause_timers(&mut self, now: Instant) -> bool {
        if !self.config.pause_on_hover {
            return false;
        }
        if self.timers_paused || self.active.is_empty() {
            return false;
        }
        self.timers_paused = true;
        for entry in &mut self.active {
            entry.freeze(now);
        }
        true
    }

    pub fn resume_timers(&mut self, now: Instant) -> bool {
        if !self.timers_paused {
            return false;
        }
        self.timers_paused = false;
        for entry in &mut self.active {
            entry.resume(now);
        }
        true
    }

    #[must_use]
    pub fn next_expiry_deadline(&self) -> Option<Instant> {
        if self.timers_paused {
            return None;
        }
        self.active.iter().filter_map(|e| e.expires_at).min()
    }

    pub fn expire_due(&mut self, now: Instant) -> Vec<u32> {
        if self.timers_paused {
            return Vec::new();
        }
        let mut expired = Vec::new();
        self.active.retain(|entry| {
            if let Some(deadline) = entry.expires_at
                && deadline <= now
            {
                expired.push(entry.toast.record.id);
                return false;
            }
            true
        });
        self.clear_pause_if_empty();
        expired
    }

    pub fn remove_active(&mut self, id: u32) -> bool {
        if let Some(pos) = self.active.iter().position(|e| e.toast.record.id == id) {
            self.active.remove(pos);
            self.clear_pause_if_empty();
            true
        } else {
            false
        }
    }

    pub fn dismiss_newest(&mut self) -> Option<u32> {
        let id = self.active.pop_front().map(|e| e.toast.record.id);
        self.clear_pause_if_empty();
        id
    }

    pub fn dismiss_by_summary(&mut self, query: &str) -> Vec<u32> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut dismissed = Vec::new();
        self.active.retain(|entry| {
            if entry
                .toast
                .record
                .summary
                .to_ascii_lowercase()
                .contains(&needle)
            {
                dismissed.push(entry.toast.record.id);
                false
            } else {
                true
            }
        });
        self.clear_pause_if_empty();
        dismissed
    }

    pub fn dismiss_by_sync_tag(&mut self, tag: &str) -> Vec<u32> {
        let needle = tag.trim();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut dismissed = Vec::new();
        self.active.retain(|entry| {
            if entry.toast.record.overlay.sync_tag.as_deref() == Some(needle) {
                dismissed.push(entry.toast.record.id);
                false
            } else {
                true
            }
        });
        self.clear_pause_if_empty();
        dismissed
    }

    pub fn dismiss_all(&mut self) -> Vec<u32> {
        let ids = self.active.drain(..).map(|e| e.toast.record.id).collect();
        self.clear_pause_if_empty();
        ids
    }

    pub fn invoke(&mut self, id: Option<u32>) -> Option<InvokeTarget> {
        let target_id = match id {
            Some(i) => i,
            None => self.active.front().map(|e| e.toast.record.id)?,
        };
        let record = self
            .active
            .iter()
            .find(|e| e.toast.record.id == target_id)
            .map(|e| e.toast.record.clone())
            .or_else(|| self.history.iter().find(|h| h.id == target_id).cloned())?;

        let dbus_action_key = record
            .actions
            .iter()
            .find(|a| a.key == "default")
            .map(|a| a.key.clone());

        let dismissed_toast = if !record.overlay.resident {
            self.remove_active(target_id)
        } else {
            false
        };

        Some(InvokeTarget {
            id: target_id,
            dbus_action_key,
            sender_pid: record.sender_pid,
            desktop_entry: record.desktop_entry,
            app_name: record.app_name,
            resident: record.overlay.resident,
            dismissed_toast,
        })
    }

    pub fn invoke_action(&mut self, id: u32, key_or_index: &str) -> Option<InvokeTarget> {
        let record = self
            .active
            .iter()
            .find(|e| e.toast.record.id == id)
            .map(|e| e.toast.record.clone())
            .or_else(|| self.history.iter().find(|h| h.id == id).cloned())?;

        let visible_actions: Vec<&NotificationAction> = record
            .actions
            .iter()
            .filter(|a| a.key != "default")
            .collect();

        let action = record
            .actions
            .iter()
            .find(|a| a.key == key_or_index)
            .or_else(|| {
                key_or_index
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .and_then(|idx| visible_actions.get(idx).copied())
            })?;

        let dismissed_toast = if !record.overlay.resident {
            self.remove_active(id)
        } else {
            false
        };

        Some(InvokeTarget {
            id,
            dbus_action_key: Some(action.key.clone()),
            sender_pid: record.sender_pid,
            desktop_entry: record.desktop_entry,
            app_name: record.app_name,
            resident: record.overlay.resident,
            dismissed_toast,
        })
    }

    #[must_use]
    pub fn snapshot(&self) -> NotificationSnapshot {
        NotificationSnapshot {
            dbus_owned: self.dbus_owned,
            owner_name: self.owner_name.clone(),
            dnd: self.dnd,
            fullscreen_quiet_active: self.config.quiet_on_fullscreen && self.fullscreen_active,
            timers_paused: self.timers_paused,
            active_toasts: self.active.iter().map(|e| e.toast.clone()).collect(),
            history: self
                .history
                .iter()
                .filter(|r| !self.is_record_muted(r))
                .cloned()
                .collect(),
            unread_count: self.unread_count,
            muted_apps: self.muted_apps(),
            config: self.config.clone(),
        }
    }
}

#[cfg(test)]
mod tests;
