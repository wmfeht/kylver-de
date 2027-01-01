// SPDX-License-Identifier: MIT

use std::{future::Future, time::Duration};

use futures_util::StreamExt;
use tokio::{sync::watch, task::JoinHandle};
use tracing::{debug, warn};
use zbus::{Connection, fdo::DBusProxy};

use super::{SessionRegistry, is_unique_name_disconnect};

const WATCHER_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);

pub(crate) fn spawn_disconnect_listener<F, Fut>(
    connection: Connection,
    label: &'static str,
    on_disconnect: F,
) -> SessionWatcherHandle
where
    F: Fn(String) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let task = tokio::spawn(async move {
        run_disconnect_listener(connection, label, on_disconnect, shutdown_rx).await;
    });
    SessionWatcherHandle {
        shutdown_tx,
        task: Some(task),
    }
}

pub(crate) fn spawn_pre_subscribed_disconnect_listener<F, Fut>(
    mut owner_stream: zbus::fdo::NameOwnerChangedStream,
    on_disconnect: F,
) -> SessionWatcherHandle
where
    F: Fn(String) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let task = tokio::spawn(async move {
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
                    if let Some(owner) = parse_disconnect_owner(&msg) {
                        on_disconnect(owner).await;
                    }
                }
            }
        }
    });
    SessionWatcherHandle {
        shutdown_tx,
        task: Some(task),
    }
}

impl SessionRegistry {
    #[must_use]
    pub fn spawn_owner_disconnect_watcher(&self, connection: Connection) -> SessionWatcherHandle {
        let registry = self.clone();
        spawn_disconnect_listener(connection, "session", move |owner| {
            let registry = registry.clone();
            async move {
                let closed = registry.close_sessions_for_owner(&owner).await;
                if closed > 0 {
                    debug!(
                        bus_owner = %owner,
                        closed_sessions = closed,
                        "closed portal sessions after client disconnected from session D-Bus"
                    );
                }
            }
        })
    }
}

pub struct SessionWatcherHandle {
    shutdown_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl SessionWatcherHandle {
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

async fn run_disconnect_listener<F, Fut>(
    connection: Connection,
    label: &'static str,
    on_disconnect: F,
    mut shutdown_rx: watch::Receiver<bool>,
) where
    F: Fn(String) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    if *shutdown_rx.borrow() {
        return;
    }
    let dbus_proxy = match DBusProxy::new(&connection).await {
        Ok(proxy) => proxy,
        Err(err) => {
            warn!(
                watcher = label,
                error = %err,
                "failed to create org.freedesktop.DBus proxy for portal disconnect watcher"
            );
            return;
        }
    };
    let mut owner_stream = match dbus_proxy.receive_name_owner_changed().await {
        Ok(stream) => stream,
        Err(err) => {
            warn!(
                watcher = label,
                error = %err,
                "failed to subscribe to NameOwnerChanged for portal cleanup"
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
                if let Some(owner) = parse_disconnect_owner(&msg) {
                    on_disconnect(owner).await;
                }
            }
        }
    }
}

fn parse_disconnect_owner(msg: &zbus::fdo::NameOwnerChanged) -> Option<String> {
    let args = msg.args().ok()?;
    let old_owner = args.old_owner().as_ref().map(|n| n.as_str());
    let new_owner = args.new_owner().as_ref().map(|n| n.as_str());
    is_unique_name_disconnect(args.name().as_str(), old_owner, new_owner).map(str::to_owned)
}
