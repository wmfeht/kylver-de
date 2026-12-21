// SPDX-License-Identifier: MIT

//! Notification state engine: active toast queue, replacement/dedup, hover-pauseable expiry
//! timers, bounded history ring buffer, and atomic `0600` persistence.

use std::collections::{BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::images::{NotificationImageData, RawImageData};
use super::markup::MarkupSpan;
use super::{NotificationUrgency, NotificationsConfig};

mod ingest;
mod muting;
mod persistence;

pub use persistence::{NotificationPaths, PersistenceBatch};

/// Maximum UTF-8 byte length accepted for `app_name`.
pub const MAX_APP_NAME_BYTES: usize = 256;
/// Maximum UTF-8 byte length accepted for `summary`.
pub const MAX_SUMMARY_BYTES: usize = 2048;
/// Maximum UTF-8 byte length accepted for `body`.
pub const MAX_BODY_BYTES: usize = 32 * 1024;
/// Maximum number of `(action_key, label)` pairs accepted per notification.
pub const MAX_ACTION_PAIRS: usize = 16;
/// Maximum number of simultaneously active live toasts.
pub const MAX_LIVE_TOASTS: usize = 100;

/// Freedesktop `NotificationClosed` reason codes (spec v1.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u32)]
pub enum NotificationCloseReason {
    /// The notification expired automatically.
    Expired = 1,
    /// The notification was dismissed by the user.
    DismissedByUser = 2,
    /// The notification was closed via `CloseNotification`.
    ClosedByCall = 3,
    /// Undefined/reserved close reason (e.g. queue overflow eviction).
    Undefined = 4,
}

impl NotificationCloseReason {
    /// Returns the Freedesktop v1.2 wire code (`1..=4`).
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

/// Interactive action button attached to a notification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationAction {
    /// Freedesktop D-Bus action key (e.g. `"default"`, `"reply"`).
    pub key: String,
    /// Human-readable button label.
    pub label: String,
    /// Optional icon name when the `action-icons` hint is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_name: Option<String>,
}

/// Structured Freedesktop presentation/lifecycle hints stored on a notification.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationOverlayHint {
    /// Optional progress/OSD percentage (`0..=100`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<u8>,
    /// Whether action keys represent freedesktop icon names.
    #[serde(default)]
    pub action_icons: bool,
    /// Whether the notification should bypass persistent history.
    #[serde(default)]
    pub transient: bool,
    /// Whether invoking an action leaves the toast open.
    #[serde(default)]
    pub resident: bool,
    /// Optional synchronous replacement tag (`x-canonical-private-synchronous`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_tag: Option<String>,
    /// Optional sound theme event name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound_name: Option<String>,
    /// Optional local sound file path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound_file: Option<String>,
    /// Whether sound playback is suppressed.
    #[serde(default)]
    pub suppress_sound: bool,
}

/// Persistent notification record stored in the bounded Notification Center history ring buffer.
///
/// By construction, this struct **never** holds raw `image-data` RGBA pixel buffers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationRecord {
    /// Unique non-zero notification ID.
    pub id: u32,
    /// Sender application name.
    pub app_name: String,
    /// Optional `.desktop` entry identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_entry: Option<String>,
    /// Optional browser-lifted web origin (e.g. `"github.com"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_origin: Option<String>,
    /// Optional Freedesktop notification category.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Raw `app_icon` argument from `Notify`.
    pub app_icon: String,
    /// Resolved on-disk icon path for the app badge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_icon_path: Option<String>,
    /// Whether the app badge icon is symbolic (`*-symbolic`).
    #[serde(default)]
    pub app_icon_symbolic: bool,
    /// Validated persistent local image path, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_path: Option<String>,
    /// Notification headline summary.
    pub summary: String,
    /// Sanitized rich markup spans parsed from `body`.
    #[serde(default)]
    pub body_spans: Vec<MarkupSpan>,
    /// Collapsed single-line plain text body.
    pub body_plain: String,
    /// Effective urgency after rule evaluation.
    pub urgency: NotificationUrgency,
    /// Preserve the matching input when a rule changed the displayed urgency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_urgency: Option<NotificationUrgency>,
    /// Attached interactive actions.
    #[serde(default)]
    pub actions: Vec<NotificationAction>,
    /// Lifecycle and presentation hints.
    #[serde(default)]
    pub overlay: NotificationOverlayHint,
    /// Optional sender UNIX PID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_pid: Option<u32>,
    /// Creation timestamp in Unix milliseconds.
    pub created_at_ms: i64,
    /// `true` if toast presentation was suppressed (DND / fullscreen quiet).
    #[serde(default)]
    pub silenced: bool,
    /// Whether the user has read this history entry.
    #[serde(default)]
    pub read: bool,
}

impl NotificationRecord {
    /// Human-friendly source label for toast headers and Notification Center rows.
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

/// Live toast card currently queued for display on the toast overlay surface.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveToast {
    /// Underlying notification record.
    #[serde(flatten)]
    pub record: NotificationRecord,
    /// Bounded downsampled RGBA8888 thumbnail (`<= 128px`, `<= 64 KiB`), skipped in JSON.
    #[serde(skip)]
    pub image_data: Option<NotificationImageData>,
    /// Effective auto-expiry timeout in milliseconds (`None` = never auto-expires).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u32>,
    /// Remaining milliseconds before expiry (frozen while hover-paused or deferred).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_ms: Option<u64>,
}

impl ActiveToast {
    /// Notification ID.
    #[must_use]
    pub const fn id(&self) -> u32 {
        self.record.id
    }

    /// Application name.
    #[must_use]
    pub fn app_name(&self) -> &str {
        &self.record.app_name
    }

    /// Summary headline.
    #[must_use]
    pub fn summary(&self) -> &str {
        &self.record.summary
    }

    /// Urgency level.
    #[must_use]
    pub const fn urgency(&self) -> NotificationUrgency {
        self.record.urgency
    }
}

/// Immutable reactive snapshot of notification daemon state exposed via [`crate::ShellSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NotificationSnapshot {
    /// `true` when this process owns `org.freedesktop.Notifications` on session D-Bus.
    pub dbus_owned: bool,
    /// Unique D-Bus name currently owning `org.freedesktop.Notifications`, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_name: Option<String>,
    /// Whether Do Not Disturb mode is enabled.
    pub dnd: bool,
    /// Whether fullscreen quiet mode is actively suppressing toasts.
    pub fullscreen_quiet_active: bool,
    /// Whether toast auto-expiry countdowns are currently paused (e.g. pointer hover).
    pub timers_paused: bool,
    /// Live toast queue, including groups waiting for space (newest first).
    pub active_toasts: Vec<ActiveToast>,
    /// Persistent Notification Center history (newest first).
    pub history: Vec<NotificationRecord>,
    /// Number of unread items in `history`.
    pub unread_count: usize,
    /// Combined configured + runtime muted application names.
    pub muted_apps: Vec<String>,
    /// Active notification daemon configuration.
    pub config: NotificationsConfig,
}

/// Structured input for an incoming notification (from D-Bus `Notify` or local/offline callers).
#[derive(Clone, Debug, Default)]
pub struct IncomingNotification {
    /// Sender application name.
    pub app_name: String,
    /// Notification ID to replace (`0` allocates a new ID).
    pub replaces_id: u32,
    /// App icon name or file URI.
    pub app_icon: String,
    /// Notification summary headline.
    pub summary: String,
    /// Optional rich/plain notification body.
    pub body: String,
    /// Raw Freedesktop flat `[key, label, key, label, ...]` actions array.
    pub actions: Vec<String>,
    /// Requested timeout in milliseconds (`-1` = server default, `0` = never expire).
    pub expire_timeout: i32,
    /// Notification urgency.
    pub urgency: NotificationUrgency,
    /// Optional numeric progress/OSD value (`0..=100`).
    pub value: Option<i32>,
    /// Optional synchronous replacement tag (`x-canonical-private-synchronous`).
    pub sync_tag: Option<String>,
    /// Whether to omit from persistent history.
    pub transient: bool,
    /// Whether invoking an action keeps the toast open.
    pub resident: bool,
    /// Optional `.desktop` entry identifier.
    pub desktop_entry: Option<String>,
    /// Optional Freedesktop notification category.
    pub category: Option<String>,
    /// Whether action keys should be treated as icon names.
    pub action_icons: bool,
    /// Optional inline raw pixel image data.
    pub image_data: Option<RawImageData>,
    /// Optional local `image-path` / `file://` URI or icon name.
    pub image_path: Option<String>,
    /// Optional sender UNIX PID.
    pub sender_pid: Option<u32>,
    /// Optional Freedesktop sound theme event name.
    pub sound_name: Option<String>,
    /// Optional local audio file path.
    pub sound_file: Option<String>,
    /// Whether alert chime playback is suppressed.
    pub suppress_sound: bool,
}

/// Action invocation target returned when a user clicks a toast or action button.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvokeTarget {
    /// Notification ID.
    pub id: u32,
    /// D-Bus `ActionInvoked` key (e.g. `"default"` or a custom key), if applicable.
    pub dbus_action_key: Option<String>,
    /// Optional sender UNIX PID.
    pub sender_pid: Option<u32>,
    /// Optional `.desktop` entry identifier.
    pub desktop_entry: Option<String>,
    /// Sender application name.
    pub app_name: String,
    /// Whether the notification was marked `resident`.
    pub resident: bool,
    /// `true` if invoking dismissed the active toast.
    pub dismissed_toast: bool,
}

/// Result of ingesting a notification into [`NotificationStore`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotifyOutcome {
    /// Assigned notification ID.
    pub id: u32,
    /// `true` if dropped completely by an `ignore` or `mute` rule.
    pub ignored: bool,
    /// `true` if a live toast card was added/updated.
    pub shown_toast: bool,
    /// `true` if an alert chime should be triggered.
    pub should_play_sound: bool,
    /// Requested sound event name, if any.
    pub sound_name: Option<String>,
    /// Requested local sound file path, if any.
    pub sound_file: Option<String>,
    /// IDs evicted if the live toast queue exceeded [`MAX_LIVE_TOASTS`].
    pub evicted_ids: Vec<u32>,
}

/// Safely truncates `s` to at most `max_bytes` on a valid UTF-8 character boundary.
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

/// Core in-memory state machine backing [`super::NotificationService`].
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
    /// Creates a store initialized with `config` and `paths`, loading any previously persisted
    /// DND state and non-transient notification history.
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

    /// Updates D-Bus ownership status (`org.freedesktop.Notifications`).
    pub fn set_dbus_ownership(&mut self, owned: bool, owner_name: Option<String>) -> bool {
        if self.dbus_owned == owned && self.owner_name == owner_name {
            return false;
        }
        self.dbus_owned = owned;
        self.owner_name = owner_name;
        true
    }

    /// Updates runtime configuration (clamping values, reconciling runtime mute overrides, and
    /// enforcing updated history limit) using the current monotonic clock if paused timers need
    /// to be resumed.
    pub fn update_config(&mut self, next: NotificationsConfig) -> bool {
        self.update_config_at(next, Instant::now())
    }

    /// Updates runtime configuration (clamping values, reconciling runtime mute overrides, and
    /// enforcing updated history limit), resuming any paused expiry timers relative to `now`
    /// when `pause_on_hover` is disabled.
    pub fn update_config_at(&mut self, next: NotificationsConfig, now: Instant) -> bool {
        self.apply_config(next, now).is_some()
    }

    /// A changed policy returns the IDs of any toasts it dismissed.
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
        while self.history.len() > self.config.history_limit {
            if let Some(dropped) = self.history.pop_back()
                && !dropped.read
            {
                self.unread_count = self.unread_count.saturating_sub(1);
            }
            self.history_dirty = true;
        }
    }

    /// Updates whether the focused monitor currently hosts a fullscreen window.
    pub fn set_fullscreen_active(&mut self, active: bool) -> bool {
        if self.fullscreen_active == active {
            return false;
        }
        self.fullscreen_active = active;
        true
    }

    /// Sets Do Not Disturb state and marks state persistence dirty.
    pub fn set_dnd(&mut self, enabled: bool) -> bool {
        if self.dnd != enabled {
            self.dnd = enabled;
            self.state_dirty = true;
        }
        self.dnd
    }

    /// Toggles Do Not Disturb state and returns the new value.
    pub fn toggle_dnd(&mut self) -> bool {
        self.set_dnd(!self.dnd)
    }

    /// Returns whether Do Not Disturb is currently enabled.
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

    /// Pauses all active toast expiry timers (e.g. while pointer hovers over the toast stack).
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

    /// Resumes paused toast expiry timers from their frozen `remaining_ms`.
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

    /// Returns the earliest active expiry deadline, or `None` when timers are paused or zero
    /// expiring toasts are live.
    #[must_use]
    pub fn next_expiry_deadline(&self) -> Option<Instant> {
        if self.timers_paused {
            return None;
        }
        self.active.iter().filter_map(|e| e.expires_at).min()
    }

    /// Removes and returns IDs of all active toasts whose expiry deadline is `<= now`.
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

    /// Removes an active toast by `id`. Returns `true` if a live toast was removed.
    pub fn remove_active(&mut self, id: u32) -> bool {
        if let Some(pos) = self.active.iter().position(|e| e.toast.record.id == id) {
            self.active.remove(pos);
            self.clear_pause_if_empty();
            true
        } else {
            false
        }
    }

    /// Dismisses the newest active toast and returns its ID.
    pub fn dismiss_newest(&mut self) -> Option<u32> {
        let id = self.active.pop_front().map(|e| e.toast.record.id);
        self.clear_pause_if_empty();
        id
    }

    /// Dismisses all active toasts whose summary contains `query` (case-insensitive substring).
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

    /// Dismisses all active toasts and returns their IDs.
    pub fn dismiss_all(&mut self) -> Vec<u32> {
        let ids = self.active.drain(..).map(|e| e.toast.record.id).collect();
        self.clear_pause_if_empty();
        ids
    }

    /// Resolves default invocation for `id` (or newest active toast if `None`).
    /// Dismisses the active toast unless `resident == true`.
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

    /// Resolves a specific action by exact `key` or 0-based numeric index for `id`.
    /// Dismisses the active toast unless `resident == true`.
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

    /// Produces an immutable [`NotificationSnapshot`] suitable for reactive UI consumption.
    #[must_use]
    pub fn snapshot(&self) -> NotificationSnapshot {
        NotificationSnapshot {
            dbus_owned: self.dbus_owned,
            owner_name: self.owner_name.clone(),
            dnd: self.dnd,
            fullscreen_quiet_active: self.config.quiet_on_fullscreen && self.fullscreen_active,
            timers_paused: self.timers_paused,
            active_toasts: self.active.iter().map(|e| e.toast.clone()).collect(),
            history: self.history.iter().cloned().collect(),
            unread_count: self.unread_count,
            muted_apps: self.muted_apps(),
            config: self.config.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::images::NotificationImageResolver;

    fn running_toast(config: NotificationsConfig, start: Instant) -> (NotificationStore, u32) {
        let mut store = NotificationStore::new(config, NotificationPaths::in_memory());
        let toast = store.ingest(
            IncomingNotification {
                app_name: "Mail".into(),
                summary: "New message".into(),
                expire_timeout: 5_000,
                ..IncomingNotification::default()
            },
            &NotificationImageResolver::new(),
            start,
        );
        assert!(toast.shown_toast);
        assert_eq!(
            store.next_expiry_deadline(),
            Some(start + Duration::from_secs(5))
        );
        (store, toast.id)
    }

    #[test]
    fn deferring_a_running_toast_preserves_only_its_unspent_lifetime() {
        let start = Instant::now();
        let (mut store, id) = running_toast(NotificationsConfig::default(), start);
        assert!(store.defer_toasts(&[id], start + Duration::from_secs(1)));
        assert!(!store.snapshot().timers_paused);
        assert!(store.next_expiry_deadline().is_none());

        let promoted = start + Duration::from_secs(30);
        assert!(store.expire_due(promoted).is_empty());
        assert!(store.defer_toasts(&[], promoted));
        let deadline = promoted + Duration::from_secs(4);
        assert_eq!(store.next_expiry_deadline(), Some(deadline));
        let before = deadline - Duration::from_millis(1);
        assert!(store.expire_due(before).is_empty());
        assert_eq!(store.expire_due(deadline), vec![id]);
    }

    #[test]
    fn update_config_at_resumes_paused_timers_relative_to_virtual_now() {
        let mut cfg = NotificationsConfig {
            pause_on_hover: true,
            default_timeout_ms: 5_000,
            ..NotificationsConfig::default()
        };
        let t0 = Instant::now();
        let (mut store, id) = running_toast(cfg.clone(), t0);

        // Pause 2s into the 5s timeout -> 3s remaining.
        let t_pause = t0 + Duration::from_secs(2);
        assert!(store.pause_timers(t_pause));
        assert!(store.snapshot().timers_paused);
        assert!(store.next_expiry_deadline().is_none());

        // Advance to a virtual clock well ahead of wall-clock Instant::now(), then disable
        // `pause_on_hover` via `update_config_at`.
        let t_resume = t0 + Duration::from_secs(60);
        cfg.pause_on_hover = false;
        assert!(store.update_config_at(cfg, t_resume));
        assert!(!store.snapshot().timers_paused);

        let deadline = store
            .next_expiry_deadline()
            .expect("resumed toast should have an expiry deadline");
        assert!(
            deadline > t_resume,
            "resumed deadline must be strictly after virtual now"
        );
        assert_eq!(deadline, t_resume + Duration::from_secs(3));

        // Must not prematurely expire at `t_resume` or just before the remaining 3s elapses.
        assert!(store.expire_due(t_resume).is_empty());
        assert!(
            store
                .expire_due(t_resume + Duration::from_millis(2_999))
                .is_empty()
        );
        assert_eq!(store.snapshot().active_toasts.len(), 1);

        // Expires deterministically at `t_resume + 3s`.
        let expired = store.expire_due(t_resume + Duration::from_secs(3));
        assert_eq!(expired, vec![id]);
        assert!(store.snapshot().active_toasts.is_empty());
    }

    #[test]
    fn update_config_at_keeps_timers_paused_when_pause_on_hover_stays_enabled() {
        let mut cfg = NotificationsConfig {
            pause_on_hover: true,
            ..NotificationsConfig::default()
        };
        let mut store = NotificationStore::new(cfg.clone(), NotificationPaths::in_memory());
        let resolver = NotificationImageResolver::new();

        let t0 = Instant::now();
        let outcome = store.ingest(
            IncomingNotification {
                app_name: "Chat".to_owned(),
                summary: "Ping".to_owned(),
                expire_timeout: 4_000,
                ..IncomingNotification::default()
            },
            &resolver,
            t0,
        );
        assert!(outcome.shown_toast);
        assert!(store.pause_timers(t0 + Duration::from_secs(1)));

        cfg.history_limit = 50;
        let t_update = t0 + Duration::from_secs(60);
        assert!(store.update_config_at(cfg, t_update));
        assert!(store.snapshot().timers_paused);
        assert!(store.next_expiry_deadline().is_none());
        assert!(
            store
                .expire_due(t_update + Duration::from_secs(10))
                .is_empty()
        );
    }

    #[test]
    fn mark_read_updates_single_entry_decrements_unread_and_persists() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = NotificationPaths::from_dir(dir.path());
        let resolver = NotificationImageResolver::with_roots_and_cache(
            Vec::new(),
            Some(Vec::new()),
            dir.path().join("ephemeral-images"),
        );
        let mut store = NotificationStore::new(NotificationsConfig::default(), paths.clone());
        let now = Instant::now();
        let entry = |app: &str, summary: &str| IncomingNotification {
            app_name: app.to_owned(),
            summary: summary.to_owned(),
            expire_timeout: -1,
            ..IncomingNotification::default()
        };

        let first = store.ingest(entry("Mail", "First"), &resolver, now);
        let second = store.ingest(
            entry("Chat", "Second"),
            &resolver,
            now + Duration::from_millis(10),
        );
        store.flush_persistence().expect("flush initial");
        assert!(!store.mark_read(999_999) && !store.has_pending_persistence());

        assert!(store.mark_read(first.id) && store.has_pending_persistence());
        store.flush_persistence().expect("flush after mark_read");
        assert!(!store.mark_read(first.id) && !store.has_pending_persistence());

        let reloaded = NotificationStore::new(NotificationsConfig::default(), paths);
        let snap = reloaded.snapshot();
        let read_flags: Vec<(u32, bool)> = snap.history.iter().map(|h| (h.id, h.read)).collect();
        assert_eq!(snap.unread_count, 1);
        assert!(read_flags.contains(&(first.id, true)));
        assert!(read_flags.contains(&(second.id, false)));
    }
}
