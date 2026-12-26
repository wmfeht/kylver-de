// SPDX-License-Identifier: MIT

//! Native in-process Freedesktop `org.freedesktop.Notifications` (spec v1.2) daemon,
//! safe markup parser, bounded image/icon resolver, rule engine, optional alert chime,
//! Notification Center history, Do Not Disturb, and toast deck.

mod config;
pub mod dbus;
pub mod images;
pub mod markup;
pub mod rules;
pub mod sound;
pub mod store;
mod toasts;
mod windows;
mod workers;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tokio::sync::Notify;
use zbus::Connection;

pub use config::*;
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
pub use rules::{
    RuleDecision, RuleMatchContext, SuppressionReason, evaluate_rules, glob_matches_ci,
    is_app_muted,
};

pub const TEST_NOTIFICATION_APP_NAME: &str = "Kylver";
pub const TEST_NOTIFICATION_DESKTOP_ENTRY: &str = "kylver";
pub const TEST_NOTIFICATION_SUMMARY: &str = "Kylver Notification Test";
pub const TEST_NOTIFICATION_BODY: &str = "Native <b>Kylver</b> notifications are active.";
pub const TEST_NOTIFICATION_BODY_PLAIN: &str = "Native Kylver notifications are active.";
pub const TEST_NOTIFICATION_ACTION_LABEL: &str = "Open";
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
pub use windows::match_notification_window_id;

pub const STASH_RESUME_RETRY_ACTION_PREFIX: &str = "stash-resume-retry:";
pub const STASH_RESUME_SYNC_TAG_PREFIX: &str = "stash-resume:";

#[must_use]
pub fn stash_resume_retry_action_key(window_id: u64) -> String {
    format!("{STASH_RESUME_RETRY_ACTION_PREFIX}{window_id}")
}

#[must_use]
pub fn parse_stash_resume_retry_action_key(key: Option<&str>) -> Option<u64> {
    let raw = key?.strip_prefix(STASH_RESUME_RETRY_ACTION_PREFIX)?;
    raw.parse::<u64>().ok().filter(|&id| id > 0)
}

#[must_use]
pub fn stash_resume_sync_tag(window_id: u64) -> String {
    format!("{STASH_RESUME_SYNC_TAG_PREFIX}{window_id}")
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

/// Reactive in-process Freedesktop `org.freedesktop.Notifications` service.
#[derive(Clone)]
pub struct NotificationService {
    inner: Arc<NotificationServiceInner>,
}

impl NotificationService {
    fn emit_snapshot(&self, snap: &NotificationSnapshot) {
        let listeners: Vec<Subscriber> = self
            .inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for cb in listeners {
            cb(snap);
        }
    }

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

    fn store(&self) -> std::sync::MutexGuard<'_, NotificationStore> {
        self.inner
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    // Snapshot under the lock, then release it before waking workers or calling subscribers.
    fn update_store(
        &self,
        change: impl FnOnce(&mut NotificationStore) -> bool,
        wake: Option<&Notify>,
    ) -> bool {
        let snap = {
            let mut store = self.store();
            if !change(&mut store) {
                return false;
            }
            store.snapshot()
        };
        if let Some(worker) = wake {
            worker.notify_one();
        }
        self.emit_snapshot(&snap);
        true
    }

    /// Returns a cloned snapshot of current notification state, active toasts, and history.
    #[must_use]
    pub fn snapshot(&self) -> NotificationSnapshot {
        self.store().snapshot()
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
        self.update_store(|store| store.set_dbus_ownership(owned, owner_name), None);
    }

    /// Ingests an incoming notification at the current monotonic instant.
    pub fn ingest(&self, incoming: IncomingNotification) -> NotifyOutcome {
        self.ingest_at(incoming, Instant::now())
    }

    /// Ingests an incoming notification using an explicit monotonic timestamp `now`.
    pub fn ingest_at(&self, incoming: IncomingNotification, now: Instant) -> NotifyOutcome {
        let (outcome, snap, sound_enabled, dirty) = {
            let mut store = self.store();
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
            self.emit_snapshot(&s);
        }
        outcome
    }

    /// Clears Notification Center history and resets `unread_count` to `0`.
    pub fn clear_history(&self) {
        self.update_store(
            NotificationStore::clear_history,
            Some(&self.inner.persist_wakeup),
        );
    }

    /// Removes a single history entry by `id`.
    pub fn remove_history(&self, id: u32) -> bool {
        self.update_store(
            |store| store.remove_history(id),
            Some(&self.inner.persist_wakeup),
        )
    }

    pub fn mark_read(&self, id: u32) -> bool {
        self.update_store(
            |store| store.mark_read(id),
            Some(&self.inner.persist_wakeup),
        )
    }

    pub fn mark_read_ids(&self, ids: &[u32]) -> usize {
        let mut marked = 0;
        self.update_store(
            |store| {
                marked = store.mark_read_ids(ids);
                marked > 0
            },
            Some(&self.inner.persist_wakeup),
        );
        marked
    }

    /// Marks all history items read and resets `unread_count` to `0`.
    pub fn mark_all_read(&self) {
        self.update_store(
            NotificationStore::mark_all_read,
            Some(&self.inner.persist_wakeup),
        );
    }

    /// Sets Do Not Disturb mode, persists state atomically, and notifies subscribers.
    pub fn set_dnd(&self, enabled: bool) -> bool {
        let (dnd, snap, dirty) = {
            let mut store = self.store();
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
            self.emit_snapshot(&s);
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
        self.store().is_dnd()
    }

    /// Mutes or unmutes notifications from `app_name` at runtime.
    pub fn set_app_muted(&self, app_name: &str, muted: bool) -> bool {
        self.update_policy(|store| store.apply_app_mute(app_name, muted))
    }

    /// Updates fullscreen quiet state from the compositor's focused window state.
    pub fn set_fullscreen_active(&self, active: bool) {
        self.update_store(|store| store.set_fullscreen_active(active), None);
    }

    /// Applies updated [`NotificationsConfig`].
    pub fn update_config(&self, config: NotificationsConfig) {
        self.update_config_at(config, Instant::now());
    }

    /// Applies updated [`NotificationsConfig`] at an explicit monotonic instant `now`.
    pub fn update_config_at(&self, config: NotificationsConfig, now: Instant) {
        self.update_policy(|store| store.apply_config(config, now));
    }

    fn update_policy(
        &self,
        change: impl FnOnce(&mut NotificationStore) -> Option<Vec<u32>>,
    ) -> bool {
        let (snap, dismissed, dirty) = {
            let mut store = self.store();
            let Some(dismissed) = change(&mut store) else {
                return false;
            };
            (store.snapshot(), dismissed, store.has_pending_persistence())
        };
        self.inner.timer_wakeup.notify_one();
        if dirty {
            self.inner.persist_wakeup.notify_one();
        }
        self.spawn_emit_closed(dismissed, NotificationCloseReason::DismissedByUser);
        self.emit_snapshot(&snap);
        true
    }

    /// Invalidates the bounded XDG icon lookup cache (call on theme reload).
    pub fn invalidate_icon_cache(&self) {
        self.inner.resolver.invalidate_icon_cache();
    }

    pub fn send_test(&self) -> u32 {
        self.send_test_with_outcome().id
    }

    pub fn send_test_with_outcome(&self) -> NotifyOutcome {
        self.ingest(IncomingNotification {
            app_name: TEST_NOTIFICATION_APP_NAME.to_owned(),
            app_icon: "preferences-desktop-notification-bell".to_owned(),
            summary: TEST_NOTIFICATION_SUMMARY.to_owned(),
            body: TEST_NOTIFICATION_BODY.to_owned(),
            actions: vec![
                "default".to_owned(),
                TEST_NOTIFICATION_ACTION_LABEL.to_owned(),
            ],
            expire_timeout: -1,
            urgency: NotificationUrgency::Normal,
            desktop_entry: Some(TEST_NOTIFICATION_DESKTOP_ENTRY.to_owned()),
            ..IncomingNotification::default()
        })
    }
}

#[cfg(test)]
mod tests;
