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
use zbus::zvariant::{OwnedValue, Value};

use super::images::{RawImageData, validate_image_data_header};
use super::store::{IncomingNotification, NotificationCloseReason};
use super::{NotificationService, NotificationUrgency};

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

/// Parsed Freedesktop v1.2 hint values extracted from a `Notify` `a{sv}` dictionary.
#[derive(Clone, Debug, Default)]
pub struct ParsedDbusHints {
    /// Notification urgency (`0 = Low`, `1 = Normal`, `2 = Critical`).
    pub urgency: NotificationUrgency,
    /// Optional numeric progress/OSD value hint (`0..=100`).
    pub value: Option<i32>,
    /// Optional replacement stack/sync tag (`x-canonical-private-synchronous`).
    pub sync_tag: Option<String>,
    /// Whether the notification should bypass persistent history.
    pub transient: bool,
    /// Whether invoking an action leaves the toast open.
    pub resident: bool,
    /// Optional `.desktop` entry identifier for the sending app.
    pub desktop_entry: Option<String>,
    /// Optional Freedesktop notification category (e.g. `"im.received"`).
    pub category: Option<String>,
    /// Whether action keys should also be interpreted as icon names.
    pub action_icons: bool,
    /// Optional inline raw `(iiibiiay)` pixel image data.
    pub image_data: Option<RawImageData>,
    /// Optional local `image-path` / `file://` URI or icon name.
    pub image_path: Option<String>,
    /// Optional sender UNIX PID.
    pub sender_pid: Option<u32>,
    /// Optional Freedesktop sound theme event name.
    pub sound_name: Option<String>,
    /// Optional local sound file path.
    pub sound_file: Option<String>,
    /// Whether sound playback is explicitly suppressed for this notification.
    pub suppress_sound: bool,
}

fn unwrap_value<'a>(mut val: &'a Value<'a>) -> &'a Value<'a> {
    while let Value::Value(inner) = val {
        val = inner;
    }
    val
}

fn hint_str(hints: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    let val = hints.get(key)?;
    if let Value::Str(s) = unwrap_value(val) {
        return Some(s.as_str().to_owned());
    }
    None
}

fn hint_bool(hints: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    let val = hints.get(key)?;
    match unwrap_value(val) {
        Value::Bool(b) => Some(*b),
        Value::U8(v) => Some(*v != 0),
        Value::I32(v) => Some(*v != 0),
        Value::U32(v) => Some(*v != 0),
        _ => None,
    }
}

fn hint_u8(hints: &HashMap<String, OwnedValue>, key: &str) -> Option<u8> {
    let val = hints.get(key)?;
    match unwrap_value(val) {
        Value::U8(v) => Some(*v),
        Value::I32(v) => u8::try_from(*v).ok(),
        Value::U32(v) => u8::try_from(*v).ok(),
        _ => None,
    }
}

fn hint_i32(hints: &HashMap<String, OwnedValue>, key: &str) -> Option<i32> {
    let val = hints.get(key)?;
    match unwrap_value(val) {
        Value::I32(v) => Some(*v),
        Value::U32(v) => i32::try_from(*v).ok(),
        Value::U8(v) => Some(i32::from(*v)),
        Value::I16(v) => Some(i32::from(*v)),
        Value::U16(v) => Some(i32::from(*v)),
        Value::I64(v) => i32::try_from(*v).ok(),
        Value::U64(v) => i32::try_from(*v).ok(),
        Value::F64(v) if v.is_finite() => {
            let rounded = v.round();
            if (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&rounded) {
                Some(rounded as i32)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn hint_u32(hints: &HashMap<String, OwnedValue>, key: &str) -> Option<u32> {
    let val = hints.get(key)?;
    match unwrap_value(val) {
        Value::U32(v) => Some(*v),
        Value::I32(v) => u32::try_from(*v).ok(),
        Value::I64(v) => u32::try_from(*v).ok(),
        Value::U64(v) => u32::try_from(*v).ok(),
        _ => None,
    }
}

/// Parses a Freedesktop `(iiibiiay)` image-data variant, validating dimensions, bit depth,
/// channels, rowstride, and byte length **before** allocating or iterating the byte array.
#[must_use]
pub fn parse_image_data_value(val: &OwnedValue) -> Option<RawImageData> {
    let inner = unwrap_value(val);
    let Value::Structure(s) = inner else {
        return None;
    };
    let fields = s.fields();
    if fields.len() != 7 {
        return None;
    }
    let width = i32::try_from(&fields[0]).ok()?;
    let height = i32::try_from(&fields[1]).ok()?;
    let rowstride = i32::try_from(&fields[2]).ok()?;
    let has_alpha = bool::try_from(&fields[3]).ok()?;
    let bits_per_sample = i32::try_from(&fields[4]).ok()?;
    let channels = i32::try_from(&fields[5]).ok()?;

    let Value::Array(arr) = unwrap_value(&fields[6]) else {
        return None;
    };
    let _hdr = validate_image_data_header(
        width,
        height,
        rowstride,
        has_alpha,
        bits_per_sample,
        channels,
        arr.len(),
    )?;
    let mut data = Vec::with_capacity(arr.len());
    for elem in arr.iter() {
        let byte = u8::try_from(elem).ok()?;
        data.push(byte);
    }

    Some(RawImageData {
        width,
        height,
        rowstride,
        has_alpha,
        bits_per_sample,
        channels,
        data,
    })
}

/// Extracts all standard Freedesktop v1.2 hints from a `Notify` `hints` map.
#[must_use]
pub fn parse_dbus_hints(hints: &HashMap<String, OwnedValue>) -> ParsedDbusHints {
    let urgency = hint_u8(hints, "urgency")
        .map(NotificationUrgency::from_dbus_byte)
        .unwrap_or(NotificationUrgency::Normal);
    let value = hint_i32(hints, "value");
    let sync_tag = hint_str(hints, "x-canonical-private-synchronous")
        .or_else(|| hint_str(hints, "synchronous"))
        .or_else(|| hint_str(hints, "x-dunst-stack-tag"));
    let transient = hint_bool(hints, "transient").unwrap_or(false);
    let resident = hint_bool(hints, "resident").unwrap_or(false);
    let desktop_entry = hint_str(hints, "desktop-entry");
    let category = hint_str(hints, "category");
    let action_icons = hint_bool(hints, "action-icons").unwrap_or(false);

    let image_data = ["image-data", "image_data", "icon_data"]
        .into_iter()
        .find_map(|key| hints.get(key).and_then(parse_image_data_value));
    let image_path = hint_str(hints, "image-path").or_else(|| hint_str(hints, "image_path"));
    let sender_pid = hint_u32(hints, "sender-pid");
    let sound_name = hint_str(hints, "sound-name");
    let sound_file = hint_str(hints, "sound-file");
    let suppress_sound = hint_bool(hints, "suppress-sound").unwrap_or(false);

    ParsedDbusHints {
        urgency,
        value,
        sync_tag,
        transient,
        resident,
        desktop_entry,
        category,
        action_icons,
        image_data,
        image_path,
        sender_pid,
        sound_name,
        sound_file,
        suppress_sound,
    }
}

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

pub(crate) async fn run_dbus_server(
    service: NotificationService,
    running: Arc<AtomicBool>,
    explicit_conn: Option<Connection>,
) {
    if explicit_conn.is_none() && notifications_dbus_disabled_by_env() {
        tracing::info!(
            "KYLVER_DISABLE_NOTIFICATIONS set; skipping org.freedesktop.Notifications claim"
        );
        service.set_dbus_ownership(false, None);
        return;
    }

    let conn = match explicit_conn {
        Some(c) => c,
        None => match Connection::session().await {
            Ok(c) => c,
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    "session D-Bus unavailable; notification daemon offline"
                );
                service.set_dbus_ownership(false, None);
                return;
            }
        },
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

    let dbus_proxy = match DBusProxy::new(&conn).await {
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

    let _ = try_claim_bus_name(&conn, &dbus_proxy, &service).await;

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
        let new_owner = args.new_owner().as_ref().map(|u| u.as_str().to_owned());
        match new_owner.as_deref() {
            None | Some("") => {
                let _ = try_claim_bus_name(&conn, &dbus_proxy, &service).await;
            }
            Some(owner) if my_unique.as_deref() == Some(owner) => {
                service.set_dbus_ownership(true, Some(owner.to_owned()));
            }
            Some(other) => {
                service.set_dbus_ownership(false, Some(other.to_owned()));
            }
        }
    }

    service.set_connection(None);
    service.set_dbus_ownership(false, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned<T>(val: T) -> OwnedValue
    where
        Value<'static>: From<T>,
    {
        OwnedValue::try_from(Value::from(val)).expect("owned value")
    }

    fn valid_image_value(pixel: [u8; 4]) -> OwnedValue {
        owned((1_i32, 1_i32, 4_i32, true, 8_i32, 4_i32, pixel.to_vec()))
    }

    fn invalid_header_image_value() -> OwnedValue {
        // Oversized dimensions with empty payload fails header validation.
        owned((
            4096_i32,
            4096_i32,
            4096_i32 * 4,
            true,
            8_i32,
            4_i32,
            Vec::<u8>::new(),
        ))
    }

    #[test]
    fn image_data_falls_back_when_higher_priority_hint_is_malformed() {
        // Wrong D-Bus variant type in `image-data` falls back to valid `image_data`.
        let mut hints = HashMap::new();
        hints.insert("image-data".to_owned(), owned("not-an-image"));
        hints.insert(
            "image_data".to_owned(),
            valid_image_value([10, 20, 30, 255]),
        );
        hints.insert("icon_data".to_owned(), valid_image_value([99, 99, 99, 255]));
        let parsed = parse_dbus_hints(&hints);
        let img = parsed.image_data.expect("fallback to image_data");
        assert_eq!(img.data, vec![10, 20, 30, 255]);

        // Structurally shaped but invalid `image-data` header also falls back to `image_data`.
        let mut hints = HashMap::new();
        hints.insert("image-data".to_owned(), invalid_header_image_value());
        hints.insert(
            "image_data".to_owned(),
            valid_image_value([11, 22, 33, 255]),
        );
        let parsed = parse_dbus_hints(&hints);
        let img = parsed.image_data.expect("fallback past invalid header");
        assert_eq!(img.data, vec![11, 22, 33, 255]);

        // Malformed `image-data` with no `image_data` falls back to valid `icon_data`.
        let mut hints = HashMap::new();
        hints.insert("image-data".to_owned(), owned(123_i32));
        hints.insert("icon_data".to_owned(), valid_image_value([40, 50, 60, 255]));
        let parsed = parse_dbus_hints(&hints);
        let img = parsed.image_data.expect("fallback to icon_data");
        assert_eq!(img.data, vec![40, 50, 60, 255]);

        // Both `image-data` and `image_data` malformed falls back to valid `icon_data`.
        let mut hints = HashMap::new();
        hints.insert("image-data".to_owned(), owned("bad"));
        hints.insert("image_data".to_owned(), invalid_header_image_value());
        hints.insert("icon_data".to_owned(), valid_image_value([70, 80, 90, 255]));
        let parsed = parse_dbus_hints(&hints);
        let img = parsed.image_data.expect("fallback past two bad hints");
        assert_eq!(img.data, vec![70, 80, 90, 255]);

        // All three malformed yields None.
        let mut hints = HashMap::new();
        hints.insert("image-data".to_owned(), owned("bad"));
        hints.insert("image_data".to_owned(), owned(0_u8));
        hints.insert("icon_data".to_owned(), invalid_header_image_value());
        assert!(parse_dbus_hints(&hints).image_data.is_none());
    }

    #[test]
    fn image_data_respects_spec_priority_when_valid() {
        let mut hints = HashMap::new();
        hints.insert("image-data".to_owned(), valid_image_value([1, 2, 3, 255]));
        hints.insert("image_data".to_owned(), valid_image_value([4, 5, 6, 255]));
        hints.insert("icon_data".to_owned(), valid_image_value([7, 8, 9, 255]));
        let parsed = parse_dbus_hints(&hints);
        let img = parsed.image_data.expect("image-data wins");
        assert_eq!(img.data, vec![1, 2, 3, 255]);

        hints.remove("image-data");
        let parsed = parse_dbus_hints(&hints);
        let img = parsed.image_data.expect("image_data wins over icon_data");
        assert_eq!(img.data, vec![4, 5, 6, 255]);
    }

    #[test]
    fn string_hint_fallbacks_skip_wrong_variant_types() {
        let mut hints = HashMap::new();
        hints.insert("image-path".to_owned(), owned(42_i32));
        hints.insert("image_path".to_owned(), owned("/tmp/fallback.png"));
        hints.insert("x-canonical-private-synchronous".to_owned(), owned(1_u32));
        hints.insert("synchronous".to_owned(), owned(false));
        hints.insert("x-dunst-stack-tag".to_owned(), owned("volume"));

        let parsed = parse_dbus_hints(&hints);
        assert_eq!(parsed.image_path.as_deref(), Some("/tmp/fallback.png"));
        assert_eq!(parsed.sync_tag.as_deref(), Some("volume"));
    }

    #[test]
    fn hint_i32_rejects_non_finite_and_out_of_range_values() {
        let rejected_f64s = [
            1e20_f64,
            -1e20_f64,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::from(i32::MAX) + 1.0,
            f64::from(i32::MIN) - 1.0,
            f64::from(i32::MAX) + 0.5,
            f64::from(i32::MIN) - 0.5,
        ];
        for v in rejected_f64s {
            let mut hints = HashMap::new();
            hints.insert("value".to_owned(), owned(v));
            assert_eq!(
                parse_dbus_hints(&hints).value,
                None,
                "expected f64 {v:?} to be rejected"
            );
        }

        let rejected_ints: Vec<OwnedValue> = vec![
            owned(i64::MAX),
            owned(i64::MIN),
            owned(i64::from(i32::MAX) + 1),
            owned(i64::from(i32::MIN) - 1),
            owned(u64::MAX),
            owned(u32::MAX),
            owned(u32::try_from(i32::MAX).expect("i32::MAX fits in u32") + 1),
        ];
        for val in rejected_ints {
            let mut hints = HashMap::new();
            hints.insert("value".to_owned(), val);
            assert_eq!(parse_dbus_hints(&hints).value, None);
        }
    }

    #[test]
    fn hint_i32_accepts_valid_in_range_floats_and_integers() {
        let valid_f64s = [
            (0.0_f64, 0_i32),
            (-0.0_f64, 0_i32),
            (42.0_f64, 42_i32),
            (-7.0_f64, -7_i32),
            (42.6_f64, 43_i32),
            (-7.4_f64, -7_i32),
            (f64::from(i32::MIN), i32::MIN),
            (f64::from(i32::MAX), i32::MAX),
        ];
        for (input, expected) in valid_f64s {
            let mut hints = HashMap::new();
            hints.insert("value".to_owned(), owned(input));
            assert_eq!(
                parse_dbus_hints(&hints).value,
                Some(expected),
                "expected f64 {input:?} to parse as {expected}"
            );
        }

        let valid_ints: Vec<(OwnedValue, i32)> = vec![
            (owned(i32::MIN), i32::MIN),
            (owned(i32::MAX), i32::MAX),
            (owned(0_u8), 0),
            (owned(255_u8), 255),
            (owned(-12_i16), -12),
            (owned(512_u16), 512),
            (owned(100_u32), 100),
            (owned(i64::from(i32::MIN)), i32::MIN),
            (owned(i64::from(i32::MAX)), i32::MAX),
            (
                owned(u64::try_from(i32::MAX).expect("i32::MAX fits in u64")),
                i32::MAX,
            ),
        ];
        for (val, expected) in valid_ints {
            let mut hints = HashMap::new();
            hints.insert("value".to_owned(), val);
            assert_eq!(parse_dbus_hints(&hints).value, Some(expected));
        }
    }
}
