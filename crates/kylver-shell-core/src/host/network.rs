// SPDX-License-Identifier: MIT

//! Network settings and NetworkManager, DNS and interface metadata.

use std::collections::BTreeMap;
use std::path::Path;

use kylver_services::io_host::{ProcessRunSpec, process_run};

use super::settings::{SettingsRequest, parse_bool_arg};
use super::transport::HostTransport;
use super::{CommandResult, HostRuntime};

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn handle_settings_network_command(
        &mut self,
        request: SettingsRequest<'_>,
    ) -> CommandResult {
        let SettingsRequest { action, args } = request;
        match action {
            "network-status" => self.network_status(),
            "network-set-wifi" => {
                let enabled = request.enabled()?;
                self.block_on_settings_future(
                    "network-set-wifi",
                    self.hub.network().set_wireless_enabled(enabled),
                )?
                .map_err(|err| err.to_string())?;
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true, "enabled": enabled }))
            }
            "network-scan" => {
                self.block_on_settings_future("network-scan", self.hub.network().request_scan())?
                    .map_err(|err| err.to_string())?;
                Ok(serde_json::json!({ "ok": true }))
            }
            "network-connect" => {
                let ssid = request.required("ssid")?;
                let passphrase = args.get(1).map(String::as_str).filter(|s| !s.is_empty());
                let uuid = args
                    .get(2)
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|raw| validate_nm_uuid_value(action, raw))
                    .transpose()?;
                self.block_on_settings_future(
                    "network-connect",
                    self.hub
                        .network()
                        .wifi_connect_profile(ssid, uuid, passphrase),
                )?
                .map_err(|err| err.to_string())?;
                self.hub.sync_service_snapshots();
                let mut reply = serde_json::json!({ "ok": true, "ssid": ssid });
                if let Some(uuid) = uuid {
                    reply["uuid"] = serde_json::json!(uuid);
                }
                Ok(reply)
            }
            "network-disconnect" => {
                let iface = args.first().map(|s| s.trim()).filter(|s| !s.is_empty());
                self.block_on_settings_future(
                    "network-disconnect",
                    self.hub.network().disconnect(iface),
                )?
                .map_err(|err| err.to_string())?;
                self.hub.sync_service_snapshots();
                Ok(serde_json::json!({ "ok": true }))
            }
            "network-connect-device" => self.connect_device(request),

            "network-forget" => self.forget_network(request),
            "network-set-autoconnect" => self.set_autoconnect(request),
            "network-vpn-toggle" => self.toggle_vpn(request),

            other => Err(format!("unknown settings command `{other}`")),
        }
    }

    fn connect_device(&self, request: SettingsRequest<'_>) -> CommandResult {
        let iface = request.required("iface")?;
        self.block_on_settings_future(
            "network-connect-device",
            self.hub.network().connect_device(iface),
        )?
        .map_err(|err| err.to_string())?;
        self.hub.sync_service_snapshots();
        Ok(serde_json::json!({ "ok": true, "iface": iface }))
    }

    fn network_status(&self) -> CommandResult {
        let snapshot = self.hub.network().snapshot();
        let (saved_profiles, dns_servers, mac_address) =
            if self.hub.is_session_services_running() && snapshot.available {
                let profiles = self
                    .block_on_settings_future(
                        "network-status.saved-profiles",
                        query_nmcli_saved_profiles(),
                    )
                    .unwrap_or_default();
                let dns = read_resolv_conf_dns(Path::new("/etc/resolv.conf"));
                let mac = snapshot
                    .active_iface
                    .as_deref()
                    .and_then(|iface| read_iface_mac_address(Path::new("/sys/class/net"), iface));
                (profiles, dns, mac)
            } else {
                (Vec::new(), Vec::new(), None)
            };
        Ok(serde_json::json!({
            "snapshot": snapshot,
            "saved_profiles": saved_profiles,
            "dns_servers": dns_servers,
            "mac_address": mac_address,
        }))
    }

    fn forget_network(&self, request: SettingsRequest<'_>) -> CommandResult {
        let uuid = validate_nm_uuid_arg(request)?;

        self.require_network_manager()?;
        let out = self
            .block_on_settings_future(
                "network-forget",
                self.hub.network().connection_forget_uuid(uuid),
            )?
            .map_err(|err| err.to_string())?;
        self.hub.sync_service_snapshots();
        Ok(serde_json::json!({ "ok": true, "uuid": uuid, "output": out }))
    }

    fn require_network_manager(&self) -> Result<(), String> {
        if !self.hub.is_session_services_running() {
            return Err("NetworkManager system D-Bus not connected".to_owned());
        }

        Ok(())
    }

    fn set_autoconnect(&self, request: SettingsRequest<'_>) -> CommandResult {
        let uuid = validate_nm_uuid_arg(request)?;
        let args = request.args;
        let autoconnect = parse_bool_arg(args.get(1).map(String::as_str)).ok_or_else(|| {
            "network-set-autoconnect requires [uuid, \"true\"|\"false\"]".to_owned()
        })?;

        self.require_network_manager()?;
        let uuid_owned = uuid.to_owned();
        let flag = if autoconnect { "yes" } else { "no" };
        let res = self
            .block_on_settings_future(
                "network-set-autoconnect",
                process_run(autoconnect_spec(uuid_owned, flag)),
            )?
            .map_err(|err| err.to_string())?;
        if res.timed_out || res.exit_code != 0 {
            let msg = if !res.stderr.trim().is_empty() {
                res.stderr.trim()
            } else {
                res.stdout.trim()
            };
            return Err(format!(
                "nmcli connection modify failed (code {}): {msg}",
                res.exit_code
            ));
        }
        Ok(serde_json::json!({
            "ok": true,
            "uuid": uuid,
            "autoconnect": autoconnect,
        }))
    }

    fn toggle_vpn(&self, request: SettingsRequest<'_>) -> CommandResult {
        let uuid = request.required("uuid")?;
        let args = request.args;
        let active = parse_bool_arg(args.get(1).map(String::as_str))
            .ok_or_else(|| "network-vpn-toggle requires [uuid, \"true\"|\"false\"]".to_owned())?;
        if active {
            self.block_on_settings_future(
                "network-vpn-toggle",
                self.hub.network().vpn_connect(uuid),
            )?
            .map_err(|err| err.to_string())?;
        } else {
            self.block_on_settings_future(
                "network-vpn-toggle",
                self.hub.network().vpn_disconnect(uuid),
            )?
            .map_err(|err| err.to_string())?;
        }
        self.hub.sync_service_snapshots();
        Ok(serde_json::json!({ "ok": true, "uuid": uuid, "active": active }))
    }
}

fn autoconnect_spec(uuid_owned: String, flag: &str) -> ProcessRunSpec {
    ProcessRunSpec {
        program: "nmcli".to_owned(),
        args: vec![
            "connection".to_owned(),
            "modify".to_owned(),
            "uuid".to_owned(),
            uuid_owned,
            "connection.autoconnect".to_owned(),
            flag.to_owned(),
        ],
        stdin: None,
        timeout_ms: Some(4_500),
        cwd: None,
        env: BTreeMap::new(),
    }
}

fn is_allowed_nm_uuid(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    if value.len() > 128 {
        return false;
    }
    if value.starts_with('-') {
        return false;
    }
    value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn validate_nm_uuid_value<'a>(action: &str, raw: &'a str) -> Result<&'a str, String> {
    let trimmed = raw.trim();
    if !is_allowed_nm_uuid(trimmed) {
        return Err(format!("{action} invalid connection UUID `{trimmed}`"));
    }
    Ok(trimmed)
}

fn validate_nm_uuid_arg(request: SettingsRequest<'_>) -> Result<&str, String> {
    validate_nm_uuid_value(request.action, request.required("uuid")?)
}
async fn query_nmcli_saved_profiles() -> Vec<serde_json::Value> {
    let Ok(res) = process_run(ProcessRunSpec {
        program: "nmcli".to_owned(),
        args: vec![
            "-t".to_owned(),
            "-f".to_owned(),
            "UUID,NAME,TYPE,AUTOCONNECT".to_owned(),
            "connection".to_owned(),
            "show".to_owned(),
        ],
        stdin: None,
        timeout_ms: Some(1_500),
        cwd: None,
        env: BTreeMap::new(),
    })
    .await
    else {
        return Vec::new();
    };
    if res.timed_out || res.exit_code != 0 {
        return Vec::new();
    }
    parse_nmcli_saved_profiles(&res.stdout)
}

fn split_nmcli_terse_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                current.push(next);
            }
        } else if ch == ':' {
            fields.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    fields.push(current);
    fields
}

pub(super) fn parse_nmcli_saved_profiles(stdout: &str) -> Vec<serde_json::Value> {
    stdout.lines().filter_map(saved_profile).collect()
}

fn saved_profile(line: &str) -> Option<serde_json::Value> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let fields = split_nmcli_terse_fields(trimmed);
    if fields.len() < 4 {
        return None;
    }
    let uuid = fields[0].trim();
    let name = fields[1].trim();
    let kind = fields[2].trim();
    if uuid.is_empty() || kind == "loopback" {
        return None;
    }
    let autoconnect = matches!(
        fields[3].trim().to_ascii_lowercase().as_str(),
        "yes" | "true" | "1"
    );

    Some(serde_json::json!({
        "uuid": uuid,
        "name": if name.is_empty() { uuid } else { name },
        "kind": kind,
        "autoconnect": autoconnect,
    }))
}

pub(super) fn read_resolv_conf_dns(path: &Path) -> Vec<String> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut dns = Vec::new();
    for line in raw.lines() {
        let mut parts = line.split_whitespace();

        if parts.next() != Some("nameserver") {
            continue;
        }
        if let Some(addr) = parts.next()
            && !dns.iter().any(|existing| existing == addr)
        {
            dns.push(addr.to_owned());
        }
    }
    dns
}

pub(super) fn read_iface_mac_address(sys_net_root: &Path, iface: &str) -> Option<String> {
    let trimmed = iface.trim();

    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains('/') || trimmed.contains("..") {
        return None;
    }
    let raw = std::fs::read_to_string(sys_net_root.join(trimmed).join("address")).ok()?;
    let mac = raw.trim().to_ascii_uppercase();
    if mac.is_empty() || mac == "00:00:00:00:00:00" {
        None
    } else {
        Some(mac)
    }
}
