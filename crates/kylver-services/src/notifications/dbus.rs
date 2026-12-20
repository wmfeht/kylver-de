// SPDX-License-Identifier: MIT

//! In-process `zbus` D-Bus server implementing `org.freedesktop.Notifications` (spec v1.2).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use zbus::Connection;
use zbus::fdo::{DBusProxy, RequestNameFlags, RequestNameReply};
use zbus::names::{BusName, WellKnownName};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::OwnedValue;

use super::NotificationService;
use super::store::{IncomingNotification, NotificationCloseReason};

mod hints;
pub use hints::{ParsedDbusHints, parse_dbus_hints, parse_image_data_value};

/// Freedesktop Notifications well-known D-Bus name.
pub const NOTIFICATIONS_BUS_NAME: &str = "org.freedesktop.Notifications";
/// Freedesktop Notifications D-Bus object path.
pub const NOTIFICATIONS_OBJECT_PATH: &str = "/org/freedesktop/Notifications";
/// Freedesktop Notifications D-Bus interface name.
pub const NOTIFICATIONS_INTERFACE: &str = "org.freedesktop.Notifications";
/// Implemented Desktop Notifications Specification version.
pub const SPEC_VERSION: &str = "1.2";

/// Advertised Freedesktop v1.2 server capabilities (`GetCapabilities`).
pub const SERVER_CAPABILITIES: &[&str] = &[
    "actions",
    "action-icons",
    "body",
    "body-hyperlinks",
    "body-markup",
    "icon-static",
    "persistence",
    "x-canonical-private-synchronous",
];

mod server_iface {
    use super::*;

    pub(super) struct NotificationsDbusServer {
        pub(super) service: NotificationService,
    }

    #[zbus::interface(name = "org.freedesktop.Notifications")]
    impl NotificationsDbusServer {
        #[zbus(name = "GetServerInformation")]
        fn get_server_information(&self) -> (String, String, String, String) {
            (
                "Kylver".to_owned(),
                "Kylver".to_owned(),
                env!("CARGO_PKG_VERSION").to_owned(),
                SPEC_VERSION.to_owned(),
            )
        }

        #[zbus(name = "GetCapabilities")]
        fn get_capabilities(&self) -> Vec<String> {
            SERVER_CAPABILITIES.iter().map(|&s| s.to_owned()).collect()
        }

        #[expect(
            clippy::too_many_arguments,
            reason = "org.freedesktop.Notifications.Notify v1.2 wire signature plus zbus injectors"
        )]
        #[zbus(name = "Notify")]
        async fn notify(
            &self,
            #[zbus(connection)] conn: &Connection,
            #[zbus(header)] header: zbus::message::Header<'_>,
            app_name: String,
            replaces_id: u32,
            app_icon: String,
            summary: String,
            body: String,
            actions: Vec<String>,
            hints: HashMap<String, OwnedValue>,
            expire_timeout: i32,
        ) -> zbus::fdo::Result<u32> {
            let parsed = parse_dbus_hints(&hints);

            let sender_pid = if parsed.sender_pid.is_some() {
                parsed.sender_pid
            } else if let Some(sender) = header.sender() {
                lookup_sender_pid(conn, sender.as_str()).await
            } else {
                None
            };

            let incoming = IncomingNotification {
                app_name,
                replaces_id,
                app_icon,
                summary,
                body,
                actions,
                expire_timeout,
                urgency: parsed.urgency,
                value: parsed.value,
                sync_tag: parsed.sync_tag,
                transient: parsed.transient,
                resident: parsed.resident,
                desktop_entry: parsed.desktop_entry,
                category: parsed.category,
                action_icons: parsed.action_icons,
                image_data: parsed.image_data,
                image_path: parsed.image_path,
                sender_pid,
                sound_name: parsed.sound_name,
                sound_file: parsed.sound_file,
                suppress_sound: parsed.suppress_sound,
            };

            let outcome = self.service.ingest(incoming);
            for evicted_id in outcome.evicted_ids {
                emit_notification_closed(conn, evicted_id, NotificationCloseReason::Undefined)
                    .await;
            }
            Ok(outcome.id)
        }

        #[zbus(name = "CloseNotification")]
        async fn close_notification(
            &self,
            id: u32,
            #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        ) -> zbus::fdo::Result<()> {
            if self.service.close_by_call(id) {
                let _ = Self::notification_closed(
                    &emitter,
                    id,
                    NotificationCloseReason::ClosedByCall.as_u32(),
                )
                .await;
            }
            Ok(())
        }

        #[zbus(signal, name = "NotificationClosed")]
        pub(super) async fn notification_closed(
            emitter: &SignalEmitter<'_>,
            id: u32,
            reason: u32,
        ) -> zbus::Result<()>;

        #[zbus(signal, name = "ActionInvoked")]
        pub(super) async fn action_invoked(
            emitter: &SignalEmitter<'_>,
            id: u32,
            action_key: &str,
        ) -> zbus::Result<()>;

        #[zbus(signal, name = "ActivationToken")]
        pub(super) async fn activation_token(
            emitter: &SignalEmitter<'_>,
            id: u32,
            activation_token: &str,
        ) -> zbus::Result<()>;
    }
}

use server_iface::NotificationsDbusServer;

async fn lookup_sender_pid(conn: &Connection, sender: &str) -> Option<u32> {
    let bus_name = BusName::try_from(sender).ok()?;
    let proxy = DBusProxy::new(conn).await.ok()?;
    tokio::time::timeout(
        Duration::from_millis(150),
        proxy.get_connection_unix_process_id(bus_name),
    )
    .await
    .ok()?
    .ok()
}

pub(crate) async fn emit_notification_closed(
    conn: &Connection,
    id: u32,
    reason: NotificationCloseReason,
) {
    if let Ok(iface_ref) = conn
        .object_server()
        .interface::<_, NotificationsDbusServer>(NOTIFICATIONS_OBJECT_PATH)
        .await
    {
        let _ = NotificationsDbusServer::notification_closed(
            iface_ref.signal_emitter(),
            id,
            reason.as_u32(),
        )
        .await;
    }
}

pub(crate) async fn emit_action_invoked(
    conn: &Connection,
    id: u32,
    action_key: &str,
    activation_token: Option<&str>,
) {
    if let Ok(iface_ref) = conn
        .object_server()
        .interface::<_, NotificationsDbusServer>(NOTIFICATIONS_OBJECT_PATH)
        .await
    {
        let emitter = iface_ref.signal_emitter();
        if let Some(token) = activation_token
            && !token.is_empty()
        {
            let _ = NotificationsDbusServer::activation_token(emitter, id, token).await;
        }
        let _ = NotificationsDbusServer::action_invoked(emitter, id, action_key).await;
    }
}

/// Returns `true` when `KYLVER_DISABLE_NOTIFICATIONS` explicitly opts out of claiming
/// `org.freedesktop.Notifications`.
#[must_use]
pub fn notifications_dbus_disabled_by_env() -> bool {
    std::env::var("KYLVER_DISABLE_NOTIFICATIONS")
        .ok()
        .is_some_and(|raw| {
            matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
}

async fn try_claim_bus_name(
    conn: &Connection,
    dbus_proxy: &DBusProxy<'_>,
    service: &NotificationService,
) -> bool {
    let Ok(well_known) = WellKnownName::try_from(NOTIFICATIONS_BUS_NAME) else {
        return false;
    };
    let flags = RequestNameFlags::DoNotQueue;
    match dbus_proxy.request_name(well_known, flags.into()).await {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
            let unique = conn.unique_name().map(ToString::to_string);
            service.set_dbus_ownership(true, unique);
            tracing::info!("claimed org.freedesktop.Notifications on session D-Bus");
            true
        }
        Ok(RequestNameReply::Exists | RequestNameReply::InQueue) => {
            let owner = BusName::try_from(NOTIFICATIONS_BUS_NAME)
                .ok()
                .map(|bn| dbus_proxy.get_name_owner(bn));
            let owner_name = match owner {
                Some(fut) => fut.await.ok().map(|u| u.to_string()),
                None => None,
            };
            tracing::warn!(
                owner = owner_name.as_deref().unwrap_or("unknown"),
                "org.freedesktop.Notifications already owned by another daemon; entering standby mode"
            );
            service.set_dbus_ownership(false, owner_name);
            false
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                "failed to request org.freedesktop.Notifications; staying in standby mode"
            );
            service.set_dbus_ownership(false, None);
            false
        }
    }
}

async fn server_connection(explicit_conn: Option<Connection>) -> Option<Connection> {
    if explicit_conn.is_some() {
        return explicit_conn;
    }
    if notifications_dbus_disabled_by_env() {
        tracing::info!(
            "KYLVER_DISABLE_NOTIFICATIONS set; skipping org.freedesktop.Notifications claim"
        );
        return None;
    }
    Connection::session()
        .await
        .inspect_err(|err| {
            tracing::debug!(error = %err, "session D-Bus unavailable; notification daemon offline");
        })
        .ok()
}

pub(crate) async fn run_dbus_server(
    service: NotificationService,
    running: Arc<AtomicBool>,
    explicit_conn: Option<Connection>,
) {
    let Some(conn) = server_connection(explicit_conn).await else {
        service.set_dbus_ownership(false, None);
        return;
    };

    if let Err(err) = conn
        .object_server()
        .at(
            NOTIFICATIONS_OBJECT_PATH,
            NotificationsDbusServer {
                service: service.clone(),
            },
        )
        .await
    {
        tracing::warn!(
            error = %err,
            "failed to export /org/freedesktop/Notifications D-Bus object"
        );
        service.set_dbus_ownership(false, None);
        return;
    }

    service.set_connection(Some(conn.clone()));

    monitor_ownership(&conn, &service, &running).await;
}

async fn monitor_ownership(conn: &Connection, service: &NotificationService, running: &AtomicBool) {
    let dbus_proxy = match DBusProxy::new(conn).await {
        Ok(p) => p,
        Err(err) => {
            tracing::warn!(error = %err, "failed to create org.freedesktop.DBus proxy");
            service.set_connection(None);
            service.set_dbus_ownership(false, None);
            return;
        }
    };

    let mut owner_stream = match dbus_proxy
        .receive_name_owner_changed_with_args(&[(0, NOTIFICATIONS_BUS_NAME)])
        .await
    {
        Ok(stream) => stream,
        Err(err) => {
            tracing::debug!(
                error = %err,
                "failed to subscribe to NameOwnerChanged for notifications"
            );
            service.set_connection(None);
            service.set_dbus_ownership(false, None);
            return;
        }
    };

    let _ = try_claim_bus_name(conn, &dbus_proxy, service).await;

    let my_unique = conn.unique_name().map(ToString::to_string);

    while running.load(Ordering::Acquire) {
        let Some(signal) = owner_stream.next().await else {
            break;
        };
        let Ok(args) = signal.args() else {
            continue;
        };
        if args.name().as_str() != NOTIFICATIONS_BUS_NAME {
            continue;
        }
        let new_owner = args.new_owner().as_ref().map(|u| u.as_str());
        if let Some(owner) = new_owner.filter(|name| !name.is_empty()) {
            service.set_dbus_ownership(my_unique.as_deref() == Some(owner), Some(owner.to_owned()));
        } else {
            let _ = try_claim_bus_name(conn, &dbus_proxy, service).await;
        }
    }

    service.set_connection(None);
    service.set_dbus_ownership(false, None);
}
