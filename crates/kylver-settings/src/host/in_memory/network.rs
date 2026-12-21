// SPDX-License-Identifier: MIT

use crate::host::{
    HostResult, InMemorySettingsHost, NetworkSettingsSnapshot, SavedNetworkProfile, trait_def,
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
    g.network_scans = g.network_scans.saturating_add(1);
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
    g.network_connect_calls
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
    g.network_connect_calls.push((
        trimmed.to_owned(),
        Some(trimmed_uuid.to_owned()),
        has_passphrase,
    ));
    if let Some(err) = g.fail_wifi_connect_for.get(trimmed_uuid) {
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
    let target = iface
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| g.network.snapshot.active_iface.clone());

    if let Some(target) = target {
        disconnect(&mut g.network.snapshot, &target);
    }
    Ok(())
}

pub(in crate::host) fn network_forget(host: &InMemorySettingsHost, uuid: &str) -> HostResult {
    let trimmed = uuid.trim();
    if trimmed.is_empty() {
        return Err("Network profile UUID must not be empty".to_owned());
    }
    let mut g = host.lock();
    g.network_forget_calls.push(trimmed.to_owned());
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
        device.state = 30;
        wifi |= device.kind == NetworkKind::Wifi;
    }
    if wifi {
        clear_wifi(snapshot);
    }
    if snapshot.active_iface.as_deref() != Some(target) {
        return;
    }
    if let Some(dev) = snapshot.devices.iter().find(|dev| dev.connected) {
        snapshot.active_kind = dev.kind;
        snapshot.active_iface = Some(dev.iface.clone());
    } else {
        snapshot.active_kind = NetworkKind::Disconnected;
        snapshot.active_iface = None;
        snapshot.connectivity = ConnectivityState::None;
    }
}
