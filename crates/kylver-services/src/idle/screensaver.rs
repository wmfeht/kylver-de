// SPDX-License-Identifier: MIT

use super::*;

/// Returns the vanishing D-Bus unique bus name (`Some(":1.42")`) when a
/// `org.freedesktop.DBus.NameOwnerChanged` signal reports that a client connection exited.
///
/// Well-known bus name releases (such as `org.mpris.MediaPlayer2.firefox` transitioning to an
/// empty new owner while `:1.42` remains connected) return `None` so live application inhibit
/// leases are never spuriously purged.
#[must_use]
pub fn disconnected_unique_owner<'a>(
    name: &'a str,
    old_owner: Option<&'a str>,
    new_owner: Option<&'a str>,
) -> Option<&'a str> {
    let new_is_empty = new_owner.is_none_or(str::is_empty);
    if !new_is_empty || !name.starts_with(':') {
        return None;
    }
    old_owner.filter(|old| *old == name)
}

async fn claim_screensaver(dbus_proxy: &DBusProxy<'_>) -> bool {
    match WellKnownName::try_from(SCREENSAVER_BUS_NAME) {
        Ok(well_known) => match dbus_proxy
            .request_name(well_known, RequestNameFlags::DoNotQueue.into())
            .await
        {
            Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
                tracing::info!(
                    bus_name = SCREENSAVER_BUS_NAME,
                    "claimed org.freedesktop.ScreenSaver on session D-Bus"
                );
                true
            }
            Ok(RequestNameReply::Exists | RequestNameReply::InQueue) => {
                tracing::info!(
                    bus_name = SCREENSAVER_BUS_NAME,
                    "org.freedesktop.ScreenSaver already owned by another daemon; falling back to client mode"
                );
                false
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed to request org.freedesktop.ScreenSaver; falling back to client mode"
                );
                false
            }
        },
        Err(_) => false,
    }
}

async fn request_inhibit(proxy: &Proxy<'_>, cookies: &mut Vec<u32>) {
    if !cookies.is_empty() {
        return;
    }
    let Ok(reply) = proxy
        .call_method("Inhibit", &("kylver-shell", "Stay Awake enabled"))
        .await
    else {
        return;
    };
    if let Ok(cookie) = reply.body().deserialize::<u32>() {
        cookies.push(cookie);
    }
}

impl IdleService {
    async fn export_screensaver(&self, conn: &Connection) {
        let iface = self.screensaver_interface();
        let exported_primary = conn
            .object_server()
            .at(SCREENSAVER_OBJECT_PATH, iface.clone())
            .await;
        if let Err(err) = exported_primary {
            tracing::warn!(
                error = %err,
                path = SCREENSAVER_OBJECT_PATH,
                "failed to export org.freedesktop.ScreenSaver D-Bus object"
            );
        }
        let exported_legacy = conn
            .object_server()
            .at(SCREENSAVER_LEGACY_OBJECT_PATH, iface)
            .await;
        if let Err(err) = exported_legacy {
            tracing::warn!(
                error = %err,
                path = SCREENSAVER_LEGACY_OBJECT_PATH,
                "failed to export legacy /ScreenSaver D-Bus object"
            );
        }
    }

    fn disconnect_screensaver(&self) {
        self.set_local_screensaver_owned(false);
        self.inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }

    async fn restore_client_inhibition(&self, on_change: &IdleChangeCallback) {
        if self.snapshot().stay_awake {
            self.sync_dbus_inhibit(true).await;
            let count = u32::try_from(self.inner.cookies.lock().await.len()).unwrap_or(u32::MAX);
            let updated = {
                let mut guard = self
                    .inner
                    .snapshot
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.active_inhibitors = count;
                guard.clone()
            };
            on_change(updated);
        }
    }

    fn lose_screensaver_name(&self, on_change: &IdleChangeCallback) {
        let cleared = self
            .inner
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.set_local_screensaver_owned(false);
        if cleared {
            let next = self.inner.sync_registry_into_snapshot();
            on_change(next);
        }
    }

    fn handle_owner_change(
        &self,
        signal: &zbus::fdo::NameOwnerChanged,
        my_unique: Option<&str>,
        on_change: &IdleChangeCallback,
    ) -> bool {
        let Ok(args) = signal.args() else {
            return true;
        };
        let name = args.name().as_str();
        let old_owner = args.old_owner().as_ref().map(|u| u.as_str().to_owned());
        let new_owner = args.new_owner().as_ref().map(|u| u.as_str().to_owned());

        if name == SCREENSAVER_BUS_NAME {
            let still_mine = my_unique.is_some() && new_owner.as_deref() == my_unique;
            if !still_mine {
                self.lose_screensaver_name(on_change);
            }
            return still_mine;
        }
        if let Some(disconnected_owner) =
            disconnected_unique_owner(name, old_owner.as_deref(), new_owner.as_deref())
        {
            let _ = self.remove_screensaver_owner(disconnected_owner);
        }
        true
    }

    /// Exports `org.freedesktop.ScreenSaver` on an explicit D-Bus [`Connection`] and monitors
    /// `org.freedesktop.DBus.NameOwnerChanged` until `running` turns `false` or the stream closes.
    pub async fn run_screensaver_dbus_loop(
        &self,
        conn: Connection,
        running: Arc<AtomicBool>,
        on_change: IdleChangeCallback,
    ) {
        self.export_screensaver(&conn).await;
        let dbus_proxy = match DBusProxy::new(&conn).await {
            Ok(proxy) => proxy,
            Err(err) => {
                tracing::debug!(error = %err, "failed to create org.freedesktop.DBus proxy for ScreenSaver");
                self.disconnect_screensaver();
                return;
            }
        };

        // Subscribe to NameOwnerChanged BEFORE requesting `org.freedesktop.ScreenSaver` so no
        // early client disconnect signal can be missed between claiming the bus name and entering
        // the monitor loop.
        let mut owner_stream = match dbus_proxy.receive_name_owner_changed().await {
            Ok(stream) => Some(stream),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed to subscribe to NameOwnerChanged for org.freedesktop.ScreenSaver"
                );
                None
            }
        };

        let claimed = claim_screensaver(&dbus_proxy).await;

        // Publish ownership BEFORE caching `conn` so concurrent `set_inhibited` callers never
        // observe `connection = Some(..)` with `dbus_owned = false` and self-deadlock.
        self.set_local_screensaver_owned(claimed);
        *self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(conn.clone());

        if !claimed {
            self.restore_client_inhibition(&on_change).await;
            return;
        }

        let Some(ref mut stream) = owner_stream else {
            self.disconnect_screensaver();
            return;
        };

        let my_unique = conn.unique_name().map(ToString::to_string);

        while running.load(Ordering::Acquire) {
            let Some(signal) = stream.next().await else {
                break;
            };
            if !self.handle_owner_change(&signal, my_unique.as_deref(), &on_change) {
                break;
            }
        }
        self.disconnect_screensaver();
    }

    pub(super) async fn sync_dbus_inhibit(&self, enable: bool) {
        // Prevent self-deadlock when `kylver-shell` itself owns `org.freedesktop.ScreenSaver`:
        // stay-awake is managed directly in-process via `IdleStateMachine::set_inhibit_state`.
        if self.is_local_screensaver_owned() {
            self.inner.cookies.lock().await.clear();
            return;
        }
        let conn_opt = self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(conn) = conn_opt else {
            return;
        };
        let Ok(proxy) = Proxy::new(
            &conn,
            SCREENSAVER_BUS_NAME,
            SCREENSAVER_OBJECT_PATH,
            SCREENSAVER_INTERFACE,
        )
        .await
        else {
            return;
        };

        let mut cookies = self.inner.cookies.lock().await;
        if enable {
            request_inhibit(&proxy, &mut cookies).await;
        } else {
            for cookie in cookies.drain(..) {
                let _ = proxy.call_method("UnInhibit", &(cookie,)).await;
            }
        }
    }
}
