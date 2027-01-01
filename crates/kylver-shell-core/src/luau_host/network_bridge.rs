// SPDX-License-Identifier: MIT

use kylver_luau::{HostError, HostResult, ServiceDomain};
use kylver_services::ShellSnapshot;
use serde_json::{Value, json};

use super::arguments::{extract_bool, extract_str, extract_str_at};
use super::{
    LOG_TARGET, RealHostBridge, serialize_json, service_err_to_host, snapshot_domain_to_json,
};

impl RealHostBridge {
    pub(super) fn handle_network_call(&self, method: &str, params: Value) -> HostResult<Value> {
        if self.offline_io_sandbox
            && matches!(
                method,
                "stats" | "scan" | "set_radio" | "connect" | "disconnect" | "forget"
            )
        {
            return Err(HostError::Unsupported(format!(
                "network.{method} disabled in offline sandbox"
            )));
        }
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" => {
                snapshot_domain_to_json(&snap, ServiceDomain::Network)
            }
            "wifi_list" => serialize_json(&snap.network.access_points),
            "vpn_list" => serialize_json(&snap.network.vpns),
            "vpn_connect" => self.vpn_connect(&snap, &params),
            "vpn_disconnect" => self.vpn_disconnect(&snap, &params),
            "stats" => {
                let iface = extract_str(&params, &["iface", "interface"]);
                let stats = self
                    .hub
                    .network()
                    .sample_stats(iface)
                    .map_err(service_err_to_host)?;
                serialize_json(&stats)
            }
            "scan" => {
                self.try_block_on(self.hub.network().request_scan())?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "set_radio" => {
                let enabled = extract_bool(&params, &["enabled", "value"]).ok_or_else(|| {
                    HostError::InvalidArgument("network.set_radio requires enabled bool".to_owned())
                })?;
                self.try_block_on(self.hub.network().set_wireless_enabled(enabled))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true, "enabled": enabled }))
            }
            "connect" => {
                let ssid = extract_str_at(&params, &["ssid"], 0).ok_or_else(|| {
                    HostError::InvalidArgument("network.connect requires ssid".to_owned())
                })?;
                let password = extract_str_at(&params, &["password"], 1);
                self.try_block_on(self.hub.network().wifi_connect(ssid, password))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "disconnect" => {
                let iface = extract_str(&params, &["iface", "interface"]);
                self.try_block_on(self.hub.network().disconnect(iface))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "forget" => {
                let ssid = extract_str(&params, &["ssid"]).ok_or_else(|| {
                    HostError::InvalidArgument("network.forget requires ssid".to_owned())
                })?;
                let out = self
                    .try_block_on(self.hub.network().wifi_forget(ssid))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true, "output": out }))
            }
            other => Err(HostError::Unsupported(format!("service.network.{other}"))),
        }
    }

    fn vpn_connect(&self, snap: &ShellSnapshot, params: &Value) -> HostResult<Value> {
        let target = extract_str(params, &["uuid", "name", "id", "vpn"])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                HostError::InvalidArgument(
                    "network.vpn_connect requires VPN uuid or name".to_owned(),
                )
            })?;
        let resolved = kylver_services::network::resolve_vpn_connection(&snap.network.vpns, target)
            .map_err(service_err_to_host)?;
        if self.offline_io_sandbox || !snap.network.available {
            return Err(HostError::OperationFailed(
                "NetworkManager system D-Bus not connected".to_owned(),
            ));
        }
        let uuid = resolved.uuid.clone();
        let spawn_uuid = uuid.clone();
        let hub = self.hub.clone();
        self.hub.runtime_handle().spawn(async move {
            if let Err(err) = hub.network().vpn_connect(&spawn_uuid).await {
                tracing::warn!(target: LOG_TARGET,
                    uuid = %spawn_uuid,
                    error = %err,
                    "async network.vpn_connect failed"
                );
            }
            hub.sync_service_snapshots();
        });
        Ok(json!({ "ok": true, "uuid": uuid, "pending": true }))
    }

    fn vpn_disconnect(&self, snap: &ShellSnapshot, params: &Value) -> HostResult<Value> {
        let target = extract_str(params, &["uuid", "name", "id", "vpn"])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                HostError::InvalidArgument(
                    "network.vpn_disconnect requires VPN uuid or name".to_owned(),
                )
            })?;
        let resolved = kylver_services::network::resolve_vpn_connection(&snap.network.vpns, target)
            .map_err(service_err_to_host)?;
        let disconnectable = resolved.active
            || resolved.active_path.is_some()
            || resolved.state == kylver_services::network::NM_ACTIVE_CONNECTION_STATE_ACTIVATING
            || resolved.state == kylver_services::network::NM_ACTIVE_CONNECTION_STATE_DEACTIVATING;
        if !disconnectable {
            return Err(HostError::InvalidArgument(format!(
                "VPN connection `{}` is not active",
                resolved.name
            )));
        }
        if self.offline_io_sandbox || !snap.network.available {
            return Err(HostError::OperationFailed(
                "NetworkManager system D-Bus not connected".to_owned(),
            ));
        }
        let uuid = resolved.uuid.clone();
        let spawn_uuid = uuid.clone();
        let hub = self.hub.clone();
        self.hub.runtime_handle().spawn(async move {
            if let Err(err) = hub.network().vpn_disconnect(&spawn_uuid).await {
                tracing::warn!(target: LOG_TARGET,
                    uuid = %spawn_uuid,
                    error = %err,
                    "async network.vpn_disconnect failed"
                );
            }
            hub.sync_service_snapshots();
        });
        Ok(json!({ "ok": true, "uuid": uuid, "pending": true }))
    }
}
