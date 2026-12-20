// SPDX-License-Identifier: MIT

//! Notification service startup, scheduling, and persistence.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use zbus::Connection;

use super::{NotificationService, dbus};
use crate::ServiceError;

const PERSIST_DEBOUNCE: Duration = Duration::from_secs(2);

impl NotificationService {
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

        vec![
            rt.spawn(dbus::run_dbus_server(
                self.clone(),
                Arc::clone(&running),
                explicit_conn,
            )),
            rt.spawn(self.clone().run_expiry(Arc::clone(&running))),
            rt.spawn(self.clone().run_persistence(running)),
        ]
    }

    async fn run_expiry(self, running: Arc<AtomicBool>) {
        while running.load(Ordering::Acquire) {
            let Some(deadline) = self.next_expiry_deadline() else {
                self.inner.timer_wakeup.notified().await;
                continue;
            };
            tokio::select! {
                () = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {
                    let _ = self.expire_due_at(Instant::now());
                }
                () = self.inner.timer_wakeup.notified() => {}
            }
        }
    }

    async fn run_persistence(self, run: Arc<AtomicBool>) {
        // Restoring history may already have removed muted applications.
        if self.store().has_pending_persistence() {
            self.inner.persist_wakeup.notify_one();
        }
        while run.load(Ordering::Acquire) {
            self.inner.persist_wakeup.notified().await;
            if !run.load(Ordering::Acquire) {
                break;
            }
            tokio::time::sleep(PERSIST_DEBOUNCE).await;
            if let Err(err) = self.flush_persistence_async().await {
                tracing::warn!(
                    error = %err,
                    "failed to persist notification state/history"
                );
            }
        }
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

    /// Serializes dirty state/history under the store lock and writes atomically (`0600`).
    ///
    /// # Errors
    /// Returns [`ServiceError`] on serialization or I/O failure.
    pub fn flush_persistence(&self) -> Result<(), ServiceError> {
        let batch = self.store().take_dirty_persistence()?;
        if batch.is_empty() {
            return Ok(());
        }
        let (had_state, had_history) = batch.dirty_flags();
        if let Err(err) = batch.write_atomic() {
            self.store()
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
        let batch = self.store().take_dirty_persistence()?;
        if batch.is_empty() {
            return Ok(());
        }
        let (had_state, had_history) = batch.dirty_flags();
        let write_result = tokio::task::spawn_blocking(move || batch.write_atomic()).await;
        match write_result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => {
                self.store()
                    .restore_dirty_persistence(had_state, had_history);
                Err(err)
            }
            Err(join_err) => {
                self.store()
                    .restore_dirty_persistence(had_state, had_history);
                Err(ServiceError::Io(std::io::Error::other(format!(
                    "persistence blocking task failed: {join_err}"
                ))))
            }
        }
    }
}
