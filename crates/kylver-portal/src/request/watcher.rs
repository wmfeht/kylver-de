// SPDX-License-Identifier: MIT

use std::time::Duration;

use futures_util::StreamExt;
use tokio::{sync::watch, task::JoinHandle};
use tracing::{debug, warn};
use zbus::{Connection, fdo::DBusProxy};

use super::{SessionRegistry, is_unique_name_disconnect};

/// Upper bound on awaiting clean exit of the `NameOwnerChanged` session watcher during shutdown.
const WATCHER_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);

impl SessionRegistry {
    /// Spawns a background task monitoring `org.freedesktop.DBus.NameOwnerChanged` so any session
    /// whose client disconnects from session D-Bus without calling `Session.Close()` is torn down
    /// automatically.
    #[must_use]
    pub fn spawn_owner_disconnect_watcher(&self, connection: Connection) -> SessionWatcherHandle {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let registry = self.clone();
        let task = tokio::spawn(async move {
            run_owner_disconnect_watcher(connection, registry, shutdown_rx).await;
        });
        SessionWatcherHandle {
            shutdown_tx,
            task: Some(task),
        }
    }
}

/// Lifecycle handle for the background `NameOwnerChanged` session disconnect watcher.
pub struct SessionWatcherHandle {
    shutdown_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl SessionWatcherHandle {
    /// Stops the background disconnect watcher cleanly within a bounded timeout.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(mut handle) = self.task.take()
            && tokio::time::timeout(WATCHER_SHUTDOWN_TIMEOUT, &mut handle)
                .await
                .is_err()
        {
            handle.abort();
        }
    }
}

impl Drop for SessionWatcherHandle {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
    }
}

async fn run_owner_disconnect_watcher(
    connection: Connection,
    registry: SessionRegistry,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    if *shutdown_rx.borrow() {
        return;
    }
    let dbus_proxy = match DBusProxy::new(&connection).await {
        Ok(proxy) => proxy,
        Err(err) => {
            warn!(
                error = %err,
                "failed to create org.freedesktop.DBus proxy for portal session disconnect watcher"
            );
            return;
        }
    };
    let mut owner_stream = match dbus_proxy.receive_name_owner_changed().await {
        Ok(stream) => stream,
        Err(err) => {
            warn!(
                error = %err,
                "failed to subscribe to NameOwnerChanged for portal session cleanup"
            );
            return;
        }
    };

    while !*shutdown_rx.borrow() {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            maybe_msg = owner_stream.next() => {
                let Some(msg) = maybe_msg else {
                    break;
                };
                handle_owner_change(&registry, &msg).await;
            }
        }
    }
}

async fn handle_owner_change(registry: &SessionRegistry, msg: &zbus::fdo::NameOwnerChanged) {
    let Ok(args) = msg.args() else {
        return;
    };
    let old_owner = args.old_owner().as_ref().map(|n| n.as_str());
    let new_owner = args.new_owner().as_ref().map(|n| n.as_str());
    let Some(owner) = is_unique_name_disconnect(args.name().as_str(), old_owner, new_owner) else {
        return;
    };
    let closed = registry.close_sessions_for_owner(owner).await;
    if closed > 0 {
        debug!(
            bus_owner = owner,
            closed_sessions = closed,
            "closed portal sessions after client disconnected from session D-Bus"
        );
    }
}
