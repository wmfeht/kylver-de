// SPDX-License-Identifier: MIT

//! MPRIS discovery and signal handling on a single session connection.
use super::*;
use futures_util::{Stream, StreamExt};
use zbus::{MatchRule, MessageStream};

struct Watcher<'a> {
    service: &'a MediaService,
    rt: &'a tokio::runtime::Handle,
    running: &'a Arc<AtomicBool>,
    conn: &'a Connection,
    dbus: &'a DBusProxy<'a>,
}

async fn signal_stream(
    conn: &Connection,
    interface: &'static str,
    member: &'static str,
) -> Option<MessageStream> {
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(interface)
        .ok()?
        .member(member)
        .ok()?
        .path(MPRIS_OBJECT_PATH)
        .ok()?
        .build();
    MessageStream::for_match_rule(rule, conn, Some(64))
        .await
        .ok()
}

async fn next_signal<S: Stream + Unpin>(stream: &mut Option<S>) -> Option<S::Item> {
    match stream {
        Some(s) => s.next().await,
        None => std::future::pending().await,
    }
}

impl MediaService {
    async fn ensure_missing_bus_owners(&self, dbus: &DBusProxy<'_>) {
        let missing: Vec<String> = {
            let guard = self
                .inner
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .raw_players
                .keys()
                .filter(|bus| !guard.bus_owners.contains_key(*bus))
                .cloned()
                .collect()
        };
        if missing.is_empty() {
            return;
        }
        let mut resolved = Vec::with_capacity(missing.len());
        for bus in missing {
            if let Ok(bus_name) = zbus::names::BusName::try_from(bus.as_str())
                && let Ok(owner) = dbus.get_name_owner(bus_name).await
            {
                resolved.push((bus, owner.as_str().to_owned()));
            }
        }
        self.record_bus_owners(resolved);
    }

    fn record_bus_owners(&self, resolved: Vec<(String, String)>) {
        if !resolved.is_empty() {
            let mut guard = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (bus, owner) in resolved {
                if guard.raw_players.contains_key(&bus) {
                    guard.bus_owners.insert(bus, owner);
                }
            }
        }
    }

    /// Starts the async MPRIS2 discovery, `PropertiesChanged`, and `Seeked` watcher on the session
    /// bus.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(MediaSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let rt_handle = rt.clone();
        let on_change: MediaChangeCallback = Arc::new(on_change);
        *self
            .inner
            .on_change
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(on_change);
        rt.spawn(async move {
            let conn = match Connection::session().await {
                Ok(c) => c,
                Err(err) => {
                    tracing::debug!(error = %err, "session D-Bus unavailable; media service offline");
                    return;
                }
            };
            *service.inner.connection.lock().await = Some(conn.clone());

            let dbus = match DBusProxy::new(&conn).await {
                Ok(p) => p,
                Err(err) => {
                    tracing::warn!(error = %err, "failed to create DBusProxy for MPRIS");
                    return;
                }
            };

            let watcher = Watcher {
                service: &service,
                rt: &rt_handle,
                running: &running,
                conn: &conn,
                dbus: &dbus,
            };
            watcher.watch().await;
        })
    }
}

impl Watcher<'_> {
    fn update_players(&self, update: impl FnOnce(&mut MediaState)) {
        let (updated, pending_art) = {
            let mut guard = self
                .service
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            update(&mut guard);
            let (changed, pending) = guard.rebuild_snapshot_with_pending();
            (changed.then(|| guard.snapshot.clone()), pending)
        };
        if let Some(snap) = updated {
            self.service.notify_change(snap);
        }
        if !pending_art.is_empty() {
            self.service
                .spawn_art_downloads(self.rt, self.running, pending_art);
        }
    }

    async fn discover(&self) {
        let dbus = self.dbus;
        let Ok(names) = dbus.list_names().await else {
            return;
        };
        let mut fetched = Vec::new();
        for name in names {
            let s = name.as_str();
            if s.starts_with(MPRIS_PREFIX)
                && let Some(player) = fetch_mpris_player(self.conn, Some(dbus), s, true).await
            {
                let owner = dbus
                    .get_name_owner(name.as_ref())
                    .await
                    .ok()
                    .map(|o| o.as_str().to_owned());
                fetched.push((player, owner));
            }
        }
        self.replace_players(fetched);
    }

    fn replace_players(&self, fetched: Vec<(MprisPlayer, Option<String>)>) {
        self.update_players(|guard| {
            guard.available = true;
            guard.raw_players.clear();
            guard.bus_owners.clear();
            for (p, owner) in fetched {
                if let Some(unique) = owner {
                    guard.bus_owners.insert(p.bus_name.clone(), unique);
                }
                guard.raw_players.insert(p.bus_name.clone(), p);
            }
        });
    }

    async fn owner_changed(&self, sig: &zbus::fdo::NameOwnerChanged) {
        let Ok(args) = sig.args() else { return };
        let name = args.name().as_str();
        if !name.starts_with(MPRIS_PREFIX) {
            return;
        }
        let new_owner = args
            .new_owner()
            .as_ref()
            .map(|o| o.as_str().to_owned())
            .filter(|o| !o.is_empty());
        if let Some(owner) = new_owner
            && let Some(player) = fetch_mpris_player(self.conn, Some(self.dbus), name, true).await
        {
            self.update_players(|guard| {
                guard.bus_owners.insert(player.bus_name.clone(), owner);
                guard.raw_players.insert(player.bus_name.clone(), player);
            });
            return;
        }
        self.remove_player(name);
    }

    fn remove_player(&self, name: &str) {
        let updated = {
            let mut guard = self
                .service
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.raw_players.remove(name);
            guard.bus_owners.remove(name);
            guard.rebuild_snapshot().then(|| guard.snapshot.clone())
        };
        if let Some(snap) = updated {
            self.service.notify_change(snap);
        }
    }

    fn target_buses(&self, sender: Option<&str>) -> Vec<String> {
        let guard = self
            .service
            .inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let matched = sender
            .map(|s| guard.matching_bus_names_for_sender(s))
            .unwrap_or_default();
        if matched.is_empty() {
            guard.raw_players.keys().cloned().collect()
        } else {
            matched
        }
    }

    async fn properties_changed(&self, msg: &zbus::Message) {
        let (relevant, force_position) = properties_changed_needs_position_refresh(msg);
        if !relevant {
            return;
        }
        let sender = msg.header().sender().map(|s| s.as_str().to_owned());
        self.service.ensure_missing_bus_owners(self.dbus).await;
        let target_buses = self.target_buses(sender.as_deref());
        let refreshed = self.refresh_players(target_buses, force_position).await;
        self.update_players(|guard| guard.apply_refresh(refreshed));
    }

    async fn refresh_players(
        &self,
        target_buses: Vec<String>,
        force_position: bool,
    ) -> Vec<(String, Option<MprisPlayer>)> {
        let mut refreshed = Vec::with_capacity(target_buses.len());
        for bus in target_buses {
            let player = fetch_mpris_player(self.conn, Some(self.dbus), &bus, force_position).await;
            refreshed.push((bus, player));
        }
        refreshed
    }

    async fn seeked(&self, msg: &zbus::Message) {
        if let Ok(position_us) = msg.body().deserialize::<i64>()
            && let Some(sender) = msg.header().sender().map(|s| s.as_str().to_owned())
        {
            self.service.ensure_missing_bus_owners(self.dbus).await;
            let _ = self
                .service
                .apply_seeked_signal(&sender, position_us, now_epoch_ms());
        }
    }

    async fn watch(&self) {
        self.discover().await;
        let mut owner_stream = self.dbus.receive_name_owner_changed().await.ok();
        let mut props_stream = signal_stream(
            self.conn,
            "org.freedesktop.DBus.Properties",
            "PropertiesChanged",
        )
        .await;
        let mut seeked_stream = signal_stream(self.conn, MPRIS_PLAYER_INTERFACE, "Seeked").await;
        while self.running.load(Ordering::Acquire) {
            let no_changes = owner_stream.is_none() && props_stream.is_none();
            if no_changes && seeked_stream.is_none() {
                break;
            }
            tokio::select! {
                signal = next_signal(&mut owner_stream) => match signal {
                    Some(sig) => self.owner_changed(&sig).await,
                    None => owner_stream = None,
                },
                message = next_signal(&mut props_stream) => match message {
                    Some(Ok(msg)) => self.properties_changed(&msg).await,
                    Some(Err(_)) => {},
                    None => props_stream = None,
                },
                message = next_signal(&mut seeked_stream) => match message {
                    Some(Ok(msg)) => self.seeked(&msg).await,
                    Some(Err(_)) => {},
                    None => seeked_stream = None,
                },
            }
        }
        *self.service.inner.connection.lock().await = None;
    }
}

impl MediaState {
    fn apply_refresh(&mut self, refreshed: Vec<(String, Option<MprisPlayer>)>) {
        for (bus, maybe_player) in refreshed {
            if let Some(p) = maybe_player {
                self.raw_players.insert(p.bus_name.clone(), p);
            } else {
                self.raw_players.remove(&bus);
                self.bus_owners.remove(&bus);
            }
        }
    }
}

fn properties_changed_needs_position_refresh(msg: &zbus::Message) -> (bool, bool) {
    match msg
        .body()
        .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
    {
        Ok((iface, changed, invalidated)) => {
            let relevant = iface == MPRIS_PLAYER_INTERFACE || iface == MPRIS_ROOT_INTERFACE;
            let force_position = changed.contains_key("PlaybackStatus")
                || changed.contains_key("Metadata")
                || invalidated
                    .iter()
                    .any(|k| matches!(k.as_str(), "PlaybackStatus" | "Metadata" | "Position"));
            (relevant, force_position)
        }
        Err(_) => (true, true),
    }
}
