// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::{Stream, StreamExt};
use tokio::time::Instant;
use zbus::fdo::{DBusProxy, NameOwnerChangedStream, ObjectManagerProxy};
use zbus::message::Type as MessageType;
use zbus::proxy::CacheProperties;
use zbus::{Connection, MatchRule, MessageStream};

use super::state::{
    BluetoothState, StateUpdateKind, convert_added_interfaces, convert_zbus_managed_objects,
};
use super::{
    BLUEZ_BUS_NAME, BLUEZ_ROOT_PATH, BluetoothService, BluetoothSnapshot,
    DBUS_PROPERTIES_INTERFACE, InterfaceProperties, ManagedObjectMap,
};

const MAX_RESYNC_RETRIES: u8 = 3;

#[derive(Debug)]
pub(super) enum MonitorEvent {
    OwnerChanged {
        online: bool,
    },
    InterfacesAdded {
        path: String,
        interfaces: HashMap<String, InterfaceProperties>,
    },
    InterfacesRemoved {
        path: String,
        interfaces: Vec<String>,
    },
    PropertiesChanged {
        path: String,
        interface: String,
        changed: InterfaceProperties,
        invalidated: Vec<String>,
    },
}

#[derive(Default)]
struct CoalesceState {
    dirty: bool,
    flush_at: Option<Instant>,
    max_at: Option<Instant>,
}

impl CoalesceState {
    fn schedule(&mut self, now: Instant, debounce: Duration, max_delay: Duration) {
        self.dirty = true;
        let max_deadline = *self.max_at.get_or_insert(now + max_delay);
        self.flush_at = Some((now + debounce).min(max_deadline));
    }

    fn clear(&mut self) {
        self.dirty = false;
        self.flush_at = None;
        self.max_at = None;
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.dirty.then_some(self.flush_at).flatten()
    }
}

struct MonitorDriver<'a> {
    service: &'a BluetoothService,
    on_change: &'a Arc<dyn Fn(BluetoothSnapshot) + Send + Sync>,
    state: BluetoothState,
    coalesce: CoalesceState,
    retry_attempts_left: u8,
    retry_at: Option<Instant>,
}

impl<'a> MonitorDriver<'a> {
    fn new(
        service: &'a BluetoothService,
        on_change: &'a Arc<dyn Fn(BluetoothSnapshot) + Send + Sync>,
        initial: Option<ManagedObjectMap>,
    ) -> Self {
        let state = match initial {
            Some(objs) => BluetoothState::from_managed_objects(&objs, true),
            None => BluetoothState::default(),
        };
        Self {
            service,
            on_change,
            state,
            coalesce: CoalesceState::default(),
            retry_attempts_left: 0,
            retry_at: None,
        }
    }

    fn publish_now(&mut self) {
        self.coalesce.clear();
        self.service
            .publish_if_changed(&self.state.snapshot(), self.on_change);
    }

    fn handle_disconnect(&mut self) {
        self.coalesce.clear();
        self.retry_attempts_left = 0;
        self.retry_at = None;
        self.service.reset_in_flight();
        self.state.clear_offline();
        self.service
            .publish_if_changed(&self.state.snapshot(), self.on_change);
    }

    fn handle_stream_closed(&mut self) {
        self.coalesce.clear();
        self.service.reset_in_flight();
        if self.state.clear_offline() {
            self.service
                .publish_if_changed(&self.state.snapshot(), self.on_change);
        }
    }

    fn apply_resync(&mut self, fetched: Option<ManagedObjectMap>, initial_attempt: bool) {
        let retry_delay = self.service.inner.timeouts.resync_retry_delay;
        if let Some(objs) = fetched {
            self.state = BluetoothState::from_managed_objects(&objs, true);
            self.retry_attempts_left = 0;
            self.retry_at = None;
            self.publish_now();
            return;
        }
        if initial_attempt {
            self.state.clear_offline();
            self.retry_attempts_left = MAX_RESYNC_RETRIES;
            self.retry_at = Some(Instant::now() + retry_delay);
            self.publish_now();
        } else if self.retry_attempts_left > 0 {
            self.retry_attempts_left -= 1;
            self.retry_at = Some(Instant::now() + retry_delay);
        }
    }

    fn handle_incremental(&mut self, ev: MonitorEvent) {
        if self.retry_at.is_some() || !self.state.is_available() {
            // Defer incremental updates while offline or waiting for a full resync snapshot so we
            // never publish `available: false` alongside partially populated adapters/devices.
            return;
        }
        let kind = apply_incremental_event(&mut self.state, ev);
        let timeouts = self.service.inner.timeouts;
        match kind {
            StateUpdateKind::NoChange => {}
            StateUpdateKind::Immediate => self.publish_now(),
            StateUpdateKind::Deferred => {
                if timeouts.signal_debounce.is_zero() {
                    self.publish_now();
                } else {
                    self.coalesce.schedule(
                        Instant::now(),
                        timeouts.signal_debounce,
                        timeouts.signal_max_delay,
                    );
                }
            }
        }
    }
}

pub(super) async fn run_dbus_monitor(
    service: BluetoothService,
    running: Arc<AtomicBool>,
    on_change: Arc<dyn Fn(BluetoothSnapshot) + Send + Sync>,
) {
    let is_active =
        || running.load(Ordering::Acquire) && !service.inner.stopped.load(Ordering::Acquire);
    if !is_active() {
        return;
    }

    let connect_timeout = service.inner.timeouts.connect_timeout;
    let conn = match tokio::time::timeout(connect_timeout, Connection::system()).await {
        Ok(Ok(c)) => c,
        Ok(Err(err)) => {
            tracing::debug!(error = %err, "system D-Bus unavailable; Bluetooth service offline");
            return;
        }
        Err(_) => {
            tracing::warn!("system D-Bus connection timed out; Bluetooth service offline");
            return;
        }
    };
    if !is_active() {
        return;
    }
    *service
        .inner
        .connection
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(conn.clone());

    watch_bluez(&service, &conn, &is_active, &on_change).await;
    service
        .inner
        .connection
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    service.reset_in_flight();
}

async fn watch_bluez(
    service: &BluetoothService,
    conn: &Connection,
    is_active: &impl Fn() -> bool,
    on_change: &Arc<dyn Fn(BluetoothSnapshot) + Send + Sync>,
) {
    let setup_timeout = service.inner.timeouts.connect_timeout;
    let Some(mut streams) = subscribe_dbus_streams(conn, setup_timeout).await else {
        return;
    };
    let obj_mgr = streams.obj_mgr.clone();
    let query_timeout = service.inner.timeouts.query_timeout;

    let event_stream = futures_util::stream::unfold(&mut streams, |s| async move {
        let ev = s.next_event().await?;
        Some((ev, s))
    });
    tokio::pin!(event_stream);

    drive_monitor_loop(
        service,
        event_stream,
        || {
            let mgr = obj_mgr.clone();
            async move { fetch_managed_objects(&mgr, query_timeout).await }
        },
        || is_bluez_owned(conn, query_timeout),
        is_active,
        on_change,
    )
    .await;
}

struct DbusStreams {
    obj_mgr: ObjectManagerProxy<'static>,
    owner_stream: Option<NameOwnerChangedStream>,
    added_stream: Option<zbus::fdo::InterfacesAddedStream>,
    removed_stream: Option<zbus::fdo::InterfacesRemovedStream>,
    props_stream: Option<MessageStream>,
}

impl DbusStreams {
    fn has_active_stream(&self) -> bool {
        self.owner_stream.is_some()
            || self.added_stream.is_some()
            || self.removed_stream.is_some()
            || self.props_stream.is_some()
    }

    async fn next_event(&mut self) -> Option<MonitorEvent> {
        while self.has_active_stream() {
            let ev = tokio::select! {
                owner = next_opt_stream(&mut self.owner_stream) => owner.as_ref().and_then(parse_owner_signal),
                added = next_opt_stream(&mut self.added_stream) => added.as_ref().and_then(parse_added_signal),
                removed = next_opt_stream(&mut self.removed_stream) => removed.as_ref().and_then(parse_removed_signal),
                msg = next_opt_stream(&mut self.props_stream) => msg.and_then(Result::ok).as_ref().and_then(parse_property_signal),
            };
            if let Some(event) = ev {
                return Some(event);
            }
        }
        None
    }
}

async fn next_opt_stream<S: Stream + Unpin>(stream: &mut Option<S>) -> Option<S::Item> {
    let Some(active) = stream else {
        return std::future::pending().await;
    };
    let item = active.next().await;
    if item.is_none() {
        *stream = None;
    }
    item
}

async fn subscribe_dbus_streams(conn: &Connection, timeout: Duration) -> Option<DbusStreams> {
    let owner_stream = match tokio::time::timeout(timeout, subscribe_owner_changes(conn)).await {
        Ok(Ok(stream)) => Some(stream),
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "failed to subscribe to BlueZ NameOwnerChanged signals");
            None
        }
        Err(_) => {
            tracing::warn!(
                timeout_ms = timeout.as_millis(),
                "timed out subscribing to BlueZ NameOwnerChanged signals"
            );
            None
        }
    };
    let obj_mgr = tokio::time::timeout(timeout, build_object_manager(conn))
        .await
        .ok()
        .flatten()?;
    let added_stream = tokio::time::timeout(timeout, obj_mgr.receive_interfaces_added())
        .await
        .ok()
        .and_then(Result::ok);
    let removed_stream = tokio::time::timeout(timeout, obj_mgr.receive_interfaces_removed())
        .await
        .ok()
        .and_then(Result::ok);
    let props_stream = tokio::time::timeout(timeout, subscribe_property_signals(conn))
        .await
        .ok()
        .flatten();
    Some(DbusStreams {
        obj_mgr,
        owner_stream,
        added_stream,
        removed_stream,
        props_stream,
    })
}

async fn subscribe_owner_changes(conn: &Connection) -> Result<NameOwnerChangedStream, zbus::Error> {
    let dbus = DBusProxy::builder(conn)
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    dbus.receive_name_owner_changed_with_args(&[(0, BLUEZ_BUS_NAME)])
        .await
}

async fn is_bluez_owned(conn: &Connection, timeout: Duration) -> bool {
    let Ok(name) = zbus::names::BusName::try_from(BLUEZ_BUS_NAME) else {
        return false;
    };
    tokio::time::timeout(timeout, async {
        let dbus = DBusProxy::builder(conn)
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        dbus.name_has_owner(name).await
    })
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or(false)
}

async fn build_object_manager(conn: &Connection) -> Option<ObjectManagerProxy<'static>> {
    ObjectManagerProxy::builder(conn)
        .destination(BLUEZ_BUS_NAME)
        .and_then(|b| b.path(BLUEZ_ROOT_PATH))
        .ok()?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .ok()
}

async fn subscribe_property_signals(conn: &Connection) -> Option<MessageStream> {
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender(BLUEZ_BUS_NAME)
        .and_then(|b| b.interface(DBUS_PROPERTIES_INTERFACE))
        .and_then(|b| b.member("PropertiesChanged"))
        .ok()?
        .build();
    MessageStream::for_match_rule(rule, conn, None).await.ok()
}

async fn fetch_managed_objects(
    obj_mgr: &ObjectManagerProxy<'_>,
    timeout: Duration,
) -> Option<ManagedObjectMap> {
    match tokio::time::timeout(timeout, obj_mgr.get_managed_objects()).await {
        Ok(Ok(objs)) => Some(convert_zbus_managed_objects(objs)),
        Ok(Err(err)) => {
            tracing::debug!(error = %err, "BlueZ GetManagedObjects failed");
            None
        }
        Err(_) => {
            tracing::warn!(
                timeout_ms = timeout.as_millis(),
                "BlueZ GetManagedObjects timed out"
            );
            None
        }
    }
}

fn parse_owner_signal(sig: &zbus::fdo::NameOwnerChanged) -> Option<MonitorEvent> {
    let args = sig.args().ok()?;
    if args.name().as_str() != BLUEZ_BUS_NAME {
        return None;
    }
    let online = args.new_owner().as_ref().is_some_and(|o| !o.is_empty());
    Some(MonitorEvent::OwnerChanged { online })
}

fn parse_added_signal(sig: &zbus::fdo::InterfacesAdded) -> Option<MonitorEvent> {
    let args = sig.args().ok()?;
    Some(MonitorEvent::InterfacesAdded {
        path: args.object_path.as_str().to_owned(),
        interfaces: convert_added_interfaces(args.interfaces_and_properties),
    })
}

fn parse_removed_signal(sig: &zbus::fdo::InterfacesRemoved) -> Option<MonitorEvent> {
    let args = sig.args().ok()?;
    Some(MonitorEvent::InterfacesRemoved {
        path: args.object_path.as_str().to_owned(),
        interfaces: args
            .interfaces
            .iter()
            .map(|i| i.as_str().to_owned())
            .collect(),
    })
}

fn parse_property_signal(msg: &zbus::Message) -> Option<MonitorEvent> {
    let header = msg.header();
    let path = header.path()?.as_str().to_owned();
    let (interface, changed, invalidated) = msg
        .body()
        .deserialize::<(String, InterfaceProperties, Vec<String>)>()
        .ok()?;
    Some(MonitorEvent::PropertiesChanged {
        path,
        interface,
        changed,
        invalidated,
    })
}

async fn fetch_or_stop<T, Fut>(
    service: &BluetoothService,
    is_active: &impl Fn() -> bool,
    fut: Fut,
) -> Option<T>
where
    Fut: Future<Output = T>,
{
    let stop_fut = service.inner.stop_notify.notified();
    tokio::pin!(stop_fut);
    stop_fut.as_mut().enable();
    if !is_active() {
        return None;
    }
    tokio::select! {
        biased;
        () = &mut stop_fut => None,
        res = fut => is_active().then_some(res),
    }
}

pub(super) async fn drive_monitor_loop<S, F, Fut, O, OFut>(
    service: &BluetoothService,
    mut events: S,
    mut fetch_objects: F,
    mut is_daemon_owned: O,
    is_active: &impl Fn() -> bool,
    on_change: &Arc<dyn Fn(BluetoothSnapshot) + Send + Sync>,
) where
    S: Stream<Item = MonitorEvent> + Unpin,
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<ManagedObjectMap>>,
    O: FnMut() -> OFut,
    OFut: Future<Output = bool>,
{
    let Some(initial) = fetch_or_stop(service, is_active, fetch_objects()).await else {
        return;
    };
    let initial_failed = initial.is_none();
    let mut driver = MonitorDriver::new(service, on_change, initial);
    if initial_failed {
        let Some(owned) = fetch_or_stop(service, is_active, is_daemon_owned()).await else {
            return;
        };
        if owned {
            driver.apply_resync(None, true);
        } else {
            driver.publish_now();
        }
    } else {
        driver.publish_now();
    }

    while is_active() {
        let stop_fut = service.inner.stop_notify.notified();
        tokio::pin!(stop_fut);
        stop_fut.as_mut().enable();
        if !is_active() {
            break;
        }

        let flush_deadline = driver.coalesce.next_deadline();
        let retry_deadline = driver.retry_at;
        tokio::select! {
            biased;
            () = &mut stop_fut => break,
            () = sleep_until_opt(flush_deadline), if flush_deadline.is_some() => {
                driver.publish_now();
            }
            () = sleep_until_opt(retry_deadline), if retry_deadline.is_some() => {
                driver.retry_at = None;
                let Some(fetched) = fetch_or_stop(service, is_active, fetch_objects()).await else {
                    break;
                };
                driver.apply_resync(fetched, false);
            }
            ev = events.next() => {
                if !handle_monitor_event(&mut driver, ev, &mut fetch_objects, is_active).await {
                    break;
                }
            }
        }
    }
}

async fn handle_monitor_event<F, Fut>(
    driver: &mut MonitorDriver<'_>,
    ev: Option<MonitorEvent>,
    fetch_objects: &mut F,
    is_active: &impl Fn() -> bool,
) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<ManagedObjectMap>>,
{
    let Some(ev) = ev else {
        driver.handle_stream_closed();
        return false;
    };
    match ev {
        MonitorEvent::OwnerChanged { online: false } => driver.handle_disconnect(),
        MonitorEvent::OwnerChanged { online: true } => {
            driver.coalesce.clear();
            driver.service.reset_in_flight();
            let Some(fetched) = fetch_or_stop(driver.service, is_active, fetch_objects()).await
            else {
                return false;
            };
            driver.apply_resync(fetched, true);
        }
        incremental => driver.handle_incremental(incremental),
    }
    true
}

fn apply_incremental_event(state: &mut BluetoothState, ev: MonitorEvent) -> StateUpdateKind {
    match ev {
        MonitorEvent::InterfacesAdded { path, interfaces } => {
            state.apply_interfaces_added_kind(&path, &interfaces)
        }
        MonitorEvent::InterfacesRemoved { path, interfaces } => {
            state.apply_interfaces_removed_kind(&path, &interfaces)
        }
        MonitorEvent::PropertiesChanged {
            path,
            interface,
            changed,
            invalidated,
        } => state.apply_properties_changed_kind(&path, &interface, &changed, &invalidated),
        MonitorEvent::OwnerChanged { .. } => StateUpdateKind::NoChange,
    }
}

async fn sleep_until_opt(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}
