// SPDX-License-Identifier: MIT

use crate::host::{HostResult, LiveSettingsHost, trait_def};
use kylver_services::BluetoothSnapshot;

pub(in crate::host) fn load_bluetooth(host: &LiveSettingsHost) -> BluetoothSnapshot {
    host.shell_snapshot("bluetooth-status").unwrap_or_default()
}

pub(in crate::host) fn bluetooth_set_powered(host: &LiveSettingsHost, powered: bool) -> HostResult {
    host.shell_action("bluetooth-set-powered", vec![powered.to_string()])
}

pub(in crate::host) fn bluetooth_set_discoverable(
    host: &LiveSettingsHost,
    discoverable: bool,
) -> HostResult {
    host.shell_action("bluetooth-set-discoverable", vec![discoverable.to_string()])
}

pub(in crate::host) fn bluetooth_set_discovery(
    host: &LiveSettingsHost,
    discovering: bool,
) -> HostResult {
    host.shell_action("bluetooth-set-discovery", vec![discovering.to_string()])
}

pub(in crate::host) fn bluetooth_connect(host: &LiveSettingsHost, address: &str) -> HostResult {
    let addr = trait_def::bluetooth_address(address)?;
    host.shell_action("bluetooth-connect", vec![addr])
}

pub(in crate::host) fn bluetooth_disconnect(host: &LiveSettingsHost, address: &str) -> HostResult {
    let addr = trait_def::bluetooth_address(address)?;
    host.shell_action("bluetooth-disconnect", vec![addr])
}

pub(in crate::host) fn bluetooth_pair(host: &LiveSettingsHost, address: &str) -> HostResult {
    let addr = trait_def::bluetooth_address(address)?;
    host.shell_action("bluetooth-pair", vec![addr])
}

pub(in crate::host) fn bluetooth_cancel_pairing(
    host: &LiveSettingsHost,
    address: &str,
) -> HostResult {
    let addr = trait_def::bluetooth_address(address)?;
    host.shell_action("bluetooth-cancel-pairing", vec![addr])
}

pub(in crate::host) const fn bluetooth_mutations_async(_host: &LiveSettingsHost) -> bool {
    true
}

pub(in crate::host) fn bluetooth_set_trusted(
    host: &LiveSettingsHost,
    address: &str,
    trusted: bool,
) -> HostResult {
    let addr = trait_def::bluetooth_address(address)?;
    host.shell_action("bluetooth-trust", vec![addr, trusted.to_string()])
}

pub(in crate::host) fn bluetooth_remove(host: &LiveSettingsHost, address: &str) -> HostResult {
    let addr = trait_def::bluetooth_address(address)?;
    host.shell_action("bluetooth-remove", vec![addr])
}
