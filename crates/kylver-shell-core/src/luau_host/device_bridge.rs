// SPDX-License-Identifier: MIT

//! Input method selection and Bluetooth controls.

use kylver_luau::{HostError, HostResult, ServiceDomain};
use serde_json::{Value, json};

use super::arguments::{extract_bool, extract_bool_at, extract_str, extract_str_at};
use super::{
    FAST_BRIDGE_OP_TIMEOUT, RealHostBridge, serialize_json, service_err_to_host,
    snapshot_domain_to_json,
};

impl RealHostBridge {
    pub(super) fn handle_fcitx5_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" | "state" => {
                snapshot_domain_to_json(&snap, ServiceDomain::Fcitx5)
            }
            "cycle" => {
                let next = self
                    .try_block_on_timeout(
                        FAST_BRIDGE_OP_TIMEOUT,
                        "fcitx5.cycle",
                        self.hub.fcitx5().next_input_method(),
                    )?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                serialize_json(&next)
            }
            "toggle" => {
                let next = self
                    .try_block_on_timeout(
                        FAST_BRIDGE_OP_TIMEOUT,
                        "fcitx5.toggle",
                        self.hub.fcitx5().toggle(),
                    )?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                serialize_json(&next)
            }
            "set_current_im" | "set_im" => {
                let im_name = extract_str(&params, &["im_name", "im", "name"])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "fcitx5.set_current_im requires non-empty input method name".to_owned(),
                        )
                    })?;
                let next = self
                    .try_block_on_timeout(
                        FAST_BRIDGE_OP_TIMEOUT,
                        "fcitx5.set_current_im",
                        self.hub.fcitx5().set_current_im(im_name),
                    )?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                serialize_json(&next)
            }
            other => Err(HostError::Unsupported(format!("service.fcitx5.{other}"))),
        }
    }

    pub(super) fn handle_bluetooth_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" => {
                snapshot_domain_to_json(&snap, ServiceDomain::Bluetooth)
            }
            "set_powered" => self.bluetooth_power(&params),
            "set_discovery" => self.bluetooth_discovery(&params),
            "connect" => {
                let address = extract_str(&params, &["address", "mac"]).ok_or_else(|| {
                    HostError::InvalidArgument("bluetooth.connect requires address".to_owned())
                })?;
                self.try_block_on(self.hub.bluetooth().connect(address))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "disconnect" => {
                let address = extract_str(&params, &["address", "mac"]).ok_or_else(|| {
                    HostError::InvalidArgument("bluetooth.disconnect requires address".to_owned())
                })?;
                self.try_block_on(self.hub.bluetooth().disconnect(address))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "pair" => {
                let address = extract_str(&params, &["address", "mac"]).ok_or_else(|| {
                    HostError::InvalidArgument("bluetooth.pair requires address".to_owned())
                })?;
                self.try_block_on(self.hub.bluetooth().pair(address))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "remove" => {
                let address = extract_str(&params, &["address", "mac"]).ok_or_else(|| {
                    HostError::InvalidArgument("bluetooth.remove requires address".to_owned())
                })?;
                self.try_block_on(self.hub.bluetooth().remove(address))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "set_trusted" => self.bluetooth_trust(&params),
            other => Err(HostError::Unsupported(format!("service.bluetooth.{other}"))),
        }
    }

    fn bluetooth_power(&self, params: &Value) -> HostResult<Value> {
        let powered = extract_bool(params, &["powered", "enabled", "value"]).ok_or_else(|| {
            HostError::InvalidArgument("bluetooth.set_powered requires powered bool".to_owned())
        })?;
        self.try_block_on(self.hub.bluetooth().set_powered(powered))?
            .map_err(service_err_to_host)?;
        Ok(json!({ "ok": true, "powered": powered }))
    }

    fn bluetooth_discovery(&self, params: &Value) -> HostResult<Value> {
        let discovering =
            extract_bool(params, &["discovering", "enabled", "value"]).ok_or_else(|| {
                HostError::InvalidArgument(
                    "bluetooth.set_discovery requires discovering bool".to_owned(),
                )
            })?;
        self.try_block_on(self.hub.bluetooth().set_discovery(discovering))?
            .map_err(service_err_to_host)?;
        Ok(json!({ "ok": true, "discovering": discovering }))
    }

    fn bluetooth_trust(&self, params: &Value) -> HostResult<Value> {
        let address = extract_str_at(params, &["address", "mac"], 0).ok_or_else(|| {
            HostError::InvalidArgument("bluetooth.set_trusted requires address".to_owned())
        })?;
        let trusted = extract_bool_at(params, &["trusted", "value"], 1).ok_or_else(|| {
            HostError::InvalidArgument("bluetooth.set_trusted requires trusted bool".to_owned())
        })?;
        self.try_block_on(self.hub.bluetooth().set_trusted(address, trusted))?
            .map_err(service_err_to_host)?;
        Ok(json!({ "ok": true }))
    }
}
