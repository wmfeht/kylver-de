// SPDX-License-Identifier: MIT

//! Active toast lifecycle and ordered D-Bus signals.

use std::time::Instant;

use zbus::Connection;

use super::{InvokeTarget, NotificationCloseReason, NotificationService, NotificationStore, dbus};

impl NotificationService {
    fn signal_context(&self) -> Option<(Connection, tokio::runtime::Handle)> {
        let conn = self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()?;
        let rt = self
            .inner
            .rt_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()?;
        Some((conn, rt))
    }

    pub(super) fn spawn_emit_closed(&self, ids: Vec<u32>, reason: NotificationCloseReason) {
        if ids.is_empty() {
            return;
        }
        let Some((conn, rt)) = self.signal_context() else {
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
        target: &InvokeTarget,
        action_key: String,
        activation_token: Option<String>,
    ) {
        let id = target.id;
        let dismissed_toast = target.dismissed_toast;
        let Some((conn, rt)) = self.signal_context() else {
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

    /// Handles `org.freedesktop.Notifications.CloseNotification(id)`.
    pub fn close_by_call(&self, id: u32) -> bool {
        self.update_store(
            |store| store.remove_active(id),
            Some(&self.inner.timer_wakeup),
        )
    }

    /// Dismisses a single active toast by `id` (emitting `NotificationClosed(DismissedByUser)`).
    pub fn dismiss(&self, id: u32) -> bool {
        self.dismiss_one(|store| store.remove_active(id).then_some(id))
            .is_some()
    }

    /// Dismisses the newest active toast and returns its ID if one existed.
    pub fn dismiss_newest(&self) -> Option<u32> {
        self.dismiss_one(NotificationStore::dismiss_newest)
    }

    fn dismiss_one(
        &self,
        remove: impl FnOnce(&mut NotificationStore) -> Option<u32>,
    ) -> Option<u32> {
        let (id, snap) = {
            let mut store = self.store();
            let id = remove(&mut store)?;
            (id, store.snapshot())
        };
        self.inner.timer_wakeup.notify_one();
        self.spawn_emit_closed(vec![id], NotificationCloseReason::DismissedByUser);
        self.emit_snapshot(&snap);
        Some(id)
    }

    /// Dismisses every active toast whose summary matches `query` (case-insensitive substring).
    pub fn dismiss_by_summary(&self, query: &str) -> Vec<u32> {
        self.close_many(NotificationCloseReason::DismissedByUser, |store| {
            store.dismiss_by_summary(query)
        })
    }

    pub fn dismiss_by_sync_tag(&self, tag: &str) -> Vec<u32> {
        self.close_many(NotificationCloseReason::ClosedByCall, |store| {
            store.dismiss_by_sync_tag(tag)
        })
    }

    /// Dismisses all active toasts and returns their IDs.
    pub fn dismiss_all(&self) -> Vec<u32> {
        self.close_many(
            NotificationCloseReason::DismissedByUser,
            NotificationStore::dismiss_all,
        )
    }

    fn close_many(
        &self,
        reason: NotificationCloseReason,
        remove: impl FnOnce(&mut NotificationStore) -> Vec<u32>,
    ) -> Vec<u32> {
        let (ids, snap) = {
            let mut store = self.store();
            let ids = remove(&mut store);
            let snap = (!ids.is_empty()).then(|| store.snapshot());
            (ids, snap)
        };
        if let Some(s) = snap {
            if reason == NotificationCloseReason::DismissedByUser {
                self.inner.timer_wakeup.notify_one();
            }
            self.spawn_emit_closed(ids.clone(), reason);
            self.emit_snapshot(&s);
        }
        ids
    }

    /// Invokes the default action for `id` (or the newest active toast if `None`).
    pub fn invoke(&self, id: Option<u32>, activation_token: Option<&str>) -> Option<InvokeTarget> {
        self.invoke_with(activation_token, |store| store.invoke(id))
    }

    /// Invokes a named action key or 0-based action index for notification `id`.
    pub fn invoke_action(
        &self,
        id: u32,
        key_or_index: &str,
        activation_token: Option<&str>,
    ) -> Option<InvokeTarget> {
        self.invoke_with(activation_token, |store| {
            store.invoke_action(id, key_or_index)
        })
    }

    fn invoke_with(
        &self,
        activation_token: Option<&str>,
        invoke: impl FnOnce(&mut NotificationStore) -> Option<InvokeTarget>,
    ) -> Option<InvokeTarget> {
        let (target, snap) = {
            let mut store = self.store();
            let target = invoke(&mut store)?;
            let snap = target.dismissed_toast.then(|| store.snapshot());
            (target, snap)
        };
        self.dispatch_invoke_signals(&target, activation_token);
        if let Some(s) = snap {
            self.inner.timer_wakeup.notify_one();
            self.emit_snapshot(&s);
        }
        Some(target)
    }

    fn dispatch_invoke_signals(&self, target: &InvokeTarget, activation_token: Option<&str>) {
        if let Some(ref key) = target.dbus_action_key {
            self.spawn_emit_action(target, key.clone(), activation_token.map(str::to_owned));
        } else if target.dismissed_toast {
            self.spawn_emit_closed(vec![target.id], NotificationCloseReason::DismissedByUser);
        }
    }

    /// Freeze just the groups waiting for space on the overlay. Previously deferred
    /// notifications resume with their remaining time once they fit and hover ends.
    pub fn defer_toasts(&self, ids: &[u32]) {
        self.update_store(
            |store| store.defer_toasts(ids, Instant::now()),
            Some(&self.inner.timer_wakeup),
        );
    }

    /// Pauses active expiry countdowns (when `config.pause_on_hover` is enabled).
    pub fn pause_timers(&self) {
        self.pause_timers_at(Instant::now());
    }

    /// Pauses active expiry countdowns at an explicit monotonic instant `now`.
    pub fn pause_timers_at(&self, now: Instant) {
        self.update_store(
            |store| store.pause_timers(now),
            Some(&self.inner.timer_wakeup),
        );
    }

    /// Resumes paused expiry countdowns.
    pub fn resume_timers(&self) {
        self.resume_timers_at(Instant::now());
    }

    /// Resumes paused expiry countdowns at an explicit monotonic instant `now`.
    pub fn resume_timers_at(&self, now: Instant) {
        self.update_store(
            |store| store.resume_timers(now),
            Some(&self.inner.timer_wakeup),
        );
    }

    /// Returns the earliest expiry deadline across live toasts (`None` when idle or paused).
    #[must_use]
    pub fn next_expiry_deadline(&self) -> Option<Instant> {
        self.store().next_expiry_deadline()
    }

    /// Expires all active toasts whose deadline is `<= now`, emitting `NotificationClosed(Expired)`.
    pub fn expire_due_at(&self, now: Instant) -> Vec<u32> {
        self.close_many(NotificationCloseReason::Expired, |store| {
            store.expire_due(now)
        })
    }
}
