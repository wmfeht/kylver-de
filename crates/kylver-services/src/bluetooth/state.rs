// SPDX-License-Identifier: MIT

use std::cmp::Ordering as CmpOrdering;
use std::collections::{BTreeMap, HashMap};

use zbus::zvariant::OwnedValue;

use super::{
    BLUEZ_ADAPTER_INTERFACE, BLUEZ_BATTERY_INTERFACE, BLUEZ_DEVICE_INTERFACE, BluetoothAdapter,
    BluetoothDevice, BluetoothSnapshot, InterfaceProperties, ManagedObjectMap,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateUpdateKind {
    NoChange,
    Deferred,
    Immediate,
}

impl StateUpdateKind {
    #[must_use]
    pub const fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Immediate, _) | (_, Self::Immediate) => Self::Immediate,
            (Self::Deferred, _) | (_, Self::Deferred) => Self::Deferred,
            (Self::NoChange, Self::NoChange) => Self::NoChange,
        }
    }

    #[must_use]
    pub const fn changed(self) -> bool {
        !matches!(self, Self::NoChange)
    }
}

#[derive(Clone, Debug, Default)]
pub struct BluetoothState {
    available: bool,
    adapters: BTreeMap<String, BluetoothAdapter>,
    devices: BTreeMap<String, BluetoothDevice>,
    batteries: BTreeMap<String, u8>,
}

impl BluetoothState {
    #[must_use]
    pub const fn is_available(&self) -> bool {
        self.available
    }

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

    pub fn clear_offline(&mut self) -> bool {
        let had_data = self.available
            || !self.adapters.is_empty()
            || !self.devices.is_empty()
            || !self.batteries.is_empty();
        self.available = false;
        self.adapters.clear();
        self.devices.clear();
        self.batteries.clear();
        had_data
    }

    pub fn apply_interfaces_added(
        &mut self,
        path: &str,
        interfaces: &HashMap<String, InterfaceProperties>,
    ) {
        let _ = self.apply_interfaces_added_kind(path, interfaces);
    }

    pub fn apply_interfaces_added_kind(
        &mut self,
        path: &str,
        interfaces: &HashMap<String, InterfaceProperties>,
    ) -> StateUpdateKind {
        let mut kind = StateUpdateKind::NoChange;
        if let Some(props) = interfaces.get(BLUEZ_ADAPTER_INTERFACE) {
            kind = kind.merge(self.upsert_adapter(path, props));
        }
        if let Some(props) = interfaces.get(BLUEZ_BATTERY_INTERFACE)
            && let Some(pct) = prop_u8(props, "Percentage")
        {
            kind = kind.merge(self.upsert_battery(path, pct));
        }
        if let Some(props) = interfaces.get(BLUEZ_DEVICE_INTERFACE) {
            kind = kind.merge(self.upsert_device(path, props));
        }
        kind
    }

    pub fn apply_interfaces_removed(&mut self, path: &str, interfaces: &[String]) {
        let _ = self.apply_interfaces_removed_kind(path, interfaces);
    }

    pub fn apply_interfaces_removed_kind(
        &mut self,
        path: &str,
        interfaces: &[String],
    ) -> StateUpdateKind {
        let mut kind = StateUpdateKind::NoChange;
        for iface in interfaces {
            let next = match iface.as_str() {
                BLUEZ_ADAPTER_INTERFACE => {
                    if self.adapters.remove(path).is_some() {
                        StateUpdateKind::Immediate
                    } else {
                        StateUpdateKind::NoChange
                    }
                }
                BLUEZ_DEVICE_INTERFACE => match self.devices.remove(path) {
                    Some(dev) if is_structural_device(&dev) => StateUpdateKind::Immediate,
                    Some(_) => StateUpdateKind::Deferred,
                    None => StateUpdateKind::NoChange,
                },
                BLUEZ_BATTERY_INTERFACE => self.remove_battery(path),
                _ => StateUpdateKind::NoChange,
            };
            kind = kind.merge(next);
        }
        kind
    }

    pub fn apply_properties_changed(
        &mut self,
        path: &str,
        interface: &str,
        changed: &InterfaceProperties,
        invalidated: &[String],
    ) -> bool {
        self.apply_properties_changed_kind(path, interface, changed, invalidated)
            .changed()
    }

    pub fn apply_properties_changed_kind(
        &mut self,
        path: &str,
        interface: &str,
        changed: &InterfaceProperties,
        invalidated: &[String],
    ) -> StateUpdateKind {
        match interface {
            BLUEZ_ADAPTER_INTERFACE => {
                let Some(adapter) = self.adapters.get_mut(path) else {
                    return StateUpdateKind::NoChange;
                };
                if apply_adapter_props(adapter, changed) {
                    StateUpdateKind::Immediate
                } else {
                    StateUpdateKind::NoChange
                }
            }
            BLUEZ_DEVICE_INTERFACE => {
                let Some(device) = self.devices.get_mut(path) else {
                    return StateUpdateKind::NoChange;
                };
                apply_device_props(device, changed, invalidated)
            }
            BLUEZ_BATTERY_INTERFACE => self.update_battery(path, changed, invalidated),
            _ => StateUpdateKind::NoChange,
        }
    }

    fn upsert_adapter(&mut self, path: &str, props: &InterfaceProperties) -> StateUpdateKind {
        let existed = self.adapters.contains_key(path);
        let entry = self
            .adapters
            .entry(path.to_owned())
            .or_insert_with(|| BluetoothAdapter {
                path: path.to_owned(),
                ..BluetoothAdapter::default()
            });
        let updated = apply_adapter_props(entry, props);
        if !existed || updated {
            StateUpdateKind::Immediate
        } else {
            StateUpdateKind::NoChange
        }
    }

    fn upsert_battery(&mut self, path: &str, pct: u8) -> StateUpdateKind {
        let prev = self.batteries.insert(path.to_owned(), pct);
        let mut dev_changed = false;
        if let Some(dev) = self.devices.get_mut(path)
            && dev.battery_pct != Some(pct)
        {
            dev.battery_pct = Some(pct);
            dev_changed = true;
        }
        if prev != Some(pct) || dev_changed {
            StateUpdateKind::Deferred
        } else {
            StateUpdateKind::NoChange
        }
    }

    fn remove_battery(&mut self, path: &str) -> StateUpdateKind {
        let existed = self.batteries.remove(path).is_some();
        let mut dev_changed = false;
        if let Some(dev) = self.devices.get_mut(path)
            && dev.battery_pct.take().is_some()
        {
            dev_changed = true;
        }
        if existed || dev_changed {
            StateUpdateKind::Deferred
        } else {
            StateUpdateKind::NoChange
        }
    }

    fn upsert_device(&mut self, path: &str, props: &InterfaceProperties) -> StateUpdateKind {
        let existed = self.devices.contains_key(path);
        let battery_pct = self.batteries.get(path).copied();
        let entry = self
            .devices
            .entry(path.to_owned())
            .or_insert_with(|| BluetoothDevice {
                path: path.to_owned(),
                battery_pct,
                ..BluetoothDevice::default()
            });
        let prop_kind = apply_device_props(entry, props, &[]);
        if entry.battery_pct.is_none() {
            entry.battery_pct = battery_pct;
        }
        if !existed {
            if is_structural_device(entry) {
                StateUpdateKind::Immediate
            } else {
                StateUpdateKind::Deferred
            }
        } else {
            prop_kind
        }
    }

    fn update_battery(
        &mut self,
        path: &str,
        changed: &InterfaceProperties,
        invalidated: &[String],
    ) -> StateUpdateKind {
        if let Some(pct) = prop_u8(changed, "Percentage") {
            return self.upsert_battery(path, pct);
        }
        if invalidated.iter().any(|key| key == "Percentage") {
            return self.remove_battery(path);
        }
        StateUpdateKind::NoChange
    }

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

#[must_use]
pub fn parse_managed_objects(objects: &ManagedObjectMap, available: bool) -> BluetoothSnapshot {
    BluetoothState::from_managed_objects(objects, available).snapshot()
}

const fn is_structural_device(dev: &BluetoothDevice) -> bool {
    dev.connected || dev.paired || dev.trusted || dev.blocked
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

fn set_if_changed<T: PartialEq>(slot: &mut T, next: T) -> bool {
    if *slot != next {
        *slot = next;
        true
    } else {
        false
    }
}

fn apply_adapter_props(adapter: &mut BluetoothAdapter, props: &InterfaceProperties) -> bool {
    let mut changed = false;
    if let Some(v) = prop_str(props, "Alias") {
        changed |= set_if_changed(&mut adapter.alias, v);
    } else if adapter.alias.is_empty()
        && let Some(v) = prop_str(props, "Name")
    {
        changed |= set_if_changed(&mut adapter.alias, v);
    }
    if let Some(v) = prop_bool(props, "Powered") {
        changed |= set_if_changed(&mut adapter.powered, v);
    }
    if let Some(v) = prop_bool(props, "Discovering") {
        changed |= set_if_changed(&mut adapter.discovering, v);
    }
    if let Some(v) = prop_bool(props, "Discoverable") {
        changed |= set_if_changed(&mut adapter.discoverable, v);
    }
    changed
}

fn apply_device_props(
    device: &mut BluetoothDevice,
    props: &InterfaceProperties,
    invalidated: &[String],
) -> StateUpdateKind {
    let mut identity_changed = false;
    if let Some(v) = prop_str(props, "Address") {
        identity_changed |= set_if_changed(&mut device.address, v);
    }
    if let Some(v) = prop_str(props, "Name") {
        identity_changed |= set_if_changed(&mut device.name, v);
    }
    if let Some(v) = prop_str(props, "Alias") {
        identity_changed |= set_if_changed(&mut device.alias, v);
    }
    if let Some(v) = prop_str(props, "Icon") {
        let next = if v.is_empty() { None } else { Some(v) };
        identity_changed |= set_if_changed(&mut device.icon, next);
    }

    let status_kind = apply_device_status(device, props, invalidated);
    let identity_kind = if !identity_changed {
        StateUpdateKind::NoChange
    } else if is_structural_device(device) {
        StateUpdateKind::Immediate
    } else {
        StateUpdateKind::Deferred
    };
    status_kind.merge(identity_kind)
}

fn apply_device_status(
    device: &mut BluetoothDevice,
    props: &InterfaceProperties,
    invalidated: &[String],
) -> StateUpdateKind {
    let mut structural = false;
    if let Some(v) = prop_bool(props, "Paired") {
        structural |= set_if_changed(&mut device.paired, v);
    }
    if let Some(v) = prop_bool(props, "Trusted") {
        structural |= set_if_changed(&mut device.trusted, v);
    }
    if let Some(v) = prop_bool(props, "Connected") {
        structural |= set_if_changed(&mut device.connected, v);
    }
    if let Some(v) = prop_bool(props, "Blocked") {
        structural |= set_if_changed(&mut device.blocked, v);
    }

    let mut rssi_changed = false;
    if let Some(v) = prop_i16(props, "RSSI") {
        rssi_changed |= set_if_changed(&mut device.rssi, Some(v));
    } else if invalidated.iter().any(|key| key == "RSSI") {
        rssi_changed |= set_if_changed(&mut device.rssi, None);
    }

    if structural {
        StateUpdateKind::Immediate
    } else if rssi_changed {
        StateUpdateKind::Deferred
    } else {
        StateUpdateKind::NoChange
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

pub(super) fn convert_zbus_managed_objects(objects: zbus::fdo::ManagedObjects) -> ManagedObjectMap {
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

pub(super) fn convert_added_interfaces(
    ifaces: HashMap<zbus::names::InterfaceName<'_>, HashMap<&str, zbus::zvariant::Value<'_>>>,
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
