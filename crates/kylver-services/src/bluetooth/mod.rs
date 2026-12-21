// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use zbus::Connection;
use zbus::zvariant::OwnedValue;

use crate::ServiceError;

mod monitor;
mod ops;
mod state;
#[cfg(test)]
mod tests;

pub use ops::{DeviceCommand, DeviceOpOutcome};
pub use state::{BluetoothState, StateUpdateKind, parse_managed_objects};

pub const BLUEZ_BUS_NAME: &str = "org.bluez";
pub const BLUEZ_ROOT_PATH: &str = "/";
pub const BLUEZ_ADAPTER_INTERFACE: &str = "org.bluez.Adapter1";
pub const BLUEZ_DEVICE_INTERFACE: &str = "org.bluez.Device1";
pub const BLUEZ_BATTERY_INTERFACE: &str = "org.bluez.Battery1";
pub const DBUS_PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BluetoothAdapter {
    pub path: String,
    pub alias: String,
    pub powered: bool,
    pub discovering: bool,
    pub discoverable: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BluetoothDevice {
    pub path: String,
    pub address: String,
    pub name: String,
    pub alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub paired: bool,
    pub trusted: bool,
    pub connected: bool,
    pub blocked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rssi: Option<i16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_pct: Option<u8>,
}

impl BluetoothDevice {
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BluetoothSnapshot {
    pub available: bool,
    pub adapters: Vec<BluetoothAdapter>,
    pub devices: Vec<BluetoothDevice>,
}

impl BluetoothSnapshot {
    #[must_use]
    pub fn default_adapter(&self) -> Option<&BluetoothAdapter> {
        self.adapters.first()
    }
}

pub type InterfaceProperties = HashMap<String, OwnedValue>;
pub type ManagedObjectMap = HashMap<String, HashMap<String, InterfaceProperties>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BluetoothTimeouts {
    pub connect_timeout: Duration,
    pub query_timeout: Duration,
    pub control_timeout: Duration,
    pub device_timeout: Duration,
    pub signal_debounce: Duration,
    pub signal_max_delay: Duration,
    pub resync_retry_delay: Duration,
}

impl Default for BluetoothTimeouts {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(3),
            query_timeout: Duration::from_secs(4),
            control_timeout: Duration::from_secs(4),
            device_timeout: Duration::from_secs(8),
            signal_debounce: Duration::from_millis(120),
            signal_max_delay: Duration::from_millis(250),
            resync_retry_delay: Duration::from_millis(250),
        }
    }
}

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

#[must_use]
pub fn adapter_path_for_device(device_path: &str) -> Option<String> {
    let (parent, leaf) = device_path.rsplit_once('/')?;
    if parent.is_empty() || !leaf.starts_with("dev_") {
        return None;
    }
    Some(parent.to_owned())
}

pub(crate) fn normalize_address(addr: &str) -> String {
    addr.trim().to_ascii_uppercase()
}

struct BluetoothServiceInner {
    snapshot: RwLock<BluetoothSnapshot>,
    connection: Mutex<Option<Connection>>,
    stopped: AtomicBool,
    stop_notify: Notify,
    timeouts: BluetoothTimeouts,
    in_flight: Mutex<ops::InFlightOps>,
    device_queues: Mutex<ops::DeviceQueueMap>,
}

#[derive(Clone)]
pub struct BluetoothService {
    inner: Arc<BluetoothServiceInner>,
}

impl BluetoothService {
    #[must_use]
    pub fn offline() -> Self {
        Self::with_timeouts(BluetoothTimeouts::default())
    }

    #[must_use]
    pub fn with_timeouts(timeouts: BluetoothTimeouts) -> Self {
        Self {
            inner: Arc::new(BluetoothServiceInner {
                snapshot: RwLock::new(BluetoothSnapshot::default()),
                connection: Mutex::new(None),
                stopped: AtomicBool::new(false),
                stop_notify: Notify::new(),
                timeouts,
                in_flight: Mutex::new(ops::InFlightOps::default()),
                device_queues: Mutex::new(ops::DeviceQueueMap::default()),
            }),
        }
    }

    #[must_use]
    pub fn timeouts(&self) -> BluetoothTimeouts {
        self.inner.timeouts
    }

    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    #[must_use]
    pub fn snapshot(&self) -> BluetoothSnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn set_snapshot(&self, snapshot: BluetoothSnapshot) {
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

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
            monitor::run_dbus_monitor(service, running, on_change).await;
        })
    }

    pub fn stop(&self) {
        self.inner.stopped.store(true, Ordering::Release);
        self.inner.stop_notify.notify_waiters();
        self.inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        self.reset_in_flight();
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
}
