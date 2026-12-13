//! Reactive BlueZ (`org.bluez`) Bluetooth service over the system D-Bus using `zbus`.
//!
//! Uses `org.freedesktop.DBus.ObjectManager::GetManagedObjects` for initial state and subscribes
//! reactively to `InterfacesAdded`, `InterfacesRemoved`, and `PropertiesChanged` with zero polling.

use std::cmp::Ordering as CmpOrdering;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use zbus::fdo::{ObjectManagerProxy, PropertiesProxy};
use zbus::message::Type as MessageType;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream, Proxy};

use crate::ServiceError;

/// BlueZ well-known D-Bus service name.
pub const BLUEZ_BUS_NAME: &str = "org.bluez";
/// BlueZ root ObjectManager path.
pub const BLUEZ_ROOT_PATH: &str = "/";
/// BlueZ adapter D-Bus interface name.
pub const BLUEZ_ADAPTER_INTERFACE: &str = "org.bluez.Adapter1";
/// BlueZ device D-Bus interface name.
pub const BLUEZ_DEVICE_INTERFACE: &str = "org.bluez.Device1";
/// BlueZ battery D-Bus interface name.
pub const BLUEZ_BATTERY_INTERFACE: &str = "org.bluez.Battery1";
/// Standard D-Bus Properties interface name.
pub const DBUS_PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";

/// BlueZ adapter (`org.bluez.Adapter1`) state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BluetoothAdapter {
    /// D-Bus object path (e.g. `"/org/bluez/hci0"`).
    pub path: String,
    /// Human-readable adapter alias.
    pub alias: String,
    /// Whether the Bluetooth radio is powered on.
    pub powered: bool,
    /// Whether active device discovery is running.
    pub discovering: bool,
    /// Whether this adapter is discoverable by nearby peers.
    pub discoverable: bool,
}

/// BlueZ device (`org.bluez.Device1` + optional `org.bluez.Battery1`) state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BluetoothDevice {
    /// D-Bus object path (e.g. `"/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF"`).
    pub path: String,
    /// Uppercase Bluetooth MAC address (`XX:XX:XX:XX:XX:XX`).
    pub address: String,
    /// Remote advertised device name.
    pub name: String,
    /// User-facing device alias (falls back to `name` in BlueZ).
    pub alias: String,
    /// Optional freedesktop device icon name (e.g. `"audio-headphones"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Whether this device is paired.
    pub paired: bool,
    /// Whether this device is trusted.
    pub trusted: bool,
    /// Whether this device is currently connected.
    pub connected: bool,
    /// Whether this device is blocked.
    pub blocked: bool,
    /// Received signal strength indicator in dBm, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rssi: Option<i16>,
    /// Reported battery percentage (`0..=100`) from `org.bluez.Battery1`, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_pct: Option<u8>,
}

impl BluetoothDevice {
    /// Returns the preferred human-readable label (`alias`, then `name`, then `address`).
    #[must_use]
    pub fn display_name(&self) -> &str {
        if !self.alias.trim().is_empty() {
            &self.alias
        } else if !self.name.trim().is_empty() {
            &self.name
        } else {
            &self.address
        }
    }

    /// Sorting tier: `0` = connected, `1` = paired/trusted, `2` = discovered/available.
    #[must_use]
    pub const fn sort_tier(&self) -> u8 {
        if self.connected {
            0
        } else if self.paired || self.trusted {
            1
        } else {
            2
        }
    }
}

/// Aggregated BlueZ snapshot exposed to shell panels and indicators.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BluetoothSnapshot {
    /// Whether `org.bluez` is reachable on system D-Bus.
    pub available: bool,
    /// Discovered local Bluetooth adapters.
    pub adapters: Vec<BluetoothAdapter>,
    /// Discovered, paired, and connected Bluetooth devices (canonically sorted).
    pub devices: Vec<BluetoothDevice>,
}

impl BluetoothSnapshot {
    /// Returns the default (first sorted) adapter, if any.
    #[must_use]
    pub fn default_adapter(&self) -> Option<&BluetoothAdapter> {
        self.adapters.first()
    }
}

/// Property map for a single BlueZ D-Bus interface (`property_name -> value`).
pub type InterfaceProperties = HashMap<String, OwnedValue>;

/// Managed-object map (`object_path -> interface_name -> property_map`).
pub type ManagedObjectMap = HashMap<String, HashMap<String, InterfaceProperties>>;

/// Pure in-memory BlueZ object graph that handles initial `GetManagedObjects` loading and
/// incremental `InterfacesAdded` / `InterfacesRemoved` / `PropertiesChanged` updates.
#[derive(Clone, Debug, Default)]
pub struct BluetoothState {
    available: bool,
    adapters: BTreeMap<String, BluetoothAdapter>,
    devices: BTreeMap<String, BluetoothDevice>,
    batteries: BTreeMap<String, u8>,
}

impl BluetoothState {
    /// Parses a complete `GetManagedObjects` response into a fresh [`BluetoothState`].
    #[must_use]
    pub fn from_managed_objects(objects: &ManagedObjectMap, available: bool) -> Self {
        let mut state = Self {
            available,
            adapters: BTreeMap::new(),
            devices: BTreeMap::new(),
            batteries: BTreeMap::new(),
        };
        for (path, ifaces) in objects {
            state.apply_interfaces_added(path, ifaces);
        }
        state
    }

    /// Applies an `org.freedesktop.DBus.ObjectManager.InterfacesAdded` delta.
    pub fn apply_interfaces_added(
        &mut self,
        path: &str,
        interfaces: &HashMap<String, InterfaceProperties>,
    ) {
        if let Some(props) = interfaces.get(BLUEZ_ADAPTER_INTERFACE) {
            let entry = self
                .adapters
                .entry(path.to_owned())
                .or_insert_with(|| BluetoothAdapter {
                    path: path.to_owned(),
                    ..BluetoothAdapter::default()
                });
            apply_adapter_props(entry, props);
        }
        if let Some(props) = interfaces.get(BLUEZ_BATTERY_INTERFACE)
            && let Some(pct) = prop_u8(props, "Percentage")
        {
            self.batteries.insert(path.to_owned(), pct);
            if let Some(dev) = self.devices.get_mut(path) {
                dev.battery_pct = Some(pct);
            }
        }
        if let Some(props) = interfaces.get(BLUEZ_DEVICE_INTERFACE) {
            let battery_pct = self.batteries.get(path).copied();
            let entry = self
                .devices
                .entry(path.to_owned())
                .or_insert_with(|| BluetoothDevice {
                    path: path.to_owned(),
                    battery_pct,
                    ..BluetoothDevice::default()
                });
            apply_device_props(entry, props);
            if entry.battery_pct.is_none() {
                entry.battery_pct = battery_pct;
            }
        }
    }

    /// Applies an `org.freedesktop.DBus.ObjectManager.InterfacesRemoved` delta.
    pub fn apply_interfaces_removed(&mut self, path: &str, interfaces: &[String]) {
        for iface in interfaces {
            match iface.as_str() {
                BLUEZ_ADAPTER_INTERFACE => {
                    self.adapters.remove(path);
                }
                BLUEZ_DEVICE_INTERFACE => {
                    self.devices.remove(path);
                }
                BLUEZ_BATTERY_INTERFACE => {
                    self.batteries.remove(path);
                    if let Some(dev) = self.devices.get_mut(path) {
                        dev.battery_pct = None;
                    }
                }
                _ => {}
            }
        }
    }

    /// Applies an `org.freedesktop.DBus.Properties.PropertiesChanged` delta for `path` & `interface`.
    pub fn apply_properties_changed(
        &mut self,
        path: &str,
        interface: &str,
        changed: &InterfaceProperties,
        invalidated: &[String],
    ) -> bool {
        match interface {
            BLUEZ_ADAPTER_INTERFACE => {
                if let Some(adapter) = self.adapters.get_mut(path) {
                    apply_adapter_props(adapter, changed);
                    true
                } else {
                    false
                }
            }
            BLUEZ_DEVICE_INTERFACE => {
                if let Some(device) = self.devices.get_mut(path) {
                    apply_device_props(device, changed);
                    for inv in invalidated {
                        if inv == "RSSI" {
                            device.rssi = None;
                        }
                    }
                    true
                } else {
                    false
                }
            }
            BLUEZ_BATTERY_INTERFACE => {
                if let Some(pct) = prop_u8(changed, "Percentage") {
                    self.batteries.insert(path.to_owned(), pct);
                    if let Some(device) = self.devices.get_mut(path) {
                        device.battery_pct = Some(pct);
                    }
                    return true;
                }
                if invalidated.iter().any(|k| k == "Percentage") {
                    self.batteries.remove(path);
                    if let Some(device) = self.devices.get_mut(path) {
                        device.battery_pct = None;
                    }
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// Produces a canonically sorted [`BluetoothSnapshot`] (`connected` -> `paired/trusted` ->
    /// `available`, alphabetical within each tier).
    #[must_use]
    pub fn snapshot(&self) -> BluetoothSnapshot {
        let adapters: Vec<BluetoothAdapter> = self.adapters.values().cloned().collect();
        let mut devices: Vec<BluetoothDevice> = self.devices.values().cloned().collect();
        devices.sort_by(compare_devices);
        BluetoothSnapshot {
            available: self.available,
            adapters,
            devices,
        }
    }
}

/// Parses a BlueZ `GetManagedObjects` map directly into a sorted [`BluetoothSnapshot`].
#[must_use]
pub fn parse_managed_objects(objects: &ManagedObjectMap, available: bool) -> BluetoothSnapshot {
    BluetoothState::from_managed_objects(objects, available).snapshot()
}

fn compare_devices(a: &BluetoothDevice, b: &BluetoothDevice) -> CmpOrdering {
    a.sort_tier()
        .cmp(&b.sort_tier())
        .then_with(|| {
            a.display_name()
                .to_ascii_lowercase()
                .cmp(&b.display_name().to_ascii_lowercase())
        })
        .then_with(|| a.address.cmp(&b.address))
        .then_with(|| a.path.cmp(&b.path))
}

fn apply_adapter_props(adapter: &mut BluetoothAdapter, props: &InterfaceProperties) {
    if let Some(v) = prop_str(props, "Alias") {
        adapter.alias = v;
    } else if adapter.alias.is_empty()
        && let Some(v) = prop_str(props, "Name")
    {
        adapter.alias = v;
    }
    if let Some(v) = prop_bool(props, "Powered") {
        adapter.powered = v;
    }
    if let Some(v) = prop_bool(props, "Discovering") {
        adapter.discovering = v;
    }
    if let Some(v) = prop_bool(props, "Discoverable") {
        adapter.discoverable = v;
    }
}

fn apply_device_props(device: &mut BluetoothDevice, props: &InterfaceProperties) {
    if let Some(v) = prop_str(props, "Address") {
        device.address = v;
    }
    if let Some(v) = prop_str(props, "Name") {
        device.name = v;
    }
    if let Some(v) = prop_str(props, "Alias") {
        device.alias = v;
    }
    if let Some(v) = prop_str(props, "Icon") {
        device.icon = if v.is_empty() { None } else { Some(v) };
    }
    if let Some(v) = prop_bool(props, "Paired") {
        device.paired = v;
    }
    if let Some(v) = prop_bool(props, "Trusted") {
        device.trusted = v;
    }
    if let Some(v) = prop_bool(props, "Connected") {
        device.connected = v;
    }
    if let Some(v) = prop_bool(props, "Blocked") {
        device.blocked = v;
    }
    if let Some(v) = prop_i16(props, "RSSI") {
        device.rssi = Some(v);
    }
}

fn prop_str(props: &InterfaceProperties, key: &str) -> Option<String> {
    props
        .get(key)
        .and_then(|v| String::try_from(v.clone()).ok())
}

fn prop_bool(props: &InterfaceProperties, key: &str) -> Option<bool> {
    props.get(key).and_then(|v| bool::try_from(v).ok())
}

fn prop_u8(props: &InterfaceProperties, key: &str) -> Option<u8> {
    props.get(key).and_then(|v| u8::try_from(v).ok())
}

fn prop_i16(props: &InterfaceProperties, key: &str) -> Option<i16> {
    props.get(key).and_then(|v| i16::try_from(v).ok())
}

fn normalize_address(addr: &str) -> String {
    addr.trim().to_ascii_uppercase()
}

/// Validates and normalizes a Bluetooth MAC address strictly as `XX:XX:XX:XX:XX:XX` (six
/// colon-separated two-hex-digit octets).
///
/// # Errors
/// Returns [`ServiceError::InvalidArgs`] if `address` is malformed.
pub fn validate_bluetooth_address(address: &str) -> Result<String, ServiceError> {
    let trimmed = address.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() != 17 {
        return Err(ServiceError::InvalidArgs(format!(
            "invalid Bluetooth MAC address (expected XX:XX:XX:XX:XX:XX): {address}"
        )));
    }
    for (idx, &b) in bytes.iter().enumerate() {
        let valid = if idx % 3 == 2 {
            b == b':'
        } else {
            b.is_ascii_hexdigit()
        };
        if !valid {
            return Err(ServiceError::InvalidArgs(format!(
                "invalid Bluetooth MAC address (expected XX:XX:XX:XX:XX:XX): {address}"
            )));
        }
    }
    Ok(trimmed.to_ascii_uppercase())
}

/// Derives the owning adapter object path from a BlueZ device object path
/// (e.g. `/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF` -> `/org/bluez/hci0`).
#[must_use]
pub fn adapter_path_for_device(device_path: &str) -> Option<String> {
    let (parent, leaf) = device_path.rsplit_once('/')?;
    if parent.is_empty() || !leaf.starts_with("dev_") {
        return None;
    }
    Some(parent.to_owned())
}

struct BluetoothServiceInner {
    snapshot: RwLock<BluetoothSnapshot>,
    connection: Mutex<Option<Connection>>,
    stopped: AtomicBool,
    stop_notify: Notify,
}

/// Reactive BlueZ (`org.bluez`) service handle.
#[derive(Clone)]
pub struct BluetoothService {
    inner: Arc<BluetoothServiceInner>,
}

impl BluetoothService {
    /// Creates an offline [`BluetoothService`] without opening the system D-Bus.
    #[must_use]
    pub fn offline() -> Self {
        Self {
            inner: Arc::new(BluetoothServiceInner {
                snapshot: RwLock::new(BluetoothSnapshot::default()),
                connection: Mutex::new(None),
                stopped: AtomicBool::new(false),
                stop_notify: Notify::new(),
            }),
        }
    }

    /// Returns a cloned copy of the latest [`BluetoothSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> BluetoothSnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replaces the in-memory snapshot directly (useful for headless tests).
    pub fn set_snapshot(&self, snapshot: BluetoothSnapshot) {
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

    /// Starts the reactive BlueZ D-Bus monitor on `rt` (zero polling). Degrades gracefully when
    /// the system bus or `org.bluez` is unavailable.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(BluetoothSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        self.inner.stopped.store(false, Ordering::Release);
        let service = self.clone();
        let on_change: Arc<dyn Fn(BluetoothSnapshot) + Send + Sync> = Arc::new(on_change);

        rt.spawn(async move {
            let is_active = || {
                running.load(Ordering::Acquire) && !service.inner.stopped.load(Ordering::Acquire)
            };

            if !is_active() {
                return;
            }
            let conn = match Connection::system().await {
                Ok(c) => c,
                Err(err) => {
                    tracing::debug!(error = %err, "system D-Bus unavailable; Bluetooth service offline");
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

            let obj_mgr = match ObjectManagerProxy::builder(&conn)
                .destination(BLUEZ_BUS_NAME)
                .and_then(|b| b.path(BLUEZ_ROOT_PATH))
            {
                Ok(builder) => match builder.build().await {
                    Ok(proxy) => proxy,
                    Err(err) => {
                        tracing::debug!(error = %err, "BlueZ ObjectManager proxy build failed");
                        return;
                    }
                },
                Err(err) => {
                    tracing::debug!(error = %err, "BlueZ ObjectManager builder failed");
                    return;
                }
            };

            let Ok(mut added_stream) = obj_mgr.receive_interfaces_added().await else {
                return;
            };
            let Ok(mut removed_stream) = obj_mgr.receive_interfaces_removed().await else {
                return;
            };
            let props_rule = match MatchRule::builder()
                .msg_type(MessageType::Signal)
                .sender(BLUEZ_BUS_NAME)
                .and_then(|b| b.interface(DBUS_PROPERTIES_INTERFACE))
                .and_then(|b| b.member("PropertiesChanged"))
            {
                Ok(builder) => builder.build(),
                Err(err) => {
                    tracing::debug!(error = %err, "BlueZ PropertiesChanged rule failed");
                    return;
                }
            };
            let Ok(mut props_stream) = MessageStream::for_match_rule(props_rule, &conn, None).await
            else {
                return;
            };

            let initial_objects = match obj_mgr.get_managed_objects().await {
                Ok(objs) => convert_zbus_managed_objects(objs),
                Err(err) => {
                    tracing::debug!(error = %err, "BlueZ GetManagedObjects failed; staying offline");
                    return;
                }
            };
            if !is_active() {
                return;
            }

            let mut state = BluetoothState::from_managed_objects(&initial_objects, true);
            service.publish_if_changed(&state.snapshot(), &on_change);

            while is_active() {
                let stop_fut = service.inner.stop_notify.notified();
                tokio::pin!(stop_fut);
                stop_fut.as_mut().enable();
                if !is_active() {
                    break;
                }
                tokio::select! {
                    () = &mut stop_fut => break,
                    maybe_added = added_stream.next() => {
                        let Some(sig) = maybe_added else { break };
                        if let Ok(args) = sig.args() {
                            let path = args.object_path.as_str().to_owned();
                            let converted = convert_added_interfaces(args.interfaces_and_properties);
                            state.apply_interfaces_added(&path, &converted);
                            service.publish_if_changed(&state.snapshot(), &on_change);
                        }
                    }
                    maybe_removed = removed_stream.next() => {
                        let Some(sig) = maybe_removed else { break };
                        if let Ok(args) = sig.args() {
                            let path = args.object_path.as_str().to_owned();
                            let ifaces: Vec<String> = args
                                .interfaces
                                .iter()
                                .map(|i| i.as_str().to_owned())
                                .collect();
                            state.apply_interfaces_removed(&path, &ifaces);
                            service.publish_if_changed(&state.snapshot(), &on_change);
                        }
                    }
                    maybe_prop = props_stream.next() => {
                        let Some(msg_res) = maybe_prop else { break };
                        let Ok(msg) = msg_res else { continue };
                        let Some(path) = msg.header().path().map(|p| p.as_str().to_owned()) else {
                            continue;
                        };
                        if let Ok((iface, changed, invalidated)) = msg
                            .body()
                            .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                            && state.apply_properties_changed(&path, &iface, &changed, &invalidated)
                        {
                            service.publish_if_changed(&state.snapshot(), &on_change);
                        }
                    }
                }
            }
        })
    }

    /// Signals the reactive monitor loop to stop and clears the cached D-Bus connection.
    pub fn stop(&self) {
        self.inner.stopped.store(true, Ordering::Release);
        self.inner.stop_notify.notify_waiters();
        self.inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }

    /// Powers the default Bluetooth adapter on or off (`org.bluez.Adapter1.Powered`).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if disconnected or no adapter is present.
    pub async fn set_powered(&self, powered: bool) -> Result<(), ServiceError> {
        let conn = self.require_connection()?;
        let adapter_path = self.default_adapter_path()?;
        let props = PropertiesProxy::builder(&conn)
            .destination(BLUEZ_BUS_NAME)
            .and_then(|b| b.path(adapter_path.as_str()))
            .map_err(|e| ServiceError::Dbus(format!("invalid adapter path: {e}")))?
            .build()
            .await
            .map_err(|e| ServiceError::Dbus(format!("adapter properties proxy failed: {e}")))?;

        let iface = zbus::names::InterfaceName::try_from(BLUEZ_ADAPTER_INTERFACE)
            .map_err(|e| ServiceError::Dbus(format!("invalid BlueZ interface: {e}")))?;
        props
            .set(iface, "Powered", Value::from(powered))
            .await
            .map_err(|e| ServiceError::Dbus(format!("failed to set Adapter1.Powered: {e}")))
    }

    /// Sets whether the default Bluetooth adapter is discoverable by nearby devices
    /// (`org.bluez.Adapter1.Discoverable`).
    ///
    /// When running offline (no active system D-Bus connection), updates the default adapter's
    /// `discoverable` flag optimistically in the in-memory snapshot.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if no Bluetooth adapter is present or BlueZ rejects the property
    /// write.
    pub async fn set_discoverable(&self, discoverable: bool) -> Result<(), ServiceError> {
        let adapter_path = self.default_adapter_path()?;
        let conn = self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        if let Some(conn) = conn {
            let props = PropertiesProxy::builder(&conn)
                .destination(BLUEZ_BUS_NAME)
                .and_then(|b| b.path(adapter_path.as_str()))
                .map_err(|e| ServiceError::Dbus(format!("invalid adapter path: {e}")))?
                .build()
                .await
                .map_err(|e| ServiceError::Dbus(format!("adapter properties proxy failed: {e}")))?;

            let iface = zbus::names::InterfaceName::try_from(BLUEZ_ADAPTER_INTERFACE)
                .map_err(|e| ServiceError::Dbus(format!("invalid BlueZ interface: {e}")))?;
            props
                .set(iface, "Discoverable", Value::from(discoverable))
                .await
                .map_err(|e| {
                    ServiceError::Dbus(format!("failed to set Adapter1.Discoverable: {e}"))
                })?;
        }

        let mut guard = self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(adapter) = guard.adapters.iter_mut().find(|a| a.path == adapter_path) {
            adapter.discoverable = discoverable;
        }
        Ok(())
    }

    /// Starts or stops Bluetooth discovery on the default adapter (`StartDiscovery` / `StopDiscovery`).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if disconnected, no adapter exists, or BlueZ rejects the call.
    pub async fn set_discovery(&self, discovering: bool) -> Result<(), ServiceError> {
        let conn = self.require_connection()?;
        let adapter_path = self.default_adapter_path()?;
        let proxy = Proxy::new(
            &conn,
            BLUEZ_BUS_NAME,
            adapter_path.as_str(),
            BLUEZ_ADAPTER_INTERFACE,
        )
        .await
        .map_err(|e| ServiceError::Dbus(format!("adapter proxy failed: {e}")))?;

        let method = if discovering {
            "StartDiscovery"
        } else {
            "StopDiscovery"
        };
        match proxy.call_method(method, &()).await {
            Ok(_) => Ok(()),
            Err(err) => {
                let msg = err.to_string();
                if discovering && msg.contains("InProgress") {
                    return Ok(());
                }
                if !discovering && msg.contains("No discovery started") {
                    return Ok(());
                }
                Err(ServiceError::Dbus(format!("{method} failed: {err}")))
            }
        }
    }

    /// Connects to a Bluetooth device by MAC `address` (`org.bluez.Device1::Connect`).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the device is unknown or BlueZ fails to connect.
    pub async fn connect(&self, address: &str) -> Result<(), ServiceError> {
        self.call_device_method(address, "Connect").await
    }

    /// Disconnects a Bluetooth device by MAC `address` (`org.bluez.Device1::Disconnect`).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the device is unknown or BlueZ fails to disconnect.
    pub async fn disconnect(&self, address: &str) -> Result<(), ServiceError> {
        self.call_device_method(address, "Disconnect").await
    }

    /// Pairs a Bluetooth device by MAC `address` (`org.bluez.Device1::Pair`).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the device is unknown or BlueZ fails to pair.
    pub async fn pair(&self, address: &str) -> Result<(), ServiceError> {
        self.call_device_method(address, "Pair").await
    }

    /// Removes (forgets) a Bluetooth device by MAC `address` (`org.bluez.Adapter1::RemoveDevice`).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the device or adapter is unknown or BlueZ fails to remove it.
    pub async fn remove(&self, address: &str) -> Result<(), ServiceError> {
        let normalized = validate_bluetooth_address(address)?;
        let conn = self.require_connection()?;
        let device_path = self.device_path_by_address(&normalized)?;
        let adapter_path = adapter_path_for_device(&device_path)
            .or_else(|| self.default_adapter_path().ok())
            .ok_or_else(|| ServiceError::Dbus("no Bluetooth adapter available".to_owned()))?;
        let obj_path = ObjectPath::try_from(device_path.as_str())
            .map_err(|e| ServiceError::InvalidArgs(format!("invalid device path: {e}")))?;

        let proxy = Proxy::new(
            &conn,
            BLUEZ_BUS_NAME,
            adapter_path.as_str(),
            BLUEZ_ADAPTER_INTERFACE,
        )
        .await
        .map_err(|e| ServiceError::Dbus(format!("adapter proxy failed: {e}")))?;
        proxy
            .call_method("RemoveDevice", &(obj_path,))
            .await
            .map_err(|e| ServiceError::Dbus(format!("RemoveDevice failed: {e}")))?;
        Ok(())
    }

    /// Marks a Bluetooth device as trusted or untrusted (`org.bluez.Device1.Trusted`).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the device is unknown or BlueZ rejects the property write.
    pub async fn set_trusted(&self, address: &str, trusted: bool) -> Result<(), ServiceError> {
        let normalized = validate_bluetooth_address(address)?;
        let conn = self.require_connection()?;
        let device_path = self.device_path_by_address(&normalized)?;
        let props = PropertiesProxy::builder(&conn)
            .destination(BLUEZ_BUS_NAME)
            .and_then(|b| b.path(device_path.as_str()))
            .map_err(|e| ServiceError::Dbus(format!("invalid device path: {e}")))?
            .build()
            .await
            .map_err(|e| ServiceError::Dbus(format!("device properties proxy failed: {e}")))?;

        let iface = zbus::names::InterfaceName::try_from(BLUEZ_DEVICE_INTERFACE)
            .map_err(|e| ServiceError::Dbus(format!("invalid BlueZ interface: {e}")))?;
        props
            .set(iface, "Trusted", Value::from(trusted))
            .await
            .map_err(|e| ServiceError::Dbus(format!("failed to set Device1.Trusted: {e}")))
    }

    fn publish_if_changed(
        &self,
        next: &BluetoothSnapshot,
        on_change: &Arc<dyn Fn(BluetoothSnapshot) + Send + Sync>,
    ) {
        let changed = {
            let mut guard = self
                .inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *guard != *next {
                *guard = next.clone();
                true
            } else {
                false
            }
        };
        if changed {
            on_change(next.clone());
        }
    }

    fn require_connection(&self) -> Result<Connection, ServiceError> {
        self.inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or_else(|| ServiceError::Dbus("Bluetooth service is offline".to_owned()))
    }

    fn default_adapter_path(&self) -> Result<String, ServiceError> {
        let snap = self.snapshot();
        snap.default_adapter()
            .map(|a| a.path.clone())
            .ok_or_else(|| ServiceError::Dbus("no Bluetooth adapter available".to_owned()))
    }

    fn device_path_by_address(&self, address: &str) -> Result<String, ServiceError> {
        let needle = validate_bluetooth_address(address)?;
        let snap = self.snapshot();
        snap.devices
            .iter()
            .find(|d| normalize_address(&d.address) == needle)
            .map(|d| d.path.clone())
            .ok_or_else(|| {
                ServiceError::InvalidArgs(format!("unknown Bluetooth device: {address}"))
            })
    }

    async fn call_device_method(&self, address: &str, method: &str) -> Result<(), ServiceError> {
        let normalized = validate_bluetooth_address(address)?;
        let conn = self.require_connection()?;
        let device_path = self.device_path_by_address(&normalized)?;
        let proxy = Proxy::new(
            &conn,
            BLUEZ_BUS_NAME,
            device_path.as_str(),
            BLUEZ_DEVICE_INTERFACE,
        )
        .await
        .map_err(|e| ServiceError::Dbus(format!("device proxy failed: {e}")))?;
        proxy
            .call_method(method, &())
            .await
            .map_err(|e| ServiceError::Dbus(format!("Device1.{method} failed: {e}")))?;
        Ok(())
    }
}

fn convert_zbus_managed_objects(objects: zbus::fdo::ManagedObjects) -> ManagedObjectMap {
    let mut out = HashMap::with_capacity(objects.len());
    for (path, ifaces) in objects {
        let mut iface_map = HashMap::with_capacity(ifaces.len());
        for (iface_name, props) in ifaces {
            iface_map.insert(iface_name.as_str().to_owned(), props);
        }
        out.insert(path.as_str().to_owned(), iface_map);
    }
    out
}

fn convert_added_interfaces(
    ifaces: HashMap<zbus::names::InterfaceName<'_>, HashMap<&str, Value<'_>>>,
) -> HashMap<String, InterfaceProperties> {
    let mut out = HashMap::with_capacity(ifaces.len());
    for (iface_name, props) in ifaces {
        let mut prop_map = HashMap::with_capacity(props.len());
        for (key, value) in props {
            if let Ok(owned) = OwnedValue::try_from(value) {
                prop_map.insert(key.to_owned(), owned);
            }
        }
        out.insert(iface_name.as_str().to_owned(), prop_map);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(val: impl Into<Value<'static>>) -> OwnedValue {
        OwnedValue::try_from(val.into()).expect("owned value")
    }

    #[test]
    fn parses_bluez_objects_sorts_tiers_and_applies_incremental_deltas() {
        let mut objects: ManagedObjectMap = HashMap::new();

        let mut adapter_props = HashMap::new();
        adapter_props.insert("Alias".to_owned(), owned("kylver-bt"));
        adapter_props.insert("Powered".to_owned(), owned(true));
        let mut adapter_ifaces = HashMap::new();
        adapter_ifaces.insert(BLUEZ_ADAPTER_INTERFACE.to_owned(), adapter_props);
        objects.insert("/org/bluez/hci0".to_owned(), adapter_ifaces);

        let mut dev1_props = HashMap::new();
        dev1_props.insert("Address".to_owned(), owned("AA:BB:CC:DD:EE:01"));
        dev1_props.insert("Alias".to_owned(), owned("Zeta Earbuds"));
        dev1_props.insert("Paired".to_owned(), owned(true));
        dev1_props.insert("Connected".to_owned(), owned(false));
        let mut dev1_ifaces = HashMap::new();
        dev1_ifaces.insert(BLUEZ_DEVICE_INTERFACE.to_owned(), dev1_props);
        objects.insert(
            "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_01".to_owned(),
            dev1_ifaces,
        );

        let mut dev2_props = HashMap::new();
        dev2_props.insert("Address".to_owned(), owned("AA:BB:CC:DD:EE:02"));
        dev2_props.insert("Alias".to_owned(), owned("Alpha Headphones"));
        dev2_props.insert("Paired".to_owned(), owned(true));
        dev2_props.insert("Connected".to_owned(), owned(true));
        let mut bat2_props = HashMap::new();
        bat2_props.insert("Percentage".to_owned(), owned(85u8));
        let mut dev2_ifaces = HashMap::new();
        dev2_ifaces.insert(BLUEZ_DEVICE_INTERFACE.to_owned(), dev2_props);
        dev2_ifaces.insert(BLUEZ_BATTERY_INTERFACE.to_owned(), bat2_props);
        objects.insert(
            "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_02".to_owned(),
            dev2_ifaces,
        );

        let mut state = BluetoothState::from_managed_objects(&objects, true);
        let snap = state.snapshot();
        assert!(snap.available);
        assert_eq!(snap.adapters.len(), 1);
        assert_eq!(snap.devices.len(), 2);
        // Connected device sorts ahead of paired-only device.
        assert_eq!(snap.devices[0].alias, "Alpha Headphones");
        assert_eq!(snap.devices[0].battery_pct, Some(85));
        assert_eq!(snap.devices[1].alias, "Zeta Earbuds");

        // Property change updates battery percentage cleanly.
        let mut delta = HashMap::new();
        delta.insert("Percentage".to_owned(), owned(72u8));
        assert!(state.apply_properties_changed(
            "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_02",
            BLUEZ_BATTERY_INTERFACE,
            &delta,
            &[],
        ));
        assert_eq!(state.snapshot().devices[0].battery_pct, Some(72));
    }

    #[test]
    fn validates_bluetooth_mac_addresses_and_adapter_paths() {
        assert_eq!(
            validate_bluetooth_address("aa:bb:cc:dd:ee:ff").expect("valid"),
            "AA:BB:CC:DD:EE:FF"
        );
        assert!(validate_bluetooth_address("not-a-mac").is_err());
        assert!(validate_bluetooth_address("GG:BB:CC:DD:EE:FF").is_err());
        assert_eq!(
            adapter_path_for_device("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF").as_deref(),
            Some("/org/bluez/hci0")
        );
        assert_eq!(adapter_path_for_device("/org/bluez/hci0"), None);
    }

    #[tokio::test]
    async fn set_discoverable_updates_offline_snapshot_and_rejects_missing_adapter() {
        let bt = BluetoothService::offline();
        let err = bt
            .set_discoverable(true)
            .await
            .expect_err("offline BluetoothService with no adapter must fail");
        assert!(matches!(err, ServiceError::Dbus(_)));

        bt.set_snapshot(BluetoothSnapshot {
            available: true,
            adapters: vec![BluetoothAdapter {
                path: "/org/bluez/hci0".to_owned(),
                alias: "kylver-bt".to_owned(),
                powered: true,
                discovering: false,
                discoverable: false,
            }],
            devices: Vec::new(),
        });

        bt.set_discoverable(true)
            .await
            .expect("offline set_discoverable(true) must succeed");
        assert!(
            bt.snapshot()
                .default_adapter()
                .expect("adapter")
                .discoverable
        );

        bt.set_discoverable(false)
            .await
            .expect("offline set_discoverable(false) must succeed");
        assert!(
            !bt.snapshot()
                .default_adapter()
                .expect("adapter")
                .discoverable
        );
    }
}
