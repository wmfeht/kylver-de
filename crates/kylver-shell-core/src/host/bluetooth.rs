// SPDX-License-Identifier: MIT

//! Validate and apply Bluetooth adapter and device requests.

use kylver_services::bluetooth::validate_bluetooth_address;

use super::settings::{SettingsRequest, parse_bool_arg};
use super::transport::HostTransport;
use super::{CommandResult, HostRuntime};

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn handle_settings_bluetooth_command(
        &mut self,
        request: SettingsRequest<'_>,
    ) -> CommandResult {
        let action = request.action;
        match action {
            "bluetooth-status" => serde_json::to_value(self.hub.bluetooth().snapshot())
                .map_err(|err| format!("failed to serialize bluetooth snapshot: {err}")),

            "bluetooth-set-powered" | "bluetooth-set-discoverable" | "bluetooth-set-discovery" => {
                self.bluetooth_adapter(request)
            }
            "bluetooth-connect"
            | "bluetooth-disconnect"
            | "bluetooth-pair"
            | "bluetooth-trust"
            | "bluetooth-remove" => self.bluetooth_device(request),
            other => Err(format!("unknown settings command `{other}`")),
        }
    }

    fn bluetooth_adapter(&self, request: SettingsRequest<'_>) -> CommandResult {
        let value = request.enabled()?;
        let action = request.action;
        let bluetooth = self.hub.bluetooth();
        let field = match action {
            "bluetooth-set-powered" => {
                self.block_on_settings_future(action, bluetooth.set_powered(value))?
                    .map_err(|err| err.to_string())?;
                "powered"
            }
            "bluetooth-set-discoverable" => {
                self.block_on_settings_future(action, bluetooth.set_discoverable(value))?
                    .map_err(|err| err.to_string())?;
                "discoverable"
            }
            "bluetooth-set-discovery" => {
                self.block_on_settings_future(action, bluetooth.set_discovery(value))?
                    .map_err(|err| err.to_string())?;
                "discovering"
            }
            other => return Err(format!("unknown settings command `{other}`")),
        };
        self.hub.sync_service_snapshots();
        Ok(serde_json::json!({"ok":true,(field):value}))
    }

    fn bluetooth_device(&self, request: SettingsRequest<'_>) -> CommandResult {
        let SettingsRequest { action, args } = request;
        let addr = validate_bluetooth_address(request.required("address")?)
            .map_err(|err| err.to_string())?;
        let bluetooth = self.hub.bluetooth();
        match action {
            "bluetooth-connect" => {
                self.block_on_settings_future(action, bluetooth.connect(&addr))?
            }
            "bluetooth-disconnect" => {
                self.block_on_settings_future(action, bluetooth.disconnect(&addr))?
            }
            "bluetooth-pair" => self.block_on_settings_future(action, bluetooth.pair(&addr))?,
            "bluetooth-remove" => self.block_on_settings_future(action, bluetooth.remove(&addr))?,
            "bluetooth-trust" => {
                let trusted = parse_bool_arg(args.get(1).map(String::as_str)).ok_or_else(|| {
                    "bluetooth-trust requires [address, \"true\"|\"false\"]".to_owned()
                })?;
                self.block_on_settings_future(
                    "bluetooth-trust",
                    self.hub.bluetooth().set_trusted(&addr, trusted),
                )?
                .map_err(|err| err.to_string())?;
                self.hub.sync_service_snapshots();

                return Ok(serde_json::json!({ "ok": true, "address": addr, "trusted": trusted }));
            }
            other => return Err(format!("unknown settings command `{other}`")),
        }
        .map_err(|err| err.to_string())?;
        self.hub.sync_service_snapshots();
        Ok(serde_json::json!({"ok":true,"address":addr}))
    }
}
