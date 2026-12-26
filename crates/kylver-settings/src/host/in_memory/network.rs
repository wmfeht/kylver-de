// SPDX-License-Identifier: MIT

use crate::host::{
    HostResult, InMemorySettingsHost, NetworkSettingsSnapshot, SavedNetworkProfile, trait_def,
};
use kylver_services::network::{
    NM_DEVICE_STATE_ACTIVATED, NM_DEVICE_STATE_DISCONNECTED, NM_DEVICE_STATE_FAILED,
    classify_wired_connect_error, validate_iface_name,
};
use kylver_services::{ConnectivityState, NetworkKind, NetworkSnapshot};

pub(in crate::host) fn load_network(host: &InMemorySettingsHost) -> NetworkSettingsSnapshot {
    host.lock().network.clone()
}

pub(in crate::host) fn network_set_wifi(host: &InMemorySettingsHost, enabled: bool) -> HostResult {
    let mut g = host.lock();
    g.network.snapshot.wireless_enabled = enabled;
    if !enabled {
        clear_wifi(&mut g.network.snapshot);
    }
    Ok(())
}

pub(in crate::host) fn network_scan(host: &InMemorySettingsHost) -> HostResult {
    let mut g = host.lock();
    g.network_mock.scans = g.network_mock.scans.saturating_add(1);
    Ok(())
}

pub(in crate::host) fn network_connect(
    host: &InMemorySettingsHost,
    ssid: &str,
    passphrase: Option<&str>,
) -> HostResult {
    let trimmed = trait_def::ssid(ssid)?;
    let has_passphrase = passphrase.is_some_and(|s| !s.is_empty());
    let mut g = host.lock();
    g.network_mock
        .connect_calls
        .push((trimmed.to_owned(), None, has_passphrase));
    activate_wifi(&mut g.network.snapshot, trimmed);
    if !g.network.saved_profiles.iter().any(|p| p.name == trimmed) {
        g.network.saved_profiles.push(SavedNetworkProfile {
            uuid: format!("wifi-{trimmed}"),
            name: trimmed.to_owned(),
            kind: "802-11-wireless".to_owned(),
            autoconnect: true,
        });
    }
    Ok(())
}

pub(in crate::host) fn network_connect_profile(
    host: &InMemorySettingsHost,
    ssid: &str,
    uuid: &str,
    passphrase: Option<&str>,
) -> HostResult {
    let trimmed = trait_def::ssid(ssid)?;
    let trimmed_uuid = uuid.trim();
    if trimmed_uuid.is_empty() {
        return Err("Network profile UUID must not be empty".to_owned());
    }
    let has_passphrase = passphrase.is_some_and(|s| !s.is_empty());
    let mut g = host.lock();
    g.network_mock.connect_calls.push((
        trimmed.to_owned(),
        Some(trimmed_uuid.to_owned()),
        has_passphrase,
    ));
    if let Some(err) = g.network_mock.fail_wifi_connect_for.get(trimmed_uuid) {
        return Err(err.clone());
    }
    if !g
        .network
        .saved_profiles
        .iter()
        .any(|p| p.uuid == trimmed_uuid)
    {
        return Err(format!("Unknown saved network profile `{trimmed_uuid}`"));
    }
    activate_wifi(&mut g.network.snapshot, trimmed);
    Ok(())
}

fn activate_wifi(snapshot: &mut NetworkSnapshot, ssid: &str) {
    snapshot.wireless_enabled = true;
    snapshot.active_ssid = Some(ssid.to_owned());
    let mut matched_strength = 75u8;
    for ap in &mut snapshot.access_points {
        ap.active = ap.ssid == ssid;
        if ap.active {
            matched_strength = ap.strength;
        }
    }
    snapshot.signal_strength = matched_strength;
}

pub(in crate::host) fn network_disconnect(
    host: &InMemorySettingsHost,
    iface: Option<&str>,
) -> HostResult {
    let mut g = host.lock();
    let trimmed = iface.map(str::trim).filter(|s| !s.is_empty());
    g.network_mock
        .device_disconnect_calls
        .push(trimmed.map(str::to_owned));
    let target = trimmed
        .map(str::to_owned)
        .or_else(|| g.network.snapshot.active_iface.clone());

    if let Some(target) = target {
        if let Some(err) = g.network_mock.fail_device_disconnect_for.get(&target) {
            return Err(err.clone());
        }
        disconnect(&mut g.network.snapshot, &target);
    }
    Ok(())
}

pub(in crate::host) fn network_connect_device(
    host: &InMemorySettingsHost,
    iface: &str,
) -> HostResult {
    let target = validate_iface_name(iface).map_err(|err| err.to_string())?;
    let mut g = host.lock();
    g.network_mock.device_connect_calls.push(target.to_owned());
    let Some(idx) = g
        .network
        .snapshot
        .devices
        .iter()
        .position(|dev| dev.iface == target)
    else {
        return Err(format!("unknown network interface: {target}"));
    };
    if let Some(reason) = classify_wired_connect_error(&g.network.snapshot.devices[idx]) {
        return Err(reason);
    }
    if let Some(err) = g.network_mock.fail_device_connect_for.get(target).cloned() {
        g.network.snapshot.devices[idx].connected = false;
        g.network.snapshot.devices[idx].state = NM_DEVICE_STATE_FAILED;
        return Err(err);
    }
    let dev = &mut g.network.snapshot.devices[idx];
    dev.connected = true;
    dev.state = NM_DEVICE_STATE_ACTIVATED;
    if dev.speed_mbps.is_none() {
        dev.speed_mbps = Some(1000);
    }
    if dev.ipv4_address.is_none() {
        dev.ipv4_address = Some("192.168.1.42".to_owned());
    }
    if dev.gateway.is_none() {
        dev.gateway = Some("192.168.1.1".to_owned());
    }
    sync_primary_device(&mut g.network.snapshot);
    Ok(())
}

pub(in crate::host) const fn network_mutations_async(_host: &InMemorySettingsHost) -> bool {
    false
}

pub(in crate::host) fn network_forget(host: &InMemorySettingsHost, uuid: &str) -> HostResult {
    let trimmed = uuid.trim();
    if trimmed.is_empty() {
        return Err("Network profile UUID must not be empty".to_owned());
    }
    let mut g = host.lock();
    g.network_mock.forget_calls.push(trimmed.to_owned());
    let Some(idx) = g
        .network
        .saved_profiles
        .iter()
        .position(|p| p.uuid == trimmed)
    else {
        return Err(format!("Unknown saved network profile `{trimmed}`"));
    };
    let removed = g.network.saved_profiles.remove(idx);
    let still_has_name = g
        .network
        .saved_profiles
        .iter()
        .any(|p| p.name == removed.name);
    if !still_has_name && g.network.snapshot.active_ssid.as_deref() == Some(removed.name.as_str()) {
        g.network.snapshot.active_ssid = None;
        for ap in &mut g.network.snapshot.access_points {
            if ap.ssid == removed.name {
                ap.active = false;
            }
        }
    }
    Ok(())
}

pub(in crate::host) fn network_set_autoconnect(
    host: &InMemorySettingsHost,
    uuid: &str,
    autoconnect: bool,
) -> HostResult {
    let trimmed = uuid.trim();
    let mut g = host.lock();
    let Some(profile) = g
        .network
        .saved_profiles
        .iter_mut()
        .find(|p| p.uuid == trimmed)
    else {
        return Err(format!("Unknown saved network profile `{trimmed}`"));
    };
    profile.autoconnect = autoconnect;
    Ok(())
}

pub(in crate::host) fn network_vpn_toggle(
    host: &InMemorySettingsHost,
    uuid: &str,
    active: bool,
) -> HostResult {
    let trimmed = uuid.trim();
    let mut g = host.lock();
    let Some(vpn) = g
        .network
        .snapshot
        .vpns
        .iter_mut()
        .find(|v| v.uuid == trimmed || v.name == trimmed)
    else {
        return Err(format!("Unknown VPN profile `{trimmed}`"));
    };
    vpn.active = active;
    vpn.state = if active { 2 } else { 0 };
    vpn.active_path = active.then(|| {
        format!(
            "/org/freedesktop/NetworkManager/ActiveConnection/{}",
            vpn.uuid
        )
    });
    let active_name = g
        .network
        .snapshot
        .vpns
        .iter()
        .find(|v| v.active)
        .map(|v| v.name.clone());
    g.network.snapshot.active_vpn = active_name;
    Ok(())
}

fn clear_wifi(snapshot: &mut NetworkSnapshot) {
    snapshot.active_ssid = None;
    for ap in &mut snapshot.access_points {
        ap.active = false;
    }
}

fn disconnect(snapshot: &mut NetworkSnapshot, target: &str) {
    let mut wifi = false;
    for device in snapshot
        .devices
        .iter_mut()
        .filter(|dev| dev.iface == target)
    {
        device.connected = false;
        device.state = NM_DEVICE_STATE_DISCONNECTED;
        device.ipv4_address = None;
        device.gateway = None;
        wifi |= device.kind == NetworkKind::Wifi;
    }
    if wifi {
        clear_wifi(snapshot);
    }
    if snapshot.active_iface.as_deref() != Some(target) {
        return;
    }
    sync_primary_device(snapshot);
}

fn sync_primary_device(snapshot: &mut NetworkSnapshot) {
    let primary = snapshot
        .devices
        .iter()
        .find(|dev| dev.connected && dev.kind == NetworkKind::Ethernet)
        .or_else(|| {
            snapshot
                .devices
                .iter()
                .find(|dev| dev.connected && dev.kind == NetworkKind::Wifi)
        });
    if let Some(dev) = primary {
        snapshot.active_kind = dev.kind;
        snapshot.active_iface = Some(dev.iface.clone());
        snapshot.ipv4_address.clone_from(&dev.ipv4_address);
        snapshot.gateway.clone_from(&dev.gateway);
        snapshot.ethernet_speed_mbps = if dev.kind == NetworkKind::Ethernet {
            dev.speed_mbps
        } else {
            None
        };
        if matches!(
            snapshot.connectivity,
            ConnectivityState::None | ConnectivityState::Unknown
        ) {
            snapshot.connectivity = ConnectivityState::Full;
        }
    } else {
        snapshot.active_kind = NetworkKind::Disconnected;
        snapshot.active_iface = None;
        snapshot.ipv4_address = None;
        snapshot.gateway = None;
        snapshot.ethernet_speed_mbps = None;
        snapshot.stats = None;
        snapshot.connectivity = ConnectivityState::None;
    }
}
