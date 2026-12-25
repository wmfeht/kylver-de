// SPDX-License-Identifier: MIT

use crate::host::{HostResult, InMemorySettingsHost, trait_def};
use kylver_services::{BluetoothAdapter, BluetoothDevice, BluetoothSnapshot};

pub(in crate::host) fn load_bluetooth(host: &InMemorySettingsHost) -> BluetoothSnapshot {
    host.lock().bluetooth.clone()
}

pub(in crate::host) fn bluetooth_set_powered(
    host: &InMemorySettingsHost,
    powered: bool,
) -> HostResult {
    let mut g = host.lock();
    let adapter = adapter(&mut g.bluetooth)?;
    adapter.powered = powered;
    if !powered {
        adapter.discovering = false;
        adapter.discoverable = false;
        for dev in &mut g.bluetooth.devices {
            dev.connected = false;
        }
    }
    Ok(())
}

pub(in crate::host) fn bluetooth_set_discoverable(
    host: &InMemorySettingsHost,
    discoverable: bool,
) -> HostResult {
    let mut g = host.lock();
    let adapter = adapter(&mut g.bluetooth)?;
    adapter.discoverable = discoverable;
    Ok(())
}

pub(in crate::host) fn bluetooth_set_discovery(
    host: &InMemorySettingsHost,
    discovering: bool,
) -> HostResult {
    let mut g = host.lock();
    if let Some(err) = g.fail_bluetooth_discovery.clone() {
        return Err(err);
    }
    let adapter = adapter(&mut g.bluetooth)?;
    adapter.discovering = discovering;
    Ok(())
}

pub(in crate::host) fn bluetooth_connect(host: &InMemorySettingsHost, address: &str) -> HostResult {
    update_device(host, address, |dev| {
        dev.connected = true;
        dev.paired = true;
    })
}

pub(in crate::host) fn bluetooth_disconnect(
    host: &InMemorySettingsHost,
    address: &str,
) -> HostResult {
    update_device(host, address, |dev| dev.connected = false)
}

pub(in crate::host) fn bluetooth_pair(host: &InMemorySettingsHost, address: &str) -> HostResult {
    update_device(host, address, |dev| dev.paired = true)
}

pub(in crate::host) fn bluetooth_cancel_pairing(
    host: &InMemorySettingsHost,
    address: &str,
) -> HostResult {
    let normalized = trait_def::bluetooth_address(address)?;
    let mut g = host.lock();
    if !g
        .bluetooth
        .devices
        .iter()
        .any(|dev| dev.address.eq_ignore_ascii_case(&normalized))
    {
        return Err(format!("Unknown Bluetooth device `{normalized}`"));
    }
    g.bluetooth_cancel_pairing_calls.push(normalized);
    Ok(())
}

pub(in crate::host) const fn bluetooth_mutations_async(_host: &InMemorySettingsHost) -> bool {
    false
}

pub(in crate::host) fn bluetooth_set_trusted(
    host: &InMemorySettingsHost,
    address: &str,
    trusted: bool,
) -> HostResult {
    update_device(host, address, |dev| dev.trusted = trusted)
}

pub(in crate::host) fn bluetooth_remove(host: &InMemorySettingsHost, address: &str) -> HostResult {
    let normalized = trait_def::bluetooth_address(address)?;
    let mut g = host.lock();
    let before = g.bluetooth.devices.len();
    g.bluetooth
        .devices
        .retain(|d| !d.address.eq_ignore_ascii_case(&normalized));
    if g.bluetooth.devices.len() == before {
        return Err(format!("Unknown Bluetooth device `{normalized}`"));
    }
    Ok(())
}

fn adapter(snapshot: &mut BluetoothSnapshot) -> HostResult<&mut BluetoothAdapter> {
    snapshot
        .adapters
        .first_mut()
        .ok_or_else(|| "No Bluetooth adapter available".to_owned())
}

fn update_device(
    host: &InMemorySettingsHost,
    address: &str,
    update: impl FnOnce(&mut BluetoothDevice),
) -> HostResult {
    let normalized = trait_def::bluetooth_address(address)?;
    let mut state = host.lock();
    let device = state
        .bluetooth
        .devices
        .iter_mut()
        .find(|dev| dev.address.eq_ignore_ascii_case(&normalized))
        .ok_or_else(|| format!("Unknown Bluetooth device `{normalized}`"))?;
    update(device);
    Ok(())
}
