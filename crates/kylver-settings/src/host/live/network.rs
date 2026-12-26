// SPDX-License-Identifier: MIT

use crate::host::{HostResult, LiveSettingsHost, NetworkSettingsSnapshot, trait_def};
pub(in crate::host) fn load_network(host: &LiveSettingsHost) -> NetworkSettingsSnapshot {
    host.shell_snapshot("network-status").unwrap_or_default()
}

pub(in crate::host) fn network_set_wifi(host: &LiveSettingsHost, enabled: bool) -> HostResult {
    host.shell_action("network-set-wifi", vec![enabled.to_string()])
}

pub(in crate::host) fn network_scan(host: &LiveSettingsHost) -> HostResult {
    host.shell_action("network-scan", Vec::new())
}

pub(in crate::host) fn network_connect(
    host: &LiveSettingsHost,
    ssid: &str,
    passphrase: Option<&str>,
) -> HostResult {
    let trimmed = trait_def::ssid(ssid)?;
    let mut args = vec![trimmed.to_owned()];
    if let Some(secret) = passphrase.filter(|s| !s.is_empty()) {
        args.push(secret.to_owned());
    }
    host.shell_action("network-connect", args)
}

pub(in crate::host) fn network_connect_profile(
    host: &LiveSettingsHost,
    ssid: &str,
    uuid: &str,
    passphrase: Option<&str>,
) -> HostResult {
    let trimmed = trait_def::ssid(ssid)?;
    let trimmed_uuid = uuid.trim();
    if trimmed_uuid.is_empty() {
        return Err("Network profile UUID must not be empty".to_owned());
    }
    let secret = passphrase.filter(|s| !s.is_empty()).unwrap_or("");
    let args = vec![
        trimmed.to_owned(),
        secret.to_owned(),
        trimmed_uuid.to_owned(),
    ];
    host.shell_action("network-connect", args)
}

pub(in crate::host) fn network_disconnect(
    host: &LiveSettingsHost,
    iface: Option<&str>,
) -> HostResult {
    let args = iface
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| vec![s.to_owned()])
        .unwrap_or_default();
    host.shell_action("network-disconnect", args)
}

pub(in crate::host) fn network_connect_device(host: &LiveSettingsHost, iface: &str) -> HostResult {
    let trimmed = iface.trim();
    if trimmed.is_empty() {
        return Err("Network interface name must not be empty".to_owned());
    }
    host.shell_action("network-connect-device", vec![trimmed.to_owned()])
}

pub(in crate::host) const fn network_mutations_async(_host: &LiveSettingsHost) -> bool {
    true
}

pub(in crate::host) fn network_forget(host: &LiveSettingsHost, uuid: &str) -> HostResult {
    let trimmed = uuid.trim();
    if trimmed.is_empty() {
        return Err("Network profile UUID must not be empty".to_owned());
    }
    host.shell_action("network-forget", vec![trimmed.to_owned()])
}

pub(in crate::host) fn network_set_autoconnect(
    host: &LiveSettingsHost,
    uuid: &str,
    autoconnect: bool,
) -> HostResult {
    host.shell_action(
        "network-set-autoconnect",
        profile_args(uuid, "Network", autoconnect)?,
    )
}

pub(in crate::host) fn network_vpn_toggle(
    host: &LiveSettingsHost,
    uuid: &str,
    active: bool,
) -> HostResult {
    host.shell_action("network-vpn-toggle", profile_args(uuid, "VPN", active)?)
}

fn profile_args(uuid: &str, label: &str, enabled: bool) -> HostResult<Vec<String>> {
    let trimmed = uuid.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} profile UUID must not be empty"));
    }
    Ok(vec![trimmed.to_owned(), enabled.to_string()])
}
