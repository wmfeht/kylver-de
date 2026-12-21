// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
#[cfg(test)]
use std::sync::Mutex;
use std::time::Duration;

use tokio::runtime::Handle;
use tokio::sync::mpsc;
use zbus::fdo::PropertiesProxy;
use zbus::proxy::CacheProperties;
use zbus::zvariant::{ObjectPath, Value};
use zbus::{Connection, Proxy};

use crate::ServiceError;

use super::{
    BLUEZ_ADAPTER_INTERFACE, BLUEZ_BUS_NAME, BLUEZ_DEVICE_INTERFACE, BluetoothService,
    BluetoothServiceInner, adapter_path_for_device, normalize_address, validate_bluetooth_address,
};

const DEVICE_QUEUE_CAPACITY: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceCommand {
    Connect,
    Disconnect,
    Pair,
    Remove,
    SetTrusted(bool),
}

impl DeviceCommand {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Connect => "Device1.Connect",
            Self::Disconnect => "Device1.Disconnect",
            Self::Pair => "Device1.Pair",
            Self::Remove => "Adapter1.RemoveDevice",
            Self::SetTrusted(_) => "Device1.Trusted",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OpSlot {
    AdapterPower,
    AdapterDiscovery,
    AdapterDiscoverable,
    Device(String),
}

#[derive(Default)]
pub(super) struct InFlightOps {
    generation: u64,
    adapter_power: bool,
    adapter_discovery: bool,
    adapter_discoverable: bool,
    devices: HashMap<String, DeviceCommand>,
}

impl InFlightOps {
    pub(super) fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.adapter_power = false;
        self.adapter_discovery = false;
        self.adapter_discoverable = false;
        self.devices.clear();
    }

    fn try_acquire(&mut self, slot: &OpSlot, cmd: Option<DeviceCommand>) -> Result<u64, String> {
        match slot {
            OpSlot::AdapterPower => {
                if self.adapter_power {
                    return Err("Bluetooth power change already in progress".to_owned());
                }
                self.adapter_power = true;
            }
            OpSlot::AdapterDiscovery => {
                if self.adapter_discovery {
                    return Err("Bluetooth discovery change already in progress".to_owned());
                }
                self.adapter_discovery = true;
            }
            OpSlot::AdapterDiscoverable => {
                if self.adapter_discoverable {
                    return Err("Bluetooth discoverable change already in progress".to_owned());
                }
                self.adapter_discoverable = true;
            }
            OpSlot::Device(addr) => {
                if let Some(existing) = self.devices.get(addr) {
                    return Err(format!(
                        "{} already in progress for device {addr}",
                        existing.label()
                    ));
                }
                self.devices
                    .insert(addr.clone(), cmd.unwrap_or(DeviceCommand::Connect));
            }
        }
        Ok(self.generation)
    }

    fn release(&mut self, slot: &OpSlot, generation: u64) {
        if self.generation != generation {
            return;
        }
        match slot {
            OpSlot::AdapterPower => self.adapter_power = false,
            OpSlot::AdapterDiscovery => self.adapter_discovery = false,
            OpSlot::AdapterDiscoverable => self.adapter_discoverable = false,
            OpSlot::Device(addr) => {
                self.devices.remove(addr);
            }
        }
    }
}

struct OpGuard {
    inner: Arc<BluetoothServiceInner>,
    slot: OpSlot,
    generation: u64,
}

impl Drop for OpGuard {
    fn drop(&mut self) {
        let mut ops = self
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ops.release(&self.slot, self.generation);
    }
}

#[derive(Debug)]
pub enum DeviceOpOutcome {
    Completed,
    Skipped(String),
    Failed(ServiceError),
}

impl DeviceOpOutcome {
    fn from_result(res: Result<(), ServiceError>) -> Self {
        match res {
            Ok(()) => Self::Completed,
            Err(err) => Self::Failed(err),
        }
    }
}

pub(super) struct QueuedDeviceOp {
    command: DeviceCommand,
    on_done: Box<dyn FnOnce(DeviceOpOutcome) + Send>,
}

struct DeviceQueueEntry {
    id: u64,
    tx: mpsc::Sender<QueuedDeviceOp>,
}

#[derive(Default)]
pub(super) struct DeviceQueueMap {
    next_id: u64,
    entries: HashMap<String, DeviceQueueEntry>,
}

impl DeviceQueueMap {
    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    fn allocate_and_insert(&mut self, address: String, tx: mpsc::Sender<QueuedDeviceOp>) -> u64 {
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        self.entries.insert(address, DeviceQueueEntry { id, tx });
        id
    }

    fn remove_if_id(&mut self, address: &str, id: u64) {
        if self.entries.get(address).is_some_and(|e| e.id == id) {
            self.entries.remove(address);
        }
    }

    fn enqueue(
        &mut self,
        address: &str,
        item: QueuedDeviceOp,
    ) -> Result<Option<(u64, mpsc::Receiver<QueuedDeviceOp>)>, ServiceError> {
        let item = match self.entries.get(address) {
            Some(entry) => match entry.tx.try_send(item) {
                Ok(()) => return Ok(None),
                Err(mpsc::error::TrySendError::Full(_)) => {
                    return Err(ServiceError::Dbus(format!(
                        "too many pending Bluetooth operations for {address}"
                    )));
                }
                Err(mpsc::error::TrySendError::Closed(returned)) => returned,
            },
            None => item,
        };
        let (tx, rx) = mpsc::channel(DEVICE_QUEUE_CAPACITY);
        let _ = tx.try_send(item);
        let id = self.allocate_and_insert(address.to_owned(), tx);
        Ok(Some((id, rx)))
    }

    #[cfg(test)]
    pub(super) fn insert_for_test(
        &mut self,
        address: String,
        tx: mpsc::Sender<QueuedDeviceOp>,
    ) -> u64 {
        self.allocate_and_insert(address, tx)
    }

    #[cfg(test)]
    pub(super) fn entry_id(&self, address: &str) -> Option<u64> {
        self.entries.get(address).map(|e| e.id)
    }
}

pub(super) async fn run_timed_op<T, F>(
    timeout: Duration,
    op_name: &str,
    fut: F,
) -> Result<T, ServiceError>
where
    F: Future<Output = Result<T, ServiceError>>,
{
    match tokio::time::timeout(timeout, fut).await {
        Ok(result) => result,
        Err(_elapsed) => Err(ServiceError::Dbus(format!(
            "BlueZ {op_name} timed out after {}ms",
            timeout.as_millis()
        ))),
    }
}

fn is_adapter_op(op: &str) -> bool {
    op.starts_with("org.bluez.Adapter1")
        || op.starts_with("Adapter1.")
        || matches!(op, "StartDiscovery" | "StopDiscovery")
}

pub(super) fn classify_bluez_error_msg(op: &str, raw: &str) -> ServiceError {
    let lower = raw.to_ascii_lowercase();
    let is_rfkill = lower.contains("rfkill")
        || lower.contains("rf-kill")
        || (is_adapter_op(op) && lower.contains("org.bluez.error.blocked"));
    if is_rfkill {
        return ServiceError::Dbus(format!("Bluetooth adapter is blocked by rfkill ({op})"));
    }
    if lower.contains("notready")
        || lower.contains("not ready")
        || lower.contains("resource not ready")
    {
        return ServiceError::Dbus(format!("Bluetooth adapter is not ready ({op})"));
    }
    if lower.contains("serviceunknown") || lower.contains("namehasnoowner") {
        return ServiceError::Dbus(format!("BlueZ service unavailable ({op})"));
    }
    if lower.contains("unknownobject") {
        return ServiceError::Dbus(format!("Bluetooth object no longer exists ({op})"));
    }
    ServiceError::Dbus(format!("{op} failed: {raw}"))
}

fn classify_zbus_error(op: &str, err: &impl std::fmt::Display) -> ServiceError {
    classify_bluez_error_msg(op, &err.to_string())
}

async fn build_bluez_proxy<'a>(
    conn: &'a Connection,
    path: &'a str,
    interface: &'a str,
    timeout: Duration,
) -> Result<Proxy<'a>, ServiceError> {
    let builder = zbus::proxy::Builder::new(conn)
        .destination(BLUEZ_BUS_NAME)
        .and_then(|b| b.path(path))
        .and_then(|b| b.interface(interface))
        .map_err(|e| ServiceError::Dbus(format!("invalid BlueZ proxy target: {e}")))?
        .cache_properties(CacheProperties::No);

    run_timed_op(timeout, interface, async {
        builder
            .build()
            .await
            .map_err(|e| classify_zbus_error(interface, &e))
    })
    .await
}

async fn build_properties_proxy<'a>(
    conn: &'a Connection,
    path: &'a str,
    timeout: Duration,
) -> Result<PropertiesProxy<'a>, ServiceError> {
    let builder = PropertiesProxy::builder(conn)
        .destination(BLUEZ_BUS_NAME)
        .and_then(|b| b.path(path))
        .map_err(|e| ServiceError::Dbus(format!("invalid BlueZ object path: {e}")))?
        .cache_properties(CacheProperties::No);

    run_timed_op(timeout, "PropertiesProxy", async {
        builder
            .build()
            .await
            .map_err(|e| classify_zbus_error("PropertiesProxy", &e))
    })
    .await
}

async fn set_dbus_property(
    conn: &Connection,
    path: &str,
    interface: &str,
    property: &str,
    value: Value<'_>,
    timeout: Duration,
) -> Result<(), ServiceError> {
    let op_name = format!("{interface}.{property}");
    run_timed_op(timeout, &op_name, async {
        let props = build_properties_proxy(conn, path, timeout).await?;
        let iface = zbus::names::InterfaceName::try_from(interface)
            .map_err(|e| ServiceError::Dbus(format!("invalid BlueZ interface: {e}")))?;
        props
            .set(iface, property, value)
            .await
            .map_err(|e| classify_zbus_error(&op_name, &e))
    })
    .await
}

struct DeviceMethodCall<'a> {
    method: &'a str,
    label: &'a str,
    timeout: Duration,
    slot_cmd: Option<DeviceCommand>,
}

impl BluetoothService {
    pub(super) fn reset_in_flight(&self) {
        // Lock `in_flight` before `device_queues` everywhere to preserve lock ordering.
        let mut ops = self
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ops.reset();
        self.inner
            .device_queues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    fn current_generation(&self) -> u64 {
        self.inner
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .generation
    }

    #[must_use]
    pub fn in_flight_device_ops(&self) -> usize {
        self.inner
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .devices
            .len()
    }

    pub fn precheck_powered(&self) -> Result<(), ServiceError> {
        let _ = self.require_connection()?;
        let _ = self.default_adapter_path()?;
        Ok(())
    }

    pub fn precheck_discovery(&self, discovering: bool) -> Result<bool, ServiceError> {
        let _ = self.require_connection()?;
        let snap = self.snapshot();
        let adapter = snap
            .default_adapter()
            .ok_or_else(|| ServiceError::Dbus("no Bluetooth adapter available".to_owned()))?;
        if !adapter.powered {
            if discovering {
                return Err(ServiceError::Dbus(
                    "Bluetooth adapter is powered off".to_owned(),
                ));
            }
            return Ok(false);
        }
        Ok(true)
    }

    pub fn precheck_device(&self, address: &str) -> Result<String, ServiceError> {
        let normalized = validate_bluetooth_address(address)?;
        let _ = self.require_connection()?;
        let _ = self.device_path_by_address(&normalized)?;
        Ok(normalized)
    }

    pub async fn set_powered(&self, powered: bool) -> Result<(), ServiceError> {
        let conn = self.require_connection()?;
        let adapter_path = self.default_adapter_path()?;
        let _guard = self.acquire_slot(OpSlot::AdapterPower, None)?;
        let timeout = self.inner.timeouts.control_timeout;
        set_dbus_property(
            &conn,
            &adapter_path,
            BLUEZ_ADAPTER_INTERFACE,
            "Powered",
            Value::from(powered),
            timeout,
        )
        .await
    }

    pub async fn set_discoverable(&self, discoverable: bool) -> Result<(), ServiceError> {
        let adapter_path = self.default_adapter_path()?;
        let conn = self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        if let Some(conn) = conn {
            let _guard = self.acquire_slot(OpSlot::AdapterDiscoverable, None)?;
            let timeout = self.inner.timeouts.control_timeout;
            set_dbus_property(
                &conn,
                &adapter_path,
                BLUEZ_ADAPTER_INTERFACE,
                "Discoverable",
                Value::from(discoverable),
                timeout,
            )
            .await?;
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

    pub async fn set_discovery(&self, discovering: bool) -> Result<(), ServiceError> {
        let conn = self.require_connection()?;
        let snap = self.snapshot();
        let adapter = snap
            .default_adapter()
            .ok_or_else(|| ServiceError::Dbus("no Bluetooth adapter available".to_owned()))?;
        if !adapter.powered {
            if discovering {
                return Err(ServiceError::Dbus(
                    "Bluetooth adapter is powered off".to_owned(),
                ));
            }
            return Ok(());
        }
        let adapter_path = adapter.path.clone();
        let _guard = self.acquire_slot(OpSlot::AdapterDiscovery, None)?;
        let timeout = self.inner.timeouts.control_timeout;
        let method = if discovering {
            "StartDiscovery"
        } else {
            "StopDiscovery"
        };

        run_timed_op(timeout, method, async {
            let proxy =
                build_bluez_proxy(&conn, &adapter_path, BLUEZ_ADAPTER_INTERFACE, timeout).await?;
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
                    Err(classify_zbus_error(method, &err))
                }
            }
        })
        .await
    }

    pub async fn connect(&self, address: &str) -> Result<(), ServiceError> {
        self.call_device_method(address, DeviceCommand::Connect)
            .await
    }

    pub async fn disconnect(&self, address: &str) -> Result<(), ServiceError> {
        self.call_device_method(address, DeviceCommand::Disconnect)
            .await
    }

    pub async fn pair(&self, address: &str) -> Result<(), ServiceError> {
        self.call_device_method(address, DeviceCommand::Pair).await
    }

    pub async fn cancel_pairing(&self, address: &str) -> Result<(), ServiceError> {
        self.call_device_method_raw(
            address,
            DeviceMethodCall {
                method: "CancelPairing",
                label: "Device1.CancelPairing",
                timeout: self.inner.timeouts.control_timeout,
                slot_cmd: None,
            },
        )
        .await
    }

    pub async fn remove(&self, address: &str) -> Result<(), ServiceError> {
        let normalized = validate_bluetooth_address(address)?;
        let conn = self.require_connection()?;
        let device_path = self.device_path_by_address(&normalized)?;
        let adapter_path = adapter_path_for_device(&device_path)
            .or_else(|| self.default_adapter_path().ok())
            .ok_or_else(|| ServiceError::Dbus("no Bluetooth adapter available".to_owned()))?;
        let obj_path = ObjectPath::try_from(device_path.as_str())
            .map_err(|e| ServiceError::InvalidArgs(format!("invalid device path: {e}")))?;
        let _guard = self.acquire_slot(OpSlot::Device(normalized), Some(DeviceCommand::Remove))?;
        let timeout = self.inner.timeouts.control_timeout;

        run_timed_op(timeout, "Adapter1.RemoveDevice", async {
            let proxy =
                build_bluez_proxy(&conn, &adapter_path, BLUEZ_ADAPTER_INTERFACE, timeout).await?;
            proxy
                .call_method("RemoveDevice", &(obj_path,))
                .await
                .map_err(|e| classify_zbus_error("Adapter1.RemoveDevice", &e))?;
            Ok(())
        })
        .await
    }

    pub async fn set_trusted(&self, address: &str, trusted: bool) -> Result<(), ServiceError> {
        let normalized = validate_bluetooth_address(address)?;
        let conn = self.require_connection()?;
        let device_path = self.device_path_by_address(&normalized)?;
        let _guard = self.acquire_slot(
            OpSlot::Device(normalized),
            Some(DeviceCommand::SetTrusted(trusted)),
        )?;
        let timeout = self.inner.timeouts.control_timeout;
        set_dbus_property(
            &conn,
            &device_path,
            BLUEZ_DEVICE_INTERFACE,
            "Trusted",
            Value::from(trusted),
            timeout,
        )
        .await
    }

    pub fn enqueue_device_command(
        &self,
        rt: &Handle,
        address: &str,
        command: DeviceCommand,
        on_done: impl FnOnce(DeviceOpOutcome) + Send + 'static,
    ) -> Result<(), ServiceError> {
        let normalized = self.precheck_device(address)?;
        if command == DeviceCommand::Disconnect {
            // Disconnect bypasses the per-device serial queue so it can cancel a stalled Connect.
            let svc = self.clone();
            rt.spawn(async move {
                let outcome = DeviceOpOutcome::from_result(svc.disconnect(&normalized).await);
                on_done(outcome);
            });
            return Ok(());
        }

        let item = QueuedDeviceOp {
            command,
            on_done: Box::new(on_done),
        };
        self.push_device_queue(rt, normalized, item)
    }

    fn push_device_queue(
        &self,
        rt: &Handle,
        normalized: String,
        item: QueuedDeviceOp,
    ) -> Result<(), ServiceError> {
        let spawned = {
            let generation = self
                .inner
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .generation;
            let mut queues = self
                .inner
                .device_queues
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            queues
                .enqueue(&normalized, item)?
                .map(|(queue_id, rx)| (queue_id, generation, rx))
        };

        if let Some((queue_id, generation, rx)) = spawned {
            let svc = self.clone();
            rt.spawn(async move {
                drain_device_queue(svc, normalized, queue_id, generation, rx).await;
            });
        }
        Ok(())
    }

    pub(super) async fn execute_device_command(
        &self,
        address: &str,
        command: DeviceCommand,
    ) -> Result<(), ServiceError> {
        match command {
            DeviceCommand::Connect => self.connect(address).await,
            DeviceCommand::Disconnect => self.disconnect(address).await,
            DeviceCommand::Pair => self.pair(address).await,
            DeviceCommand::Remove => self.remove(address).await,
            DeviceCommand::SetTrusted(trusted) => self.set_trusted(address, trusted).await,
        }
    }

    async fn call_device_method(
        &self,
        address: &str,
        command: DeviceCommand,
    ) -> Result<(), ServiceError> {
        // Disconnect must stay unblocked so it can cancel an in-flight Connect/Pair.
        let (method, timeout, slot_cmd) = match command {
            DeviceCommand::Connect => {
                ("Connect", self.inner.timeouts.device_timeout, Some(command))
            }
            DeviceCommand::Pair => ("Pair", self.inner.timeouts.device_timeout, Some(command)),
            DeviceCommand::Disconnect => ("Disconnect", self.inner.timeouts.control_timeout, None),
            DeviceCommand::Remove | DeviceCommand::SetTrusted(_) => {
                return Err(ServiceError::InvalidArgs(format!(
                    "unexpected device method: {}",
                    command.label()
                )));
            }
        };
        self.call_device_method_raw(
            address,
            DeviceMethodCall {
                method,
                label: command.label(),
                timeout,
                slot_cmd,
            },
        )
        .await
    }

    async fn call_device_method_raw(
        &self,
        address: &str,
        call: DeviceMethodCall<'_>,
    ) -> Result<(), ServiceError> {
        let DeviceMethodCall {
            method,
            label,
            timeout,
            slot_cmd,
        } = call;
        let normalized = validate_bluetooth_address(address)?;
        let conn = self.require_connection()?;
        let device_path = self.device_path_by_address(&normalized)?;
        let _guard = slot_cmd
            .map(|cmd| self.acquire_slot(OpSlot::Device(normalized), Some(cmd)))
            .transpose()?;

        run_timed_op(timeout, label, async {
            let proxy =
                build_bluez_proxy(&conn, &device_path, BLUEZ_DEVICE_INTERFACE, timeout).await?;
            proxy
                .call_method(method, &())
                .await
                .map_err(|e| classify_zbus_error(label, &e))?;
            Ok(())
        })
        .await
    }

    fn acquire_slot(
        &self,
        slot: OpSlot,
        cmd: Option<DeviceCommand>,
    ) -> Result<OpGuard, ServiceError> {
        let generation = self
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .try_acquire(&slot, cmd)
            .map_err(ServiceError::Dbus)?;
        Ok(OpGuard {
            inner: Arc::clone(&self.inner),
            slot,
            generation,
        })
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

    #[cfg(test)]
    pub(super) async fn run_guarded_test_device_op<F>(
        &self,
        address: &str,
        command: DeviceCommand,
        fut: F,
    ) -> Result<(), ServiceError>
    where
        F: Future<Output = Result<(), ServiceError>>,
    {
        let normalized = validate_bluetooth_address(address)?;
        let _guard = if command == DeviceCommand::Disconnect {
            None
        } else {
            Some(self.acquire_slot(OpSlot::Device(normalized), Some(command))?)
        };
        let timeout = match command {
            DeviceCommand::Connect | DeviceCommand::Pair => self.inner.timeouts.device_timeout,
            _ => self.inner.timeouts.control_timeout,
        };
        run_timed_op(timeout, command.label(), fut).await
    }

    #[cfg(test)]
    pub(super) async fn run_unblocked_test_cancel_pairing<F>(
        &self,
        address: &str,
        fut: F,
    ) -> Result<(), ServiceError>
    where
        F: Future<Output = Result<(), ServiceError>>,
    {
        let _ = validate_bluetooth_address(address)?;
        run_timed_op(
            self.inner.timeouts.control_timeout,
            "Device1.CancelPairing",
            fut,
        )
        .await
    }
}

async fn drain_device_queue(
    service: BluetoothService,
    address: String,
    queue_id: u64,
    generation: u64,
    rx: mpsc::Receiver<QueuedDeviceOp>,
) {
    let svc = service.clone();
    drain_device_queue_with(
        service,
        address,
        queue_id,
        generation,
        rx,
        move |addr, cmd| {
            let svc = svc.clone();
            async move { svc.execute_device_command(&addr, cmd).await }
        },
    )
    .await;
}

fn cancel_remaining_ops(
    address: &str,
    first: Option<QueuedDeviceOp>,
    rx: &mut mpsc::Receiver<QueuedDeviceOp>,
) {
    let skip = |op: QueuedDeviceOp| {
        let reason = format!(
            "cancelled {} after Bluetooth session reset for {address}",
            op.command.label()
        );
        (op.on_done)(DeviceOpOutcome::Skipped(reason));
    };
    if let Some(op) = first {
        skip(op);
    }
    while let Ok(op) = rx.try_recv() {
        skip(op);
    }
}

pub(super) async fn drain_device_queue_with<F, Fut>(
    service: BluetoothService,
    address: String,
    queue_id: u64,
    generation: u64,
    mut rx: mpsc::Receiver<QueuedDeviceOp>,
    mut exec: F,
) where
    F: FnMut(String, DeviceCommand) -> Fut,
    Fut: Future<Output = Result<(), ServiceError>>,
{
    let mut pair_failed = false;
    while let Some(op) = rx.recv().await {
        if service.current_generation() != generation {
            cancel_remaining_ops(&address, Some(op), &mut rx);
            break;
        }
        let outcome = match op.command {
            DeviceCommand::SetTrusted(true) | DeviceCommand::Connect if pair_failed => {
                DeviceOpOutcome::Skipped(format!(
                    "skipped {} after pairing failed for {address}",
                    op.command.label()
                ))
            }
            cmd => {
                let res = exec(address.clone(), cmd).await;
                pair_failed = cmd == DeviceCommand::Pair && res.is_err();
                DeviceOpOutcome::from_result(res)
            }
        };
        (op.on_done)(outcome);
        if service.current_generation() != generation {
            cancel_remaining_ops(&address, None, &mut rx);
            break;
        }
        if rx.is_empty() {
            pair_failed = false;
            let mut queues = service
                .inner
                .device_queues
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if rx.is_empty() {
                queues.remove_if_id(&address, queue_id);
                return;
            }
        }
    }
    service
        .inner
        .device_queues
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove_if_id(&address, queue_id);
}

#[cfg(test)]
pub(super) fn queued_op(
    command: DeviceCommand,
    on_done: impl FnOnce(DeviceOpOutcome) + Send + 'static,
) -> QueuedDeviceOp {
    QueuedDeviceOp {
        command,
        on_done: Box::new(on_done),
    }
}

#[cfg(test)]
pub(super) fn acquire_mutex_generation(in_flight: &Mutex<InFlightOps>) -> u64 {
    in_flight
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .generation
}
