//! Native in-process Freedesktop `org.freedesktop.Notifications` (spec v1.2) daemon,
//! safe markup parser, bounded image/icon resolver, rule engine, optional alert chime,
//! Notification Center history, Do Not Disturb, and toast deck.

pub mod dbus;
pub mod images;
pub mod markup;
pub mod rules;
pub mod sound;
pub mod store;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kylver_protocol::ipc::WindowSummary;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use zbus::Connection;

use crate::ServiceError;

pub use dbus::{
    NOTIFICATIONS_BUS_NAME, NOTIFICATIONS_INTERFACE, NOTIFICATIONS_OBJECT_PATH, ParsedDbusHints,
    SERVER_CAPABILITIES, SPEC_VERSION, notifications_dbus_disabled_by_env, parse_dbus_hints,
    parse_image_data_value,
};
pub use images::{
    MAX_IMAGE_DATA_BYTES, MAX_IMAGE_DATA_DIM, MAX_THUMBNAIL_DIM, NotificationImageData,
    NotificationImageResolver, RawImageData, ResolvedNotificationImages,
    decode_and_downsample_file, fit_dimensions, is_safe_local_file_path,
    validate_and_downsample_image_data, validate_local_image_path,
};
pub use markup::{
    MarkupSpan, ParsedBody, decode_entities_bounded, is_known_browser, parse_body, validate_url,
};
pub use rules::{RuleDecision, RuleMatchContext, evaluate_rules, glob_matches_ci, is_app_muted};
pub use sound::{
    DEFAULT_SOUND_COOLDOWN, DEFAULT_SOUND_NAME, SoundPlayer, SoundRequest,
    resolve_freedesktop_sound_file, validate_sound_file, validate_sound_name,
};
pub use store::{
    ActiveToast, IncomingNotification, InvokeTarget, MAX_ACTION_PAIRS, MAX_APP_NAME_BYTES,
    MAX_BODY_BYTES, MAX_LIVE_TOASTS, MAX_SUMMARY_BYTES, NotificationAction,
    NotificationCloseReason, NotificationOverlayHint, NotificationPaths, NotificationRecord,
    NotificationSnapshot, NotificationStore, NotifyOutcome, PersistenceBatch, truncate_utf8,
};

/// Default notification toast card width in logical pixels.
pub const DEFAULT_NOTIFICATION_WIDTH: u32 = 344;
/// Minimum allowed toast width in logical pixels.
pub const MIN_NOTIFICATION_WIDTH: u32 = 300;
/// Maximum allowed toast width in logical pixels.
pub const MAX_NOTIFICATION_WIDTH: u32 = 440;
/// Default maximum simultaneously visible toast cards.
pub const DEFAULT_NOTIFICATION_MAX_VISIBLE: usize = 4;
/// Minimum allowed visible toast card count.
pub const MIN_NOTIFICATION_MAX_VISIBLE: usize = 1;
/// Maximum allowed visible toast card count.
pub const MAX_NOTIFICATION_MAX_VISIBLE: usize = 8;
/// Default auto-expiry timeout for normal-urgency notifications (ms).
pub const DEFAULT_NOTIFICATION_TIMEOUT_MS: u32 = 8_000;
/// Default auto-expiry timeout for low-urgency notifications (ms).
pub const DEFAULT_NOTIFICATION_LOW_TIMEOUT_MS: u32 = 5_000;
/// Default auto-expiry timeout for critical notifications (`0` = sticky).
pub const DEFAULT_NOTIFICATION_CRITICAL_TIMEOUT_MS: u32 = 0;
/// Minimum clamped auto-expiry timeout (ms).
pub const MIN_NOTIFICATION_TIMEOUT_MS: u32 = 1_000;
/// Maximum clamped auto-expiry timeout (ms).
pub const MAX_NOTIFICATION_TIMEOUT_MS: u32 = 30_000;
/// Default persistent Notification Center history capacity.
pub const DEFAULT_NOTIFICATION_HISTORY_LIMIT: usize = 100;
/// Minimum allowed history capacity.
pub const MIN_NOTIFICATION_HISTORY_LIMIT: usize = 20;
/// Maximum allowed history capacity.
pub const MAX_NOTIFICATION_HISTORY_LIMIT: usize = 500;

const PERSIST_DEBOUNCE: Duration = Duration::from_secs(2);

const fn default_true() -> bool {
    true
}

const fn default_notif_width() -> u32 {
    DEFAULT_NOTIFICATION_WIDTH
}

const fn default_notif_max_visible() -> usize {
    DEFAULT_NOTIFICATION_MAX_VISIBLE
}

const fn default_notif_timeout_ms() -> u32 {
    DEFAULT_NOTIFICATION_TIMEOUT_MS
}

const fn default_notif_low_timeout_ms() -> u32 {
    DEFAULT_NOTIFICATION_LOW_TIMEOUT_MS
}

const fn default_notif_critical_timeout_ms() -> u32 {
    DEFAULT_NOTIFICATION_CRITICAL_TIMEOUT_MS
}

const fn default_notif_history_limit() -> usize {
    DEFAULT_NOTIFICATION_HISTORY_LIMIT
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires &T"
)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// Screen corner or edge where notification toast cards are anchored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotificationAnchor {
    /// Top-right screen corner.
    #[default]
    TopRight,
    /// Top-center screen edge.
    TopCenter,
    /// Top-left screen corner.
    TopLeft,
    /// Bottom-right screen corner.
    BottomRight,
    /// Bottom-center screen edge.
    BottomCenter,
    /// Bottom-left screen corner.
    BottomLeft,
}

impl NotificationAnchor {
    /// All six supported toast anchor positions.
    pub const ALL: [Self; 6] = [
        Self::TopRight,
        Self::TopCenter,
        Self::TopLeft,
        Self::BottomRight,
        Self::BottomCenter,
        Self::BottomLeft,
    ];

    /// Returns `true` when toasts stack downward from the top edge.
    #[must_use]
    pub const fn is_top(self) -> bool {
        matches!(self, Self::TopRight | Self::TopCenter | Self::TopLeft)
    }

    /// Returns `true` when toasts stack upward from the bottom edge.
    #[must_use]
    pub const fn is_bottom(self) -> bool {
        !self.is_top()
    }
}

/// Freedesktop notification urgency level (`0 = low`, `1 = normal`, `2 = critical`).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum NotificationUrgency {
    /// Low urgency (`0`).
    Low,
    /// Normal urgency (`1`).
    #[default]
    Normal,
    /// Critical urgency (`2`).
    Critical,
}

impl NotificationUrgency {
    /// Converts a Freedesktop D-Bus `urgency` byte (`0`, `1`, `2`) into [`Self`].
    #[must_use]
    pub const fn from_dbus_byte(raw: u8) -> Self {
        match raw {
            0 => Self::Low,
            2 => Self::Critical,
            _ => Self::Normal,
        }
    }

    /// Converts [`Self`] into its Freedesktop D-Bus `urgency` byte (`0`, `1`, `2`).
    #[must_use]
    pub const fn as_dbus_byte(self) -> u8 {
        match self {
            Self::Low => 0,
            Self::Normal => 1,
            Self::Critical => 2,
        }
    }
}

/// Ordered per-app / pattern notification matching rule.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationRule {
    /// Case-insensitive glob matched against `app_name`.
    #[serde(default, alias = "app_name", skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    /// Case-insensitive glob matched against `desktop-entry`.
    #[serde(
        default,
        alias = "desktop_entry",
        skip_serializing_if = "Option::is_none"
    )]
    pub desktop_entry: Option<String>,
    /// Case-insensitive glob matched against Freedesktop `category`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Exact urgency filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgency: Option<NotificationUrgency>,
    /// Case-insensitive substring matched against `summary`.
    #[serde(
        default,
        alias = "summary_contains",
        skip_serializing_if = "Option::is_none"
    )]
    pub summary_contains: Option<String>,
    /// Drop matching notifications silently.
    #[serde(default, skip_serializing_if = "is_false")]
    pub mute: bool,
    /// Drop matching notifications without recording history.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ignore: bool,
    /// Allow matching notifications to show even during DND or fullscreen quiet.
    #[serde(default, alias = "bypass_dnd", skip_serializing_if = "is_false")]
    pub bypass_dnd: bool,
    /// Optional explicit auto-expiry timeout override (`Some(0)` = never expire).
    #[serde(default, alias = "timeout_ms", skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u32>,
    /// Optional urgency override applied to matching notifications.
    #[serde(
        default,
        alias = "urgency_override",
        skip_serializing_if = "Option::is_none"
    )]
    pub urgency_override: Option<NotificationUrgency>,
}

/// Native notification daemon & toast overlay configuration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationsConfig {
    /// Screen corner/edge anchor for toast cards.
    #[serde(default)]
    pub anchor: NotificationAnchor,
    /// Toast card width in logical pixels (`300..=440`).
    #[serde(default = "default_notif_width")]
    pub width: u32,
    /// Maximum simultaneously visible toast cards (`1..=8`).
    #[serde(default = "default_notif_max_visible", alias = "max_visible")]
    pub max_visible: usize,
    /// Default auto-expiry timeout for normal notifications in ms.
    #[serde(default = "default_notif_timeout_ms", alias = "default_timeout_ms")]
    pub default_timeout_ms: u32,
    /// Default auto-expiry timeout for low-urgency notifications in ms.
    #[serde(default = "default_notif_low_timeout_ms", alias = "low_timeout_ms")]
    pub low_timeout_ms: u32,
    /// Default auto-expiry timeout for critical notifications in ms (`0` = sticky).
    #[serde(
        default = "default_notif_critical_timeout_ms",
        alias = "critical_timeout_ms"
    )]
    pub critical_timeout_ms: u32,
    /// Whether hovering over toast cards pauses auto-expiry countdowns.
    #[serde(default = "default_true", alias = "pause_on_hover")]
    pub pause_on_hover: bool,
    /// Whether non-critical toasts are silenced while a fullscreen window is active.
    #[serde(default = "default_true", alias = "quiet_on_fullscreen")]
    pub quiet_on_fullscreen: bool,
    /// Whether critical notifications bypass Do Not Disturb.
    #[serde(default = "default_true", alias = "critical_bypasses_dnd")]
    pub critical_bypasses_dnd: bool,
    /// Whether Notification Center groups history entries by application.
    #[serde(default = "default_true", alias = "group_by_app")]
    pub group_by_app: bool,
    /// Whether alert chimes are enabled for visible toasts.
    #[serde(default, alias = "sound_enabled")]
    pub sound_enabled: bool,
    /// Maximum number of persistent Notification Center history records (`20..=500`).
    #[serde(default = "default_notif_history_limit", alias = "history_limit")]
    pub history_limit: usize,
    /// Whether non-transient history is persisted across restarts.
    #[serde(default = "default_true", alias = "persist_history")]
    pub persist_history: bool,
    /// Configured list of muted app names / globs.
    #[serde(default, alias = "muted_apps")]
    pub muted_apps: Vec<String>,
    /// Ordered matching rules evaluated top-to-bottom.
    #[serde(default)]
    pub rules: Vec<NotificationRule>,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            anchor: NotificationAnchor::TopRight,
            width: DEFAULT_NOTIFICATION_WIDTH,
            max_visible: DEFAULT_NOTIFICATION_MAX_VISIBLE,
            default_timeout_ms: DEFAULT_NOTIFICATION_TIMEOUT_MS,
            low_timeout_ms: DEFAULT_NOTIFICATION_LOW_TIMEOUT_MS,
            critical_timeout_ms: DEFAULT_NOTIFICATION_CRITICAL_TIMEOUT_MS,
            pause_on_hover: true,
            quiet_on_fullscreen: true,
            critical_bypasses_dnd: true,
            group_by_app: true,
            sound_enabled: false,
            history_limit: DEFAULT_NOTIFICATION_HISTORY_LIMIT,
            persist_history: true,
            muted_apps: Vec::new(),
            rules: Vec::new(),
        }
    }
}

impl NotificationsConfig {
    /// Returns a copy with all numeric knobs clamped to their approved safe bounds.
    #[must_use]
    pub fn clamped(&self) -> Self {
        let mut out = self.clone();
        out.width = out
            .width
            .clamp(MIN_NOTIFICATION_WIDTH, MAX_NOTIFICATION_WIDTH);
        out.max_visible = out
            .max_visible
            .clamp(MIN_NOTIFICATION_MAX_VISIBLE, MAX_NOTIFICATION_MAX_VISIBLE);
        out.default_timeout_ms = out
            .default_timeout_ms
            .clamp(MIN_NOTIFICATION_TIMEOUT_MS, MAX_NOTIFICATION_TIMEOUT_MS);
        out.low_timeout_ms = out
            .low_timeout_ms
            .clamp(MIN_NOTIFICATION_TIMEOUT_MS, MAX_NOTIFICATION_TIMEOUT_MS);
        out.critical_timeout_ms = if out.critical_timeout_ms == 0 {
            0
        } else {
            out.critical_timeout_ms
                .clamp(MIN_NOTIFICATION_TIMEOUT_MS, MAX_NOTIFICATION_TIMEOUT_MS)
        };
        out.history_limit = out.history_limit.clamp(
            MIN_NOTIFICATION_HISTORY_LIMIT,
            MAX_NOTIFICATION_HISTORY_LIMIT,
        );
        out
    }
}

/// Resolves the best matching compositor window ID for a notification invoke target using
/// Kylver's native [`WindowSummary`] list (matching `desktop_entry` then `app_name` against
/// `app_id`, including reverse-DNS last-segment matching).
#[must_use]
pub fn match_notification_window_id(
    windows: &[WindowSummary],
    desktop_entry: Option<&str>,
    app_name: &str,
) -> Option<u64> {
    if windows.is_empty() {
        return None;
    }

    if let Some(raw_entry) = desktop_entry {
        let trimmed = raw_entry.trim();
        let stripped = trimmed
            .strip_suffix(".desktop")
            .unwrap_or(trimmed)
            .trim()
            .to_ascii_lowercase();
        if !stripped.is_empty() {
            if let Some(found) = find_window_by_app_id(windows, &stripped) {
                return Some(found.id);
            }
            if let Some(last_seg) = stripped.rsplit('.').next()
                && last_seg != stripped
                && !last_seg.is_empty()
                && let Some(found) = find_window_by_app_id(windows, last_seg)
            {
                return Some(found.id);
            }
        }
    }

    let app_lower = app_name.trim().to_ascii_lowercase();
    if !app_lower.is_empty() {
        if let Some(found) = find_window_by_app_id(windows, &app_lower) {
            return Some(found.id);
        }
        let hyphenated = app_lower.replace(' ', "-");
        if hyphenated != app_lower
            && let Some(found) = find_window_by_app_id(windows, &hyphenated)
        {
            return Some(found.id);
        }
    }

    None
}

fn find_window_by_app_id<'a>(
    windows: &'a [WindowSummary],
    needle_lower: &str,
) -> Option<&'a WindowSummary> {
    windows
        .iter()
        .find(|w| !w.stashed && w.app_id.eq_ignore_ascii_case(needle_lower))
        .or_else(|| {
            windows.iter().find(|w| {
                !w.stashed
                    && w.app_id
                        .rsplit('.')
                        .next()
                        .is_some_and(|seg| seg.eq_ignore_ascii_case(needle_lower))
            })
        })
}

type Subscriber = Arc<dyn Fn(&NotificationSnapshot) + Send + Sync>;

struct NotificationServiceInner {
    store: Mutex<NotificationStore>,
    resolver: NotificationImageResolver,
    sound: SoundPlayer,
    subscribers: Mutex<Vec<Subscriber>>,
    connection: Mutex<Option<Connection>>,
    rt_handle: Mutex<Option<tokio::runtime::Handle>>,
    timer_wakeup: Notify,
    persist_wakeup: Notify,
}

impl NotificationServiceInner {
    fn emit_snapshot(&self, snap: &NotificationSnapshot) {
        let listeners: Vec<Subscriber> = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for cb in listeners {
            cb(snap);
        }
    }

    fn current_connection(&self) -> Option<Connection> {
        self.connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn spawn_emit_closed(&self, ids: Vec<u32>, reason: NotificationCloseReason) {
        if ids.is_empty() {
            return;
        }
        let Some(conn) = self.current_connection() else {
            return;
        };
        let Some(rt) = self
            .rt_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        else {
            return;
        };
        rt.spawn(async move {
            for id in ids {
                dbus::emit_notification_closed(&conn, id, reason).await;
            }
        });
    }

    fn spawn_emit_action(
        &self,
        id: u32,
        action_key: String,
        activation_token: Option<String>,
        dismissed_toast: bool,
    ) {
        let Some(conn) = self.current_connection() else {
            return;
        };
        let Some(rt) = self
            .rt_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        else {
            return;
        };
        rt.spawn(async move {
            dbus::emit_action_invoked(&conn, id, &action_key, activation_token.as_deref()).await;
            if dismissed_toast {
                dbus::emit_notification_closed(&conn, id, NotificationCloseReason::DismissedByUser)
                    .await;
            }
        });
    }
}

/// Reactive in-process Freedesktop `org.freedesktop.Notifications` service.
#[derive(Clone)]
pub struct NotificationService {
    inner: Arc<NotificationServiceInner>,
}

impl NotificationService {
    /// Creates a live-configured [`NotificationService`] using default Kylver XDG state paths,
    /// live XDG icon lookup, and the system alert chime helper. Does **not** touch session D-Bus
    /// until [`Self::start`] is called.
    #[must_use]
    pub fn new(config: NotificationsConfig) -> Self {
        Self::from_parts(
            config,
            NotificationPaths::default_live(),
            NotificationImageResolver::new(),
            SoundPlayer::system(),
        )
    }

    /// Creates a completely in-memory offline [`NotificationService`] that never reads or writes
    /// the host filesystem, D-Bus, or external sound helpers.
    #[must_use]
    pub fn in_memory(config: NotificationsConfig) -> Self {
        let resolver = NotificationImageResolver::with_roots_and_cache(
            Vec::new(),
            Some(Vec::new()),
            PathBuf::new(),
        );
        Self::from_parts(
            config,
            NotificationPaths::in_memory(),
            resolver,
            SoundPlayer::disabled(),
        )
    }

    /// Creates an isolated offline [`NotificationService`] pinned to `state_dir` that never
    /// touches live session D-Bus, host state files, or external sound helpers.
    #[must_use]
    pub fn offline(config: NotificationsConfig, state_dir: impl Into<PathBuf>) -> Self {
        let root = state_dir.into();
        let paths = NotificationPaths::from_dir(&root);
        let resolver = NotificationImageResolver::with_roots_and_cache(
            Vec::new(),
            Some(Vec::new()),
            root.join("ephemeral-images"),
        );
        Self::from_parts(config, paths, resolver, SoundPlayer::disabled())
    }

    /// Creates an offline [`NotificationService`] with explicit paths, icon resolver, and sound
    /// player (for deterministic unit tests).
    #[must_use]
    pub fn offline_with_deps(
        config: NotificationsConfig,
        paths: NotificationPaths,
        resolver: NotificationImageResolver,
        sound: SoundPlayer,
    ) -> Self {
        Self::from_parts(config, paths, resolver, sound)
    }

    fn from_parts(
        config: NotificationsConfig,
        paths: NotificationPaths,
        resolver: NotificationImageResolver,
        sound: SoundPlayer,
    ) -> Self {
        let store = NotificationStore::new(config, paths);
        Self {
            inner: Arc::new(NotificationServiceInner {
                store: Mutex::new(store),
                resolver,
                sound,
                subscribers: Mutex::new(Vec::new()),
                connection: Mutex::new(None),
                rt_handle: Mutex::new(None),
                timer_wakeup: Notify::new(),
                persist_wakeup: Notify::new(),
            }),
        }
    }

    /// Returns a cloned snapshot of current notification state, active toasts, and history.
    #[must_use]
    pub fn snapshot(&self) -> NotificationSnapshot {
        self.inner
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot()
    }

    /// Registers a reactive listener invoked whenever notification state changes.
    pub fn subscribe(&self, callback: impl Fn(&NotificationSnapshot) + Send + Sync + 'static) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::new(callback));
    }

    pub(crate) fn set_connection(&self, conn: Option<Connection>) {
        *self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = conn;
    }

    pub(crate) fn set_dbus_ownership(&self, owned: bool, owner_name: Option<String>) {
        let next = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store
                .set_dbus_ownership(owned, owner_name)
                .then(|| store.snapshot())
        };
        if let Some(snap) = next {
            self.inner.emit_snapshot(&snap);
        }
    }

    /// Starts the session D-Bus `org.freedesktop.Notifications` host, the event-driven expiry
    /// scheduler, and the debounced atomic persistence worker on `rt`.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        self.start_inner(rt, running, None)
    }

    /// Starts the notification daemon on an explicit `zbus::Connection` (for isolated bus tests).
    pub fn start_on_connection(
        &self,
        conn: Connection,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        self.start_inner(rt, running, Some(conn))
    }

    fn start_inner(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        explicit_conn: Option<Connection>,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        *self
            .inner
            .rt_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(rt.clone());

        let mut handles = Vec::with_capacity(3);

        {
            let svc = self.clone();
            let run = Arc::clone(&running);
            handles.push(rt.spawn(async move {
                dbus::run_dbus_server(svc, run, explicit_conn).await;
            }));
        }

        {
            let svc = self.clone();
            let run = Arc::clone(&running);
            handles.push(rt.spawn(async move {
                while run.load(Ordering::Acquire) {
                    let next_deadline = svc.next_expiry_deadline();
                    match next_deadline {
                        None => {
                            svc.inner.timer_wakeup.notified().await;
                        }
                        Some(deadline) => {
                            tokio::select! {
                                () = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {
                                    let _ = svc.expire_due_at(Instant::now());
                                }
                                () = svc.inner.timer_wakeup.notified() => {}
                            }
                        }
                    }
                }
            }));
        }

        {
            let svc = self.clone();
            let run = Arc::clone(&running);
            handles.push(rt.spawn(async move {
                while run.load(Ordering::Acquire) {
                    svc.inner.persist_wakeup.notified().await;
                    if !run.load(Ordering::Acquire) {
                        break;
                    }
                    tokio::time::sleep(PERSIST_DEBOUNCE).await;
                    if let Err(err) = svc.flush_persistence_async().await {
                        tracing::warn!(
                            error = %err,
                            "failed to persist notification state/history"
                        );
                    }
                }
            }));
        }

        handles
    }

    /// Stops background waiters and flushes any dirty state/history atomically to disk.
    pub fn stop(&self) {
        self.inner.timer_wakeup.notify_waiters();
        self.inner.persist_wakeup.notify_waiters();
        self.set_connection(None);
        if let Err(err) = self.flush_persistence() {
            tracing::debug!(error = %err, "failed to flush notification persistence on stop");
        }
    }

    /// Ingests an incoming notification at the current monotonic instant.
    pub fn ingest(&self, incoming: IncomingNotification) -> NotifyOutcome {
        self.ingest_at(incoming, Instant::now())
    }

    /// Ingests an incoming notification using an explicit monotonic timestamp `now`.
    pub fn ingest_at(&self, incoming: IncomingNotification, now: Instant) -> NotifyOutcome {
        let (outcome, snap, sound_enabled, dirty) = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let outcome = store.ingest(incoming, &self.inner.resolver, now);
            let snap = (!outcome.ignored).then(|| store.snapshot());
            let sound_enabled = snap.as_ref().is_some_and(|s| s.config.sound_enabled);
            let dirty = store.has_pending_persistence();
            (outcome, snap, sound_enabled, dirty)
        };

        if outcome.should_play_sound {
            self.inner.sound.maybe_play(
                sound_enabled,
                false,
                outcome.sound_name.as_deref(),
                outcome.sound_file.as_deref(),
                now,
            );
        }

        if let Some(s) = snap {
            self.inner.timer_wakeup.notify_one();
            if dirty {
                self.inner.persist_wakeup.notify_one();
            }
            self.inner.emit_snapshot(&s);
        }
        outcome
    }

    /// Handles `org.freedesktop.Notifications.CloseNotification(id)`.
    pub fn close_by_call(&self, id: u32) -> bool {
        let next = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.remove_active(id).then(|| store.snapshot())
        };
        if let Some(snap) = next {
            self.inner.timer_wakeup.notify_one();
            self.inner.emit_snapshot(&snap);
            true
        } else {
            false
        }
    }

    /// Dismisses a single active toast by `id` (emitting `NotificationClosed(DismissedByUser)`).
    pub fn dismiss(&self, id: u32) -> bool {
        let next = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.remove_active(id).then(|| store.snapshot())
        };
        if let Some(snap) = next {
            self.inner.timer_wakeup.notify_one();
            self.inner
                .spawn_emit_closed(vec![id], NotificationCloseReason::DismissedByUser);
            self.inner.emit_snapshot(&snap);
            true
        } else {
            false
        }
    }

    /// Dismisses the newest active toast and returns its ID if one existed.
    pub fn dismiss_newest(&self) -> Option<u32> {
        let (id, snap) = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let id = store.dismiss_newest()?;
            (id, store.snapshot())
        };
        self.inner.timer_wakeup.notify_one();
        self.inner
            .spawn_emit_closed(vec![id], NotificationCloseReason::DismissedByUser);
        self.inner.emit_snapshot(&snap);
        Some(id)
    }

    /// Dismisses every active toast whose summary matches `query` (case-insensitive substring).
    pub fn dismiss_by_summary(&self, query: &str) -> Vec<u32> {
        let (ids, snap) = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let ids = store.dismiss_by_summary(query);
            let snap = (!ids.is_empty()).then(|| store.snapshot());
            (ids, snap)
        };
        if let Some(s) = snap {
            self.inner.timer_wakeup.notify_one();
            self.inner
                .spawn_emit_closed(ids.clone(), NotificationCloseReason::DismissedByUser);
            self.inner.emit_snapshot(&s);
        }
        ids
    }

    /// Dismisses all active toasts and returns their IDs.
    pub fn dismiss_all(&self) -> Vec<u32> {
        let (ids, snap) = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let ids = store.dismiss_all();
            let snap = (!ids.is_empty()).then(|| store.snapshot());
            (ids, snap)
        };
        if let Some(s) = snap {
            self.inner.timer_wakeup.notify_one();
            self.inner
                .spawn_emit_closed(ids.clone(), NotificationCloseReason::DismissedByUser);
            self.inner.emit_snapshot(&s);
        }
        ids
    }

    /// Invokes the default action for `id` (or the newest active toast if `None`).
    pub fn invoke(&self, id: Option<u32>, activation_token: Option<&str>) -> Option<InvokeTarget> {
        let (target, snap) = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let target = store.invoke(id)?;
            let snap = target.dismissed_toast.then(|| store.snapshot());
            (target, snap)
        };
        self.dispatch_invoke_signals(&target, activation_token);
        if let Some(s) = snap {
            self.inner.timer_wakeup.notify_one();
            self.inner.emit_snapshot(&s);
        }
        Some(target)
    }

    /// Invokes a named action key or 0-based action index for notification `id`.
    pub fn invoke_action(
        &self,
        id: u32,
        key_or_index: &str,
        activation_token: Option<&str>,
    ) -> Option<InvokeTarget> {
        let (target, snap) = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let target = store.invoke_action(id, key_or_index)?;
            let snap = target.dismissed_toast.then(|| store.snapshot());
            (target, snap)
        };
        self.dispatch_invoke_signals(&target, activation_token);
        if let Some(s) = snap {
            self.inner.timer_wakeup.notify_one();
            self.inner.emit_snapshot(&s);
        }
        Some(target)
    }

    fn dispatch_invoke_signals(&self, target: &InvokeTarget, activation_token: Option<&str>) {
        if let Some(ref key) = target.dbus_action_key {
            self.inner.spawn_emit_action(
                target.id,
                key.clone(),
                activation_token.map(str::to_owned),
                target.dismissed_toast,
            );
        } else if target.dismissed_toast {
            self.inner
                .spawn_emit_closed(vec![target.id], NotificationCloseReason::DismissedByUser);
        }
    }

    /// Pauses active expiry countdowns (when `config.pause_on_hover` is enabled).
    pub fn pause_timers(&self) {
        self.pause_timers_at(Instant::now());
    }

    /// Pauses active expiry countdowns at an explicit monotonic instant `now`.
    pub fn pause_timers_at(&self, now: Instant) {
        let snap = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.pause_timers(now).then(|| store.snapshot())
        };
        if let Some(s) = snap {
            self.inner.timer_wakeup.notify_one();
            self.inner.emit_snapshot(&s);
        }
    }

    /// Resumes paused expiry countdowns.
    pub fn resume_timers(&self) {
        self.resume_timers_at(Instant::now());
    }

    /// Resumes paused expiry countdowns at an explicit monotonic instant `now`.
    pub fn resume_timers_at(&self, now: Instant) {
        let snap = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.resume_timers(now).then(|| store.snapshot())
        };
        if let Some(s) = snap {
            self.inner.timer_wakeup.notify_one();
            self.inner.emit_snapshot(&s);
        }
    }

    /// Returns the earliest expiry deadline across live toasts (`None` when idle or paused).
    #[must_use]
    pub fn next_expiry_deadline(&self) -> Option<Instant> {
        self.inner
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .next_expiry_deadline()
    }

    /// Expires all active toasts whose deadline is `<= now`, emitting `NotificationClosed(Expired)`.
    pub fn expire_due_at(&self, now: Instant) -> Vec<u32> {
        let (expired, snap) = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let expired = store.expire_due(now);
            let snap = (!expired.is_empty()).then(|| store.snapshot());
            (expired, snap)
        };
        if let Some(s) = snap {
            self.inner
                .spawn_emit_closed(expired.clone(), NotificationCloseReason::Expired);
            self.inner.emit_snapshot(&s);
        }
        expired
    }

    /// Clears Notification Center history and resets `unread_count` to `0`.
    pub fn clear_history(&self) {
        let snap = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.clear_history().then(|| store.snapshot())
        };
        if let Some(s) = snap {
            self.inner.persist_wakeup.notify_one();
            self.inner.emit_snapshot(&s);
        }
    }

    /// Removes a single history entry by `id`.
    pub fn remove_history(&self, id: u32) -> bool {
        let snap = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.remove_history(id).then(|| store.snapshot())
        };
        if let Some(s) = snap {
            self.inner.persist_wakeup.notify_one();
            self.inner.emit_snapshot(&s);
            true
        } else {
            false
        }
    }

    /// Marks all history items read and resets `unread_count` to `0`.
    pub fn mark_all_read(&self) {
        let snap = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.mark_all_read().then(|| store.snapshot())
        };
        if let Some(s) = snap {
            self.inner.persist_wakeup.notify_one();
            self.inner.emit_snapshot(&s);
        }
    }

    /// Sets Do Not Disturb mode, persists state atomically, and notifies subscribers.
    pub fn set_dnd(&self, enabled: bool) -> bool {
        let (dnd, snap, dirty) = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev = store.is_dnd();
            let next = store.set_dnd(enabled);
            let dirty = store.has_pending_persistence();
            let snap = (prev != next).then(|| store.snapshot());
            (next, snap, dirty)
        };
        if let Some(s) = snap {
            if dirty {
                let _ = self.flush_persistence();
            }
            self.inner.emit_snapshot(&s);
        }
        dnd
    }

    /// Toggles Do Not Disturb mode and returns the new value.
    pub fn toggle_dnd(&self) -> bool {
        let next_want = !self.is_dnd();
        self.set_dnd(next_want)
    }

    /// Returns whether Do Not Disturb is currently enabled.
    #[must_use]
    pub fn is_dnd(&self) -> bool {
        self.inner
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_dnd()
    }

    /// Mutes or unmutes notifications from `app_name` at runtime.
    pub fn set_app_muted(&self, app_name: &str, muted: bool) -> bool {
        let snap = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store
                .set_app_muted(app_name, muted)
                .then(|| store.snapshot())
        };
        if let Some(s) = snap {
            self.inner.emit_snapshot(&s);
            true
        } else {
            false
        }
    }

    /// Updates fullscreen quiet state from the compositor's focused window state.
    pub fn set_fullscreen_active(&self, active: bool) {
        let snap = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store
                .set_fullscreen_active(active)
                .then(|| store.snapshot())
        };
        if let Some(s) = snap {
            self.inner.emit_snapshot(&s);
        }
    }

    /// Applies updated [`NotificationsConfig`].
    pub fn update_config(&self, config: NotificationsConfig) {
        self.update_config_at(config, Instant::now());
    }

    /// Applies updated [`NotificationsConfig`] at an explicit monotonic instant `now`.
    pub fn update_config_at(&self, config: NotificationsConfig, now: Instant) {
        let (snap, dirty) = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed = store.update_config_at(config, now);
            let dirty = store.has_pending_persistence();
            (changed.then(|| store.snapshot()), dirty)
        };
        if let Some(s) = snap {
            self.inner.timer_wakeup.notify_one();
            if dirty {
                self.inner.persist_wakeup.notify_one();
            }
            self.inner.emit_snapshot(&s);
        }
    }

    /// Invalidates the bounded XDG icon lookup cache (call on theme reload).
    pub fn invalidate_icon_cache(&self) {
        self.inner.resolver.invalidate_icon_cache();
    }

    /// Injects a sample test notification into the service (works both online and offline).
    pub fn send_test(&self) -> u32 {
        let outcome = self.ingest(IncomingNotification {
            app_name: "Kylver".to_owned(),
            app_icon: "preferences-desktop-notification-bell".to_owned(),
            summary: "Kylver Notification Test".to_owned(),
            body: "Native <b>Kylver</b> notifications are active.".to_owned(),
            actions: vec!["default".to_owned(), "Open".to_owned()],
            expire_timeout: -1,
            urgency: NotificationUrgency::Normal,
            desktop_entry: Some("kylver".to_owned()),
            ..IncomingNotification::default()
        });
        outcome.id
    }

    /// Serializes dirty state/history under the store lock and writes atomically (`0600`).
    ///
    /// # Errors
    /// Returns [`ServiceError`] on serialization or I/O failure.
    pub fn flush_persistence(&self) -> Result<(), ServiceError> {
        let batch = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.take_dirty_persistence()?
        };
        if batch.is_empty() {
            return Ok(());
        }
        let (had_state, had_history) = batch.dirty_flags();
        if let Err(err) = batch.write_atomic() {
            self.inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .restore_dirty_persistence(had_state, had_history);
            return Err(err);
        }
        Ok(())
    }

    /// Async counterpart to [`Self::flush_persistence`] that offloads atomic disk writes to
    /// Tokio's blocking pool.
    ///
    /// # Errors
    /// Returns [`ServiceError`] on serialization or I/O failure.
    pub async fn flush_persistence_async(&self) -> Result<(), ServiceError> {
        let batch = {
            let mut store = self
                .inner
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.take_dirty_persistence()?
        };
        if batch.is_empty() {
            return Ok(());
        }
        let (had_state, had_history) = batch.dirty_flags();
        let write_result = tokio::task::spawn_blocking(move || batch.write_atomic()).await;
        match write_result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => {
                self.inner
                    .store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .restore_dirty_persistence(had_state, had_history);
                Err(err)
            }
            Err(join_err) => {
                self.inner
                    .store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .restore_dirty_persistence(had_state, had_history);
                Err(ServiceError::Io(std::io::Error::other(format!(
                    "persistence blocking task failed: {join_err}"
                ))))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dnd_silences_normal_toasts_but_allows_critical_and_persists_history() {
        let dir = tempfile::tempdir().expect("tempdir");
        let svc = NotificationService::offline(NotificationsConfig::default(), dir.path());

        assert!(svc.set_dnd(true));
        let normal = svc.ingest(IncomingNotification {
            app_name: "Mail".to_owned(),
            summary: "New message".to_owned(),
            body: "Hello from <b>Kylver</b>!".to_owned(),
            expire_timeout: -1,
            urgency: NotificationUrgency::Normal,
            ..IncomingNotification::default()
        });
        assert!(!normal.ignored);
        assert!(!normal.shown_toast, "DND must suppress normal toast");
        assert_eq!(svc.snapshot().active_toasts.len(), 0);
        assert_eq!(svc.snapshot().history.len(), 1);
        assert_eq!(svc.snapshot().unread_count, 1);
        assert!(svc.snapshot().history[0].silenced);

        let critical = svc.ingest(IncomingNotification {
            app_name: "Battery".to_owned(),
            summary: "Battery Critical".to_owned(),
            body: "Plug in charger".to_owned(),
            expire_timeout: -1,
            urgency: NotificationUrgency::Critical,
            ..IncomingNotification::default()
        });
        assert!(critical.shown_toast, "critical bypasses DND by default");
        assert_eq!(svc.snapshot().active_toasts.len(), 1);
        assert_eq!(svc.snapshot().history.len(), 2);

        // Flush and reload from disk: DND and history persist cleanly.
        svc.flush_persistence().expect("flush");
        let reloaded = NotificationService::offline(NotificationsConfig::default(), dir.path());
        assert!(reloaded.is_dnd());
        assert_eq!(reloaded.snapshot().history.len(), 2);
        assert_eq!(reloaded.snapshot().unread_count, 2);
    }

    #[test]
    fn rules_mute_ignore_sync_tag_replacement_and_hover_pause_expiry() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = NotificationsConfig::default();
        cfg.rules.push(NotificationRule {
            app_name: Some("noisy-*".to_owned()),
            ignore: true,
            ..NotificationRule::default()
        });
        cfg.rules.push(NotificationRule {
            app_name: Some("Pager".to_owned()),
            bypass_dnd: true,
            timeout_ms: Some(3_000),
            ..NotificationRule::default()
        });

        let svc = NotificationService::offline(cfg, dir.path());
        svc.set_dnd(true);

        let dropped = svc.ingest(IncomingNotification {
            app_name: "Noisy-Daemon".to_owned(),
            summary: "spam".to_owned(),
            ..IncomingNotification::default()
        });
        assert!(dropped.ignored);
        assert!(svc.snapshot().history.is_empty());

        let t0 = Instant::now();
        let first = svc.ingest_at(
            IncomingNotification {
                app_name: "Pager".to_owned(),
                summary: "Volume 40%".to_owned(),
                sync_tag: Some("volume".to_owned()),
                expire_timeout: -1,
                transient: true,
                ..IncomingNotification::default()
            },
            t0,
        );
        assert!(first.shown_toast);
        assert_eq!(svc.snapshot().history.len(), 0, "transient skips history");

        // Second notification with identical sync_tag replaces in place.
        let second = svc.ingest_at(
            IncomingNotification {
                app_name: "Pager".to_owned(),
                summary: "Volume 60%".to_owned(),
                sync_tag: Some("volume".to_owned()),
                expire_timeout: -1,
                transient: true,
                ..IncomingNotification::default()
            },
            t0 + Duration::from_millis(500),
        );
        assert_eq!(second.id, first.id);
        assert_eq!(svc.snapshot().active_toasts.len(), 1);
        assert_eq!(svc.snapshot().active_toasts[0].summary(), "Volume 60%");

        // Pause at t0 + 1.5s, verify expiry does not fire while paused, then resume and expire.
        svc.pause_timers_at(t0 + Duration::from_millis(1_500));
        assert!(svc.next_expiry_deadline().is_none());
        assert!(svc.expire_due_at(t0 + Duration::from_secs(60)).is_empty());

        svc.resume_timers_at(t0 + Duration::from_secs(60));
        assert!(svc.next_expiry_deadline().is_some());
        let expired = svc.expire_due_at(t0 + Duration::from_secs(65));
        assert_eq!(expired, vec![first.id]);
        assert!(svc.snapshot().active_toasts.is_empty());
    }

    #[test]
    fn markup_parser_sanitizes_urls_and_lifts_browser_origin() {
        let parsed = parse_body(
            "<a href=\"https://github.com/kylver/kylver-de\">github.com</a>\nBuild <b>passed</b> at https://example.com/ok.",
            "Firefox",
            Some("org.mozilla.firefox.desktop"),
        );
        assert_eq!(parsed.source_origin.as_deref(), Some("github.com"));
        assert!(parsed.spans.iter().any(|s| s.bold && s.text == "passed"));
        assert!(
            parsed
                .spans
                .iter()
                .any(|s| s.link.as_deref() == Some("https://example.com/ok"))
        );

        // Dangerous URLs rejected.
        assert!(validate_url("javascript:alert(1)").is_none());
        assert!(validate_url("https://user:pass@evil.example/").is_none());
        assert!(validate_url("http://0x7f000001/").is_none());
        assert!(validate_url("https://example.com/../../etc/passwd").is_none());
    }

    #[test]
    fn image_data_validator_enforces_bounds_and_downsamples() {
        // Oversized dimensions rejected before allocation.
        let bad = RawImageData {
            width: 4096,
            height: 4096,
            rowstride: 4096 * 4,
            has_alpha: true,
            bits_per_sample: 8,
            channels: 4,
            data: Vec::new(),
        };
        assert!(validate_and_downsample_image_data(&bad).is_none());

        // Valid 256x128 RGB buffer downsamples to 128x64 RGBA8888.
        let raw = RawImageData {
            width: 256,
            height: 128,
            rowstride: 256 * 3,
            has_alpha: false,
            bits_per_sample: 8,
            channels: 3,
            data: vec![120u8; 256 * 128 * 3],
        };
        let thumb = validate_and_downsample_image_data(&raw).expect("downsampled");
        assert_eq!(thumb.width, 128);
        assert_eq!(thumb.height, 64);
        assert_eq!(thumb.rgba.len(), 128 * 64 * 4);
        assert_eq!(&thumb.rgba[0..4], &[120, 120, 120, 255]);
    }

    #[test]
    fn matches_notification_windows_by_desktop_entry_and_app_name() {
        let windows = vec![WindowSummary {
            id: 77,
            app_id: "firefox".to_owned(),
            title: "Docs".to_owned(),
            workspace_id: 1,
            focused: false,
            floating: false,
            fullscreen: false,
            maximized: false,
            urgent: false,
            geometry: [0, 0, 800, 600],
            ..WindowSummary::default()
        }];
        assert_eq!(
            match_notification_window_id(&windows, Some("org.mozilla.firefox.desktop"), "Browser"),
            Some(77)
        );
        assert_eq!(
            match_notification_window_id(&windows, None, "Firefox"),
            Some(77)
        );
        assert_eq!(match_notification_window_id(&windows, None, "Slack"), None);
    }

    #[test]
    fn replacing_unread_non_transient_with_transient_removes_history_and_marks_dirty() {
        let dir = tempfile::tempdir().expect("tempdir");
        let resolver = NotificationImageResolver::with_roots_and_cache(
            Vec::new(),
            Some(Vec::new()),
            dir.path().join("ephemeral-images"),
        );
        let mut store = NotificationStore::new(
            NotificationsConfig::default(),
            NotificationPaths::from_dir(dir.path()),
        );
        let now = Instant::now();

        let first = store.ingest(
            IncomingNotification {
                app_name: "Downloader".to_owned(),
                summary: "Starting download".to_owned(),
                body: "file.iso".to_owned(),
                expire_timeout: -1,
                transient: false,
                ..IncomingNotification::default()
            },
            &resolver,
            now,
        );
        assert_eq!(store.snapshot().active_toasts.len(), 1);
        assert_eq!(store.snapshot().history.len(), 1);
        assert_eq!(store.snapshot().unread_count, 1);
        assert!(store.has_pending_persistence());

        store.flush_persistence().expect("flush initial history");
        assert!(!store.has_pending_persistence());

        // Replace the unread non-transient notification via `replaces_id` with `transient = true`.
        let replaced = store.ingest(
            IncomingNotification {
                app_name: "Downloader".to_owned(),
                replaces_id: first.id,
                summary: "Downloading 50%".to_owned(),
                body: "file.iso".to_owned(),
                expire_timeout: -1,
                transient: true,
                ..IncomingNotification::default()
            },
            &resolver,
            now + Duration::from_millis(250),
        );
        assert_eq!(replaced.id, first.id);

        let snap = store.snapshot();
        assert_eq!(snap.active_toasts.len(), 1);
        assert_eq!(snap.active_toasts[0].id(), first.id);
        assert_eq!(snap.active_toasts[0].summary(), "Downloading 50%");
        assert!(snap.active_toasts[0].record.overlay.transient);
        assert!(
            snap.history.is_empty(),
            "stale non-transient history entry must be removed"
        );
        assert_eq!(snap.unread_count, 0);
        assert!(
            store.has_pending_persistence(),
            "removing stale history record must mark history_dirty"
        );

        // Persisting and reloading from disk must not resurrect the stale record.
        store.flush_persistence().expect("flush updated history");
        assert!(!store.has_pending_persistence());
        let reloaded = NotificationStore::new(
            NotificationsConfig::default(),
            NotificationPaths::from_dir(dir.path()),
        );
        assert!(reloaded.snapshot().history.is_empty());
        assert_eq!(reloaded.snapshot().unread_count, 0);

        // Brand-new transient notification must not spuriously mark history_dirty.
        let _ = store.ingest(
            IncomingNotification {
                app_name: "OSD".to_owned(),
                summary: "Brightness 80%".to_owned(),
                expire_timeout: -1,
                transient: true,
                ..IncomingNotification::default()
            },
            &resolver,
            now + Duration::from_millis(500),
        );
        assert!(!store.has_pending_persistence());
    }

    #[test]
    fn replacing_read_non_transient_with_transient_preserves_other_unread_and_persists() {
        let dir = tempfile::tempdir().expect("tempdir");
        let resolver = NotificationImageResolver::with_roots_and_cache(
            Vec::new(),
            Some(Vec::new()),
            dir.path().join("ephemeral-images"),
        );
        let mut store = NotificationStore::new(
            NotificationsConfig::default(),
            NotificationPaths::from_dir(dir.path()),
        );
        let now = Instant::now();

        let first = store.ingest(
            IncomingNotification {
                app_name: "SyncApp".to_owned(),
                summary: "Sync queued".to_owned(),
                sync_tag: Some("sync-job".to_owned()),
                expire_timeout: -1,
                transient: false,
                ..IncomingNotification::default()
            },
            &resolver,
            now,
        );
        assert!(store.mark_all_read());
        assert_eq!(store.snapshot().unread_count, 0);

        let other = store.ingest(
            IncomingNotification {
                app_name: "Mail".to_owned(),
                summary: "Unread message".to_owned(),
                expire_timeout: -1,
                transient: false,
                ..IncomingNotification::default()
            },
            &resolver,
            now + Duration::from_millis(100),
        );
        assert_eq!(store.snapshot().history.len(), 2);
        assert_eq!(store.snapshot().unread_count, 1);

        store.flush_persistence().expect("flush initial history");
        assert!(!store.has_pending_persistence());

        // Replace the already-read notification via `sync_tag` with `transient = true`.
        let replaced = store.ingest(
            IncomingNotification {
                app_name: "SyncApp".to_owned(),
                summary: "Syncing live".to_owned(),
                sync_tag: Some("sync-job".to_owned()),
                expire_timeout: -1,
                transient: true,
                ..IncomingNotification::default()
            },
            &resolver,
            now + Duration::from_millis(200),
        );
        assert_eq!(replaced.id, first.id);

        let snap = store.snapshot();
        assert_eq!(snap.history.len(), 1);
        assert_eq!(snap.history[0].id, other.id);
        assert_eq!(
            snap.unread_count, 1,
            "removing an already-read entry must not decrement unread_count"
        );
        assert!(
            store.has_pending_persistence(),
            "removing stale read history entry must mark history_dirty"
        );

        store.flush_persistence().expect("flush updated history");
        let reloaded = NotificationStore::new(
            NotificationsConfig::default(),
            NotificationPaths::from_dir(dir.path()),
        );
        let reloaded_snap = reloaded.snapshot();
        assert_eq!(reloaded_snap.history.len(), 1);
        assert_eq!(reloaded_snap.history[0].id, other.id);
        assert_eq!(reloaded_snap.unread_count, 1);
    }

    #[test]
    fn service_update_config_at_resumes_paused_timers_relative_to_virtual_now() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = NotificationsConfig {
            pause_on_hover: true,
            default_timeout_ms: 5_000,
            ..NotificationsConfig::default()
        };
        let svc = NotificationService::offline(cfg.clone(), dir.path());

        let t0 = Instant::now();
        let outcome = svc.ingest_at(
            IncomingNotification {
                app_name: "Mail".to_owned(),
                summary: "Virtual clock check".to_owned(),
                expire_timeout: 5_000,
                ..IncomingNotification::default()
            },
            t0,
        );
        assert!(outcome.shown_toast);

        svc.pause_timers_at(t0 + Duration::from_secs(2));
        assert!(svc.next_expiry_deadline().is_none());

        let t_resume = t0 + Duration::from_secs(60);
        cfg.pause_on_hover = false;
        svc.update_config_at(cfg, t_resume);

        let deadline = svc
            .next_expiry_deadline()
            .expect("disabling pause_on_hover should resume paused timers");
        assert!(deadline > t_resume);
        assert_eq!(deadline, t_resume + Duration::from_secs(3));
        assert!(svc.expire_due_at(t_resume).is_empty());
        assert_eq!(
            svc.expire_due_at(t_resume + Duration::from_secs(3)),
            vec![outcome.id]
        );
    }
}
