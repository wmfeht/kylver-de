// SPDX-License-Identifier: MIT

//! Watcher registration, signal processing and ordered snapshot publication.
use super::*;
use properties::Registration;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

#[derive(Default)]
struct WatcherRegistry {
    items: BTreeMap<String, (String, String)>,
    hosts: Vec<String>,
}

mod watcher_iface {
    use super::*;

    pub(super) struct StatusNotifierWatcherObj {
        pub(super) registry: Arc<RwLock<WatcherRegistry>>,
        pub(super) changed_tx: tokio::sync::mpsc::UnboundedSender<()>,
    }

    #[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
    impl StatusNotifierWatcherObj {
        async fn register_status_notifier_item(
            &self,
            service: &str,
            #[zbus(header)] header: zbus::message::Header<'_>,
            #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        ) -> zbus::fdo::Result<()> {
            let sender = header.sender().map(|s| s.as_str());
            let Some((bus_name, object_path)) = parse_sni_service_key(service, sender) else {
                return Err(zbus::fdo::Error::InvalidArgs(format!(
                    "invalid StatusNotifierItem service identifier: {service}"
                )));
            };
            let key = format_sni_service_key(&bus_name, &object_path);
            let inserted = {
                let mut guard = self
                    .registry
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard
                    .items
                    .insert(key.clone(), (bus_name, object_path))
                    .is_none()
            };
            if inserted {
                let _ = Self::status_notifier_item_registered(&emitter, &key).await;
            }
            let _ = self.changed_tx.send(());
            Ok(())
        }

        async fn register_status_notifier_host(
            &self,
            service: &str,
            #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        ) -> zbus::fdo::Result<()> {
            let trimmed = service.trim();
            if trimmed.is_empty() {
                return Ok(());
            }
            let added = {
                let mut guard = self
                    .registry
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !guard.hosts.iter().any(|h| h == trimmed) {
                    guard.hosts.push(trimmed.to_owned());
                    true
                } else {
                    false
                }
            };
            if added {
                let _ = Self::status_notifier_host_registered(&emitter).await;
            }
            Ok(())
        }

        #[zbus(property)]
        async fn registered_status_notifier_items(&self) -> Vec<String> {
            self.registry
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .items
                .keys()
                .cloned()
                .collect()
        }

        #[zbus(property)]
        async fn is_status_notifier_host_registered(&self) -> bool {
            true
        }

        #[zbus(property)]
        async fn protocol_version(&self) -> i32 {
            0
        }

        #[zbus(signal)]
        pub(super) async fn status_notifier_item_registered(
            emitter: &SignalEmitter<'_>,
            service: &str,
        ) -> zbus::Result<()>;

        #[zbus(signal)]
        pub(super) async fn status_notifier_item_unregistered(
            emitter: &SignalEmitter<'_>,
            service: &str,
        ) -> zbus::Result<()>;

        #[zbus(signal)]
        pub(super) async fn status_notifier_host_registered(
            emitter: &SignalEmitter<'_>,
        ) -> zbus::Result<()>;
    }
}

use watcher_iface::StatusNotifierWatcherObj;

type Registry = Arc<RwLock<WatcherRegistry>>;
type OnChange = Arc<dyn Fn(TraySnapshot) + Send + Sync>;

struct Watcher<'a> {
    service: &'a TrayService,
    conn: &'a Connection,
    registry: &'a Registry,
    watcher_hosted: bool,
    on_change: &'a OnChange,
}

pub(super) async fn run(service: TrayService, running: Arc<AtomicBool>, on_change: OnChange) {
    let conn = match Connection::session().await {
        Ok(c) => c,
        Err(err) => {
            tracing::debug!(error = %err, "session D-Bus unavailable; tray service offline");
            return;
        }
    };
    *service.inner.connection.lock().await = Some(conn.clone());

    let registry = Arc::new(RwLock::new(WatcherRegistry::default()));
    let (changed_tx, mut changed_rx) = tokio::sync::mpsc::unbounded_channel();
    let watcher_hosted = host_watcher(&conn, &registry, &changed_tx).await;
    if !watcher_hosted {
        register_client(&conn, &registry).await;
    }
    let watcher = Watcher {
        service: &service,
        conn: &conn,
        registry: &registry,
        watcher_hosted,
        on_change: &on_change,
    };
    watcher.refresh(false).await;
    watcher.listen(&running, &mut changed_rx).await;
}

async fn host_watcher(
    conn: &Connection,
    registry: &Registry,
    changed_tx: &UnboundedSender<()>,
) -> bool {
    match conn
        .object_server()
        .at(
            SNW_OBJECT_PATH,
            StatusNotifierWatcherObj {
                registry: Arc::clone(registry),
                changed_tx: changed_tx.clone(),
            },
        )
        .await
    {
        Ok(_) => match conn.request_name(SNW_BUS_NAME).await {
            Ok(_) => true,
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    "another StatusNotifierWatcher already owns the name; using client mode"
                );
                false
            }
        },
        Err(err) => {
            tracing::warn!(error = %err, "failed to export StatusNotifierWatcher object");
            false
        }
    }
}

async fn register_client(conn: &Connection, registry: &Registry) {
    let Ok(snw_proxy) = Proxy::new(conn, SNW_BUS_NAME, SNW_OBJECT_PATH, SNW_BUS_NAME).await else {
        return;
    };
    let host_name = format!("org.kde.StatusNotifierHost-kylver-{}", std::process::id());
    let _ = snw_proxy
        .call_method("RegisterStatusNotifierHost", &(host_name.as_str(),))
        .await;
    let Ok(existing) = snw_proxy
        .get_property::<Vec<String>>("RegisteredStatusNotifierItems")
        .await
    else {
        return;
    };
    let mut guard = registry
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for raw in existing {
        if let Some((bus, path)) = parse_sni_service_key(&raw, None) {
            let key = format_sni_service_key(&bus, &path);
            guard.items.insert(key, (bus, path));
        }
    }
}

async fn item_signals(conn: &Connection) -> Option<MessageStream> {
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(SNI_INTERFACE)
        .ok()?
        .build();
    MessageStream::for_match_rule(rule, conn, Some(64))
        .await
        .ok()
}

async fn next_signal<S: futures_util::Stream + Unpin>(stream: &mut Option<S>) -> Option<S::Item> {
    let Some(active) = stream else {
        return std::future::pending().await;
    };
    let signal = active.next().await;
    if signal.is_none() {
        *stream = None;
    }
    signal
}

struct Signals<'a, 'bus> {
    unregistered: &'a mut Option<zbus::proxy::SignalStream<'bus>>,
    registered: &'a mut Option<zbus::proxy::SignalStream<'bus>>,
    item: &'a mut Option<MessageStream>,
    owner: &'a mut Option<zbus::fdo::NameOwnerChangedStream>,
}

impl Signals<'_, '_> {
    fn has_signals(&self) -> bool {
        self.owner.is_some()
            || self.item.is_some()
            || self.registered.is_some()
            || self.unregistered.is_some()
    }
}

fn registration_key(msg: Option<&zbus::Message>) -> Option<String> {
    msg?.body().deserialize().ok()
}

impl Watcher<'_> {
    async fn listen(&self, running: &AtomicBool, changed_rx: &mut UnboundedReceiver<()>) {
        let conn = self.conn;
        let dbus_proxy = DBusProxy::new(conn).await.ok();
        let mut owner_stream = match &dbus_proxy {
            Some(p) => p.receive_name_owner_changed().await.ok(),
            None => None,
        };

        let mut sni_signal_stream = item_signals(conn).await;
        let snw_proxy = if !self.watcher_hosted {
            Proxy::new(conn, SNW_BUS_NAME, SNW_OBJECT_PATH, SNW_BUS_NAME)
                .await
                .ok()
        } else {
            None
        };
        let mut reg_stream = match &snw_proxy {
            Some(p) => p.receive_signal("StatusNotifierItemRegistered").await.ok(),
            None => None,
        };
        let mut unreg_stream = match &snw_proxy {
            Some(p) => p
                .receive_signal("StatusNotifierItemUnregistered")
                .await
                .ok(),
            None => None,
        };

        let mut streams = Signals {
            owner: &mut owner_stream,
            item: &mut sni_signal_stream,
            registered: &mut reg_stream,
            unregistered: &mut unreg_stream,
        };
        self.process_signals(running, &mut streams, changed_rx)
            .await;
        *self.service.inner.connection.lock().await = None;
    }

    async fn process_signals(
        &self,
        running: &AtomicBool,
        streams: &mut Signals<'_, '_>,
        changed_rx: &mut UnboundedReceiver<()>,
    ) {
        let mut changed_rx_open = true;

        while running.load(Ordering::Acquire) {
            if !changed_rx_open && !streams.has_signals() {
                break;
            }
            tokio::select! {
                changed = changed_rx.recv(), if changed_rx_open => match changed {
                    Some(()) => self.refresh(false).await,
                    None => changed_rx_open = false,
                },
                owner = next_signal(streams.owner) => {
                    if let Some(sig) = owner { self.owner_changed(sig).await; }
                }
                item = next_signal(streams.item) => {
                    if let Some(Ok(msg)) = item { self.item_changed(&msg).await; }
                }
                msg = next_signal(streams.registered) => self.registered(msg.as_ref()).await,
                msg = next_signal(streams.unregistered) => self.unregistered(msg.as_ref()).await,
            }
        }
    }

    async fn owner_changed(&self, sig: zbus::fdo::NameOwnerChanged) {
        let Ok(args) = sig.args() else {
            return;
        };
        if args.new_owner().as_ref().is_some_and(|o| !o.is_empty()) {
            return;
        }
        let removed = remove_items_for_bus(self.registry, args.name().as_str());
        if removed.is_empty() {
            return;
        }
        if self.watcher_hosted {
            self.emit_removals(&removed).await;
        }
        self.refresh(false).await;
    }

    async fn emit_removals(&self, keys: &[String]) {
        let Ok(iface) = self
            .conn
            .object_server()
            .interface::<_, StatusNotifierWatcherObj>(SNW_OBJECT_PATH)
            .await
        else {
            return;
        };
        let emitter = iface.signal_emitter();
        for key in keys {
            let _ = StatusNotifierWatcherObj::status_notifier_item_unregistered(emitter, key).await;
        }
    }

    async fn item_changed(&self, msg: &zbus::Message) {
        let header = msg.header();
        match header.member().map(|m| m.as_str()) {
            // Even an unchanged path may have been overwritten. Force a file-stamp reload.
            Some("NewIcon" | "NewIconThemePath" | "NewOverlayIcon" | "NewAttentionIcon") => {
                self.refresh(true).await
            }
            Some("NewStatus" | "NewTitle" | "NewToolTip") => self.refresh(false).await,
            _ => {}
        }
    }

    async fn registered(&self, msg: Option<&zbus::Message>) {
        let Some(raw) = registration_key(msg) else {
            return;
        };
        let Some((bus, path)) = parse_sni_service_key(&raw, None) else {
            return;
        };
        let key = format_sni_service_key(&bus, &path);
        self.registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .items
            .insert(key, (bus, path));
        self.refresh(false).await;
    }

    async fn unregistered(&self, msg: Option<&zbus::Message>) {
        let Some(raw) = registration_key(msg) else {
            return;
        };
        {
            let mut guard = self
                .registry
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.items.remove(&raw);
            if let Some((bus, path)) = parse_sni_service_key(&raw, None) {
                guard.items.remove(&format_sni_service_key(&bus, &path));
            }
        }
        self.refresh(false).await;
    }

    async fn refresh(&self, force_notify: bool) {
        let conn = self.conn;
        let entries: Vec<_> = self
            .registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .items
            .iter()
            .map(|(key, (bus, path))| Registration {
                service_key: key.clone(),
                bus_name: bus.clone(),
                object_path: path.clone(),
            })
            .collect();

        let dbus_proxy = DBusProxy::new(conn).await.ok();
        let mut items = Vec::with_capacity(entries.len());
        for entry in entries {
            if let Some(item) = entry
                .fetch(conn, dbus_proxy.as_ref(), &self.service.inner)
                .await
            {
                items.push(item);
            }
        }
        items.sort_by(|a, b| {
            a.id.cmp(&b.id)
                .then_with(|| a.service_key.cmp(&b.service_key))
        });

        let next = TraySnapshot {
            available: true,
            watcher_hosted: self.watcher_hosted,
            items,
        };
        let changed = {
            let mut guard = self
                .service
                .inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *guard != next {
                *guard = next.clone();
                true
            } else {
                false
            }
        };
        if changed || force_notify {
            (self.on_change)(next);
        }
    }
}
fn remove_items_for_bus(registry: &Arc<RwLock<WatcherRegistry>>, dead_bus: &str) -> Vec<String> {
    let mut guard = registry
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let keys: Vec<String> = guard
        .items
        .iter()
        .filter(|(_, (bus, _))| bus == dead_bus)
        .map(|(k, _)| k.clone())
        .collect();
    for key in &keys {
        guard.items.remove(key);
    }
    keys
}
