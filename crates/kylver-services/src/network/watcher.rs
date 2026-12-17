// SPDX-License-Identifier: MIT

//! NetworkManager signal subscriptions and periodic refresh fallback.

use super::{
    NM_ACTIVE_CONNECTION_INTERFACE, NM_BUS_NAME, NM_INTERFACE, NM_OBJECT_PATH,
    NM_SETTINGS_INTERFACE, NM_SETTINGS_PATH, NetworkChangeCallback, NetworkService,
    NetworkSnapshot,
};
use futures_util::{Stream, StreamExt};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use zbus::fdo::{PropertiesChangedStream, PropertiesProxy};
use zbus::proxy::SignalStream;
use zbus::{Connection, MatchRule, MessageStream, Proxy};

impl NetworkService {
    /// Starts the async system D-Bus NetworkManager watcher on `rt`.
    ///
    /// Subscribes to NetworkManager `PropertiesChanged` (including `ActiveConnections`),
    /// `StateChanged`, `Settings.NewConnection`, `Settings.ConnectionRemoved`, and
    /// `Connection.Active.StateChanged` signals so Wi-Fi, Ethernet, and VPN state update
    /// reactively without polling loops.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(NetworkSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let on_change: NetworkChangeCallback = Arc::new(on_change);
        rt.spawn(async move {
            let conn = match Connection::system().await {
                Ok(c) => c,
                Err(err) => {
                    tracing::debug!(error = %err, "system D-Bus unavailable; network service offline");
                    return;
                }
            };
            *service.inner.connection.lock().await = Some(conn.clone());
            *service
                .inner
                .on_change
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&on_change));

            service.refresh_from_dbus(&conn).await;

            let mut signals = Signals::subscribe(&conn).await;
            let had_streams = signals.any_open();
            while running.load(Ordering::Acquire) {
                if had_streams && !signals.any_open() {
                    tracing::debug!("all NetworkManager D-Bus streams closed; exiting watcher");
                    break;
                }
                if signals.refresh_due(&running).await {
                    service.refresh_from_dbus(&conn).await;
                }
            }
            *service.inner.connection.lock().await = None;
            *service
                .inner
                .on_change
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        })
    }
}

// Keep each proxy alive until after its subscriptions are dropped.
struct Signals {
    active: Option<MessageStream>,
    removed: Option<SignalStream<'static>>,
    added: Option<SignalStream<'static>>,
    _settings: Option<Proxy<'static>>,
    state: Option<SignalStream<'static>>,
    _manager: Option<Proxy<'static>>,
    properties: Option<PropertiesChangedStream>,
    _properties: Option<PropertiesProxy<'static>>,
}

impl Signals {
    async fn subscribe(conn: &Connection) -> Self {
        let built_props = match PropertiesProxy::builder(conn)
            .destination(NM_BUS_NAME)
            .ok()
            .and_then(|b| b.path(NM_OBJECT_PATH).ok())
        {
            Some(b) => b.build().await.ok(),
            None => None,
        };
        let properties = match &built_props {
            Some(p) => p.receive_properties_changed().await.ok(),
            None => None,
        };

        let nm_proxy = Proxy::new(conn, NM_BUS_NAME, NM_OBJECT_PATH, NM_INTERFACE)
            .await
            .ok();
        let state = signal(nm_proxy.as_ref(), "StateChanged").await;
        let settings_proxy = Proxy::new(conn, NM_BUS_NAME, NM_SETTINGS_PATH, NM_SETTINGS_INTERFACE)
            .await
            .ok();
        let added = signal(settings_proxy.as_ref(), "NewConnection").await;
        let removed = signal(settings_proxy.as_ref(), "ConnectionRemoved").await;
        let active = active_signals(conn).await;
        Self {
            active,
            removed,
            added,
            _settings: settings_proxy,
            state,
            _manager: nm_proxy,
            properties,
            _properties: built_props,
        }
    }

    fn any_open(&self) -> bool {
        self.properties.is_some()
            || self.state.is_some()
            || self.added.is_some()
            || self.removed.is_some()
            || self.active.is_some()
    }

    async fn refresh_due(&mut self, running: &AtomicBool) -> bool {
        tokio::select! {
            event = next_signal(&mut self.properties) => event.is_some(),
            event = next_signal(&mut self.state) => event.is_some(),
            event = next_signal(&mut self.added) => event.is_some(),
            event = next_signal(&mut self.removed) => event.is_some(),
            event = next_signal(&mut self.active) => match event {
                Some(Ok(_)) => true,
                Some(Err(err)) => {
                    tracing::debug!(error = %err, "NetworkManager active connection signal stream error");
                    false
                }
                None => false,
            },
            () = tokio::time::sleep(Duration::from_secs(30)) => running.load(Ordering::Acquire),
        }
    }
}

async fn signal(
    proxy: Option<&Proxy<'static>>,
    name: &'static str,
) -> Option<SignalStream<'static>> {
    proxy?.receive_signal(name).await.ok()
}

async fn active_signals(conn: &Connection) -> Option<MessageStream> {
    match MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(NM_BUS_NAME)
        .and_then(|b| b.interface(NM_ACTIVE_CONNECTION_INTERFACE))
        .and_then(|b| b.member("StateChanged"))
        .and_then(|b| b.path_namespace("/org/freedesktop/NetworkManager/ActiveConnection"))
    {
        Ok(builder) => MessageStream::for_match_rule(builder.build(), conn, Some(64))
            .await
            .ok(),
        Err(_) => None,
    }
}

// Missing subscriptions never wake select; retire a closed stream exactly once.
async fn next_signal<S: Stream + Unpin>(stream: &mut Option<S>) -> Option<S::Item> {
    let Some(open) = stream else {
        return std::future::pending().await;
    };
    let item = open.next().await;
    if item.is_none() {
        *stream = None;
    }
    item
}
