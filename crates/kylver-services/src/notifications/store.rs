//! Notification state engine: active toast queue, replacement/dedup, hover-pauseable expiry
//! timers, bounded history ring buffer, and atomic `0600` persistence.

use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::ServiceError;
use crate::config::{kylver_state_dir, write_file_atomic_private};

use super::images::{NotificationImageData, NotificationImageResolver, RawImageData};
use super::markup::{MarkupSpan, parse_body};
use super::rules::{RuleMatchContext, evaluate_rules, strip_desktop_suffix};
use super::{
    MAX_NOTIFICATION_TIMEOUT_MS, MIN_NOTIFICATION_TIMEOUT_MS, NotificationUrgency,
    NotificationsConfig,
};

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
    /// Remaining milliseconds before expiry (frozen while hover-paused).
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
    /// Currently visible toast cards (newest first).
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

fn parse_dbus_actions(raw: &[String], action_icons: bool) -> Vec<NotificationAction> {
    let mut out = Vec::new();
    let mut iter = raw.iter();
    while let (Some(key), Some(label)) = (iter.next(), iter.next()) {
        if out.len() >= MAX_ACTION_PAIRS {
            break;
        }
        let clean_key = truncate_utf8(key.trim(), 128);
        if clean_key.is_empty() || clean_key.contains('\0') {
            continue;
        }
        let clean_label = truncate_utf8(label.trim(), 256);
        let icon_name = (action_icons && clean_key != "default").then(|| clean_key.clone());
        out.push(NotificationAction {
            key: clean_key,
            label: clean_label,
            icon_name,
        });
    }
    out
}

fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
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

struct ActiveToastEntry {
    toast: ActiveToast,
    expires_at: Option<Instant>,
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

    fn load_persisted(&mut self) {
        if let Some(state_path) = self.paths.state_path.as_deref()
            && let Ok(raw) = fs::read_to_string(state_path)
            && let Ok(state) = serde_json::from_str::<PersistedState>(&raw)
        {
            self.dnd = state.dnd;
        }
        if self.config.persist_history
            && let Some(history_path) = self.paths.history_path.as_deref()
            && let Ok(raw) = fs::read_to_string(history_path)
            && let Ok(records) = serde_json::from_str::<Vec<NotificationRecord>>(&raw)
        {
            let limit = self.config.history_limit;
            let mut max_id = 0u32;
            for rec in records
                .into_iter()
                .filter(|r| !r.overlay.transient)
                .take(limit)
            {
                max_id = max_id.max(rec.id);
                if !rec.read {
                    self.unread_count = self.unread_count.saturating_add(1);
                }
                self.history.push_back(rec);
            }
            if let Some(next) = max_id.checked_add(1)
                && next > self.next_id
            {
                self.next_id = next;
            }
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
        let clamped = next.clamped();
        let config_changed = self.config != clamped;
        let had_runtime_mutes = !self.runtime_muted_apps.is_empty();
        self.runtime_muted_apps.clear();
        if !config_changed && !had_runtime_mutes {
            return false;
        }
        if config_changed {
            self.config = clamped;
            while self.history.len() > self.config.history_limit {
                if let Some(dropped) = self.history.pop_back()
                    && !dropped.read
                {
                    self.unread_count = self.unread_count.saturating_sub(1);
                }
                self.history_dirty = true;
            }
            if !self.config.pause_on_hover && self.timers_paused {
                self.resume_timers(now);
            }
        }
        true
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

    /// Adds or removes an application from the runtime mute set.
    pub fn set_app_muted(&mut self, app_name: &str, muted: bool) -> bool {
        let key = strip_desktop_suffix(app_name).to_ascii_lowercase();
        if key.is_empty() {
            return false;
        }
        if muted {
            self.runtime_muted_apps.insert(key)
        } else {
            let before_rt = self.runtime_muted_apps.len();
            self.runtime_muted_apps
                .retain(|m| !strip_desktop_suffix(m).eq_ignore_ascii_case(&key));
            let before_cfg = self.config.muted_apps.len();
            self.config
                .muted_apps
                .retain(|m| !strip_desktop_suffix(m).eq_ignore_ascii_case(&key));
            self.runtime_muted_apps.len() != before_rt || self.config.muted_apps.len() != before_cfg
        }
    }

    fn resolve_timeout_ms(
        &self,
        expire_timeout: i32,
        urgency: NotificationUrgency,
        rule_override_ms: Option<u32>,
    ) -> Option<u32> {
        if expire_timeout == 0 {
            return None;
        }
        if let Some(override_ms) = rule_override_ms {
            return if override_ms == 0 {
                None
            } else {
                Some(override_ms.clamp(MIN_NOTIFICATION_TIMEOUT_MS, MAX_NOTIFICATION_TIMEOUT_MS))
            };
        }
        if expire_timeout > 0 {
            let raw = u32::try_from(expire_timeout).unwrap_or(MAX_NOTIFICATION_TIMEOUT_MS);
            return Some(raw.clamp(MIN_NOTIFICATION_TIMEOUT_MS, MAX_NOTIFICATION_TIMEOUT_MS));
        }
        match urgency {
            NotificationUrgency::Low => Some(
                self.config
                    .low_timeout_ms
                    .clamp(MIN_NOTIFICATION_TIMEOUT_MS, MAX_NOTIFICATION_TIMEOUT_MS),
            ),
            NotificationUrgency::Normal => Some(
                self.config
                    .default_timeout_ms
                    .clamp(MIN_NOTIFICATION_TIMEOUT_MS, MAX_NOTIFICATION_TIMEOUT_MS),
            ),
            NotificationUrgency::Critical => {
                if self.config.critical_timeout_ms == 0 {
                    None
                } else {
                    Some(
                        self.config
                            .critical_timeout_ms
                            .clamp(MIN_NOTIFICATION_TIMEOUT_MS, MAX_NOTIFICATION_TIMEOUT_MS),
                    )
                }
            }
        }
    }

    /// Ingests an incoming notification, resolving markup, images, rules, replacement/dedup,
    /// expiry deadlines, and history persistence.
    pub fn ingest(
        &mut self,
        incoming: IncomingNotification,
        resolver: &NotificationImageResolver,
        now: Instant,
    ) -> NotifyOutcome {
        let app_name = truncate_utf8(incoming.app_name.trim(), MAX_APP_NAME_BYTES);
        let summary = truncate_utf8(&incoming.summary, MAX_SUMMARY_BYTES);
        let body_raw = truncate_utf8(&incoming.body, MAX_BODY_BYTES);
        let desktop_entry = incoming
            .desktop_entry
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_utf8(s, MAX_APP_NAME_BYTES));
        let category = incoming
            .category
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_utf8(s, 128));
        let sync_tag = incoming
            .sync_tag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_utf8(s, 128));

        let decision = evaluate_rules(
            &self.config,
            self.dnd,
            self.fullscreen_active,
            &self.runtime_muted_apps,
            &RuleMatchContext {
                app_name: &app_name,
                desktop_entry: desktop_entry.as_deref(),
                category: category.as_deref(),
                urgency: incoming.urgency,
                summary: &summary,
            },
        );

        if decision.ignore {
            let id = if incoming.replaces_id > 0 {
                incoming.replaces_id
            } else {
                self.alloc_id()
            };
            return NotifyOutcome {
                id,
                ignored: true,
                shown_toast: false,
                should_play_sound: false,
                sound_name: None,
                sound_file: None,
                evicted_ids: Vec::new(),
            };
        }

        let parsed_body = parse_body(&body_raw, &app_name, desktop_entry.as_deref());
        let resolved_images = resolver.resolve(
            incoming.image_data.as_ref(),
            incoming.image_path.as_deref(),
            &incoming.app_icon,
            desktop_entry.as_deref(),
        );

        let actions = parse_dbus_actions(&incoming.actions, incoming.action_icons);
        let value = incoming.value.map(|v| v.clamp(0, 100) as u8);

        let overlay = NotificationOverlayHint {
            value,
            action_icons: incoming.action_icons,
            transient: incoming.transient,
            resident: incoming.resident,
            sync_tag: sync_tag.clone(),
            sound_name: incoming.sound_name.clone(),
            sound_file: incoming.sound_file.clone(),
            suppress_sound: incoming.suppress_sound || decision.suppress_sound,
        };

        let timeout_ms = self.resolve_timeout_ms(
            incoming.expire_timeout,
            decision.effective_urgency,
            decision.timeout_override_ms,
        );
        let (expires_at, remaining_ms) = match timeout_ms {
            Some(ms) => {
                let rem = u64::from(ms);
                if self.timers_paused {
                    (None, Some(rem))
                } else {
                    (Some(now + Duration::from_millis(rem)), Some(rem))
                }
            }
            None => (None, None),
        };

        let existing_idx = if incoming.replaces_id > 0 {
            self.active
                .iter()
                .position(|entry| entry.toast.record.id == incoming.replaces_id)
        } else if let Some(ref tag) = sync_tag {
            self.active.iter().position(|entry| {
                entry.toast.record.app_name.eq_ignore_ascii_case(&app_name)
                    && entry.toast.record.overlay.sync_tag.as_deref() == Some(tag.as_str())
            })
        } else {
            self.find_live_duplicate(&app_name, &summary, &parsed_body.body_plain, &actions)
        };

        let is_replacement = existing_idx.is_some();
        let id = if let Some(idx) = existing_idx {
            self.active[idx].toast.record.id
        } else if incoming.replaces_id > 0 {
            if let Some(next) = incoming.replaces_id.checked_add(1)
                && next > self.next_id
            {
                self.next_id = next;
            }
            incoming.replaces_id
        } else {
            self.alloc_id()
        };

        let record = NotificationRecord {
            id,
            app_name,
            desktop_entry,
            source_origin: parsed_body.source_origin,
            category,
            app_icon: truncate_utf8(incoming.app_icon.trim(), 512),
            app_icon_path: resolved_images.app_icon_path,
            app_icon_symbolic: resolved_images.app_icon_symbolic,
            image_path: resolved_images.image_path,
            summary,
            body_spans: parsed_body.spans,
            body_plain: parsed_body.body_plain,
            urgency: decision.effective_urgency,
            actions,
            overlay: overlay.clone(),
            sender_pid: incoming.sender_pid,
            created_at_ms: current_unix_ms(),
            silenced: decision.silenced,
            read: false,
        };

        if !record.overlay.transient {
            if let Some(pos) = self.history.iter().position(|h| h.id == id) {
                let was_read = self.history[pos].read;
                self.history[pos] = record.clone();
                if was_read {
                    self.unread_count = self.unread_count.saturating_add(1);
                }
            } else {
                self.history.push_front(record.clone());
                self.unread_count = self.unread_count.saturating_add(1);
                while self.history.len() > self.config.history_limit {
                    if let Some(dropped) = self.history.pop_back()
                        && !dropped.read
                    {
                        self.unread_count = self.unread_count.saturating_sub(1);
                    }
                }
            }
            self.history_dirty = true;
        } else {
            let _ = self.remove_history(id);
        }

        let mut evicted_ids = Vec::new();
        if decision.show_toast {
            let toast = ActiveToast {
                record,
                image_data: resolved_images.image_data,
                timeout_ms,
                remaining_ms,
            };
            let entry = ActiveToastEntry { toast, expires_at };
            if let Some(idx) = existing_idx {
                self.active[idx] = entry;
            } else {
                self.active.push_front(entry);
                while self.active.len() > MAX_LIVE_TOASTS {
                    if let Some(evicted) = self.active.pop_back() {
                        evicted_ids.push(evicted.toast.record.id);
                    }
                }
            }
        } else if let Some(idx) = existing_idx {
            self.active.remove(idx);
            self.clear_pause_if_empty();
        }

        let should_play_sound = decision.show_toast && !overlay.suppress_sound && !is_replacement;

        NotifyOutcome {
            id,
            ignored: false,
            shown_toast: decision.show_toast,
            should_play_sound,
            sound_name: overlay.sound_name,
            sound_file: overlay.sound_file,
            evicted_ids,
        }
    }

    fn find_live_duplicate(
        &self,
        app_name: &str,
        summary: &str,
        body_plain: &str,
        actions: &[NotificationAction],
    ) -> Option<usize> {
        self.active.iter().position(|entry| {
            let rec = &entry.toast.record;
            rec.app_name.eq_ignore_ascii_case(app_name)
                && rec.summary == summary
                && rec.body_plain == body_plain
                && rec.actions.len() == actions.len()
                && rec
                    .actions
                    .iter()
                    .zip(actions.iter())
                    .all(|(a, b)| a.key == b.key)
        })
    }

    fn clear_pause_if_empty(&mut self) {
        if self.active.is_empty() {
            self.timers_paused = false;
        }
    }

    /// Pauses all active toast expiry timers (e.g. while pointer hovers over the toast stack).
    pub fn pause_timers(&mut self, now: Instant) -> bool {
        if !self.config.pause_on_hover || self.timers_paused || self.active.is_empty() {
            return false;
        }
        self.timers_paused = true;
        for entry in &mut self.active {
            if let Some(deadline) = entry.expires_at.take() {
                let rem = deadline.saturating_duration_since(now).as_millis();
                entry.toast.remaining_ms = Some(u64::try_from(rem).unwrap_or(u64::MAX).max(1));
            }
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
            if let Some(rem) = entry.toast.remaining_ms {
                entry.expires_at = Some(now + Duration::from_millis(rem));
            }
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
        if self.history_dirty
            && self.config.persist_history
            && let Some(history_path) = self.paths.history_path.clone()
        {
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

    /// Produces an immutable [`NotificationSnapshot`] suitable for reactive UI consumption.
    #[must_use]
    pub fn snapshot(&self) -> NotificationSnapshot {
        let mut muted_set: BTreeSet<String> = self
            .config
            .muted_apps
            .iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !strip_desktop_suffix(s).is_empty())
            .collect();
        for rt in &self.runtime_muted_apps {
            let rt_stem = strip_desktop_suffix(rt);
            if !rt_stem.is_empty()
                && !muted_set
                    .iter()
                    .any(|m| strip_desktop_suffix(m).eq_ignore_ascii_case(rt_stem))
            {
                muted_set.insert(rt.clone());
            }
        }
        NotificationSnapshot {
            dbus_owned: self.dbus_owned,
            owner_name: self.owner_name.clone(),
            dnd: self.dnd,
            fullscreen_quiet_active: self.config.quiet_on_fullscreen && self.fullscreen_active,
            timers_paused: self.timers_paused,
            active_toasts: self.active.iter().map(|e| e.toast.clone()).collect(),
            history: self.history.iter().cloned().collect(),
            unread_count: self.unread_count,
            muted_apps: muted_set.into_iter().collect(),
            config: self.config.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_config_at_resumes_paused_timers_relative_to_virtual_now() {
        let mut cfg = NotificationsConfig {
            pause_on_hover: true,
            default_timeout_ms: 5_000,
            ..NotificationsConfig::default()
        };
        let mut store = NotificationStore::new(cfg.clone(), NotificationPaths::in_memory());
        let resolver = NotificationImageResolver::new();

        let t0 = Instant::now();
        let outcome = store.ingest(
            IncomingNotification {
                app_name: "Mail".to_owned(),
                summary: "Hello".to_owned(),
                expire_timeout: 5_000,
                ..IncomingNotification::default()
            },
            &resolver,
            t0,
        );
        assert!(outcome.shown_toast);
        assert_eq!(
            store.next_expiry_deadline(),
            Some(t0 + Duration::from_secs(5))
        );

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
        assert_eq!(expired, vec![outcome.id]);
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
}
