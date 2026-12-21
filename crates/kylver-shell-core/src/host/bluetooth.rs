// SPDX-License-Identifier: MIT

use std::time::Duration;

use kylver_services::ServiceHub;
use kylver_services::bluetooth::validate_bluetooth_address;

use super::commands::encode_shell_command_reply;
use super::settings::{SettingsRequest, parse_bool_arg};
use super::transport::HostTransport;
use super::{CommandResult, CommandRoute, DeferredShellReply, HostRuntime};

const DEFERRED_BLUETOOTH_TIMEOUT: Duration = Duration::from_secs(10);

enum BluetoothSettingsOp {
    SetPowered(bool),
    SetDiscoverable(bool),
    SetDiscovery(bool),
    Connect(String),
    Disconnect(String),
    Pair(String),
    CancelPairing(String),
    Remove(String),
    SetTrusted { address: String, trusted: bool },
}

fn parse_bluetooth_settings_op(
    request: SettingsRequest<'_>,
) -> Result<BluetoothSettingsOp, String> {
    let SettingsRequest { action, args } = request;
    match action {
        "bluetooth-set-powered" => Ok(BluetoothSettingsOp::SetPowered(request.enabled()?)),
        "bluetooth-set-discoverable" => {
            Ok(BluetoothSettingsOp::SetDiscoverable(request.enabled()?))
        }
        "bluetooth-set-discovery" => Ok(BluetoothSettingsOp::SetDiscovery(request.enabled()?)),
        "bluetooth-connect" => Ok(BluetoothSettingsOp::Connect(parse_mac(request)?)),
        "bluetooth-disconnect" => Ok(BluetoothSettingsOp::Disconnect(parse_mac(request)?)),
        "bluetooth-pair" => Ok(BluetoothSettingsOp::Pair(parse_mac(request)?)),
        "bluetooth-cancel-pairing" => Ok(BluetoothSettingsOp::CancelPairing(parse_mac(request)?)),
        "bluetooth-remove" => Ok(BluetoothSettingsOp::Remove(parse_mac(request)?)),
        "bluetooth-trust" => {
            let address = parse_mac(request)?;
            let trusted = parse_bool_arg(args.get(1).map(String::as_str)).ok_or_else(|| {
                "bluetooth-trust requires [address, \"true\"|\"false\"]".to_owned()
            })?;
            Ok(BluetoothSettingsOp::SetTrusted { address, trusted })
        }
        other => Err(format!("unknown settings command `{other}`")),
    }
}

fn parse_mac(request: SettingsRequest<'_>) -> Result<String, String> {
    validate_bluetooth_address(request.required("address")?).map_err(|err| err.to_string())
}

async fn execute_bluetooth_settings_op(hub: &ServiceHub, op: BluetoothSettingsOp) -> CommandResult {
    let bluetooth = hub.bluetooth();
    let reply = match op {
        BluetoothSettingsOp::SetPowered(value) => {
            bluetooth
                .set_powered(value)
                .await
                .map_err(|err| err.to_string())?;
            serde_json::json!({ "ok": true, "powered": value })
        }
        BluetoothSettingsOp::SetDiscoverable(value) => {
            bluetooth
                .set_discoverable(value)
                .await
                .map_err(|err| err.to_string())?;
            serde_json::json!({ "ok": true, "discoverable": value })
        }
        BluetoothSettingsOp::SetDiscovery(value) => {
            bluetooth
                .set_discovery(value)
                .await
                .map_err(|err| err.to_string())?;
            serde_json::json!({ "ok": true, "discovering": value })
        }
        BluetoothSettingsOp::Connect(addr) => {
            bluetooth
                .connect(&addr)
                .await
                .map_err(|err| err.to_string())?;
            serde_json::json!({ "ok": true, "address": addr })
        }
        BluetoothSettingsOp::Disconnect(addr) => {
            bluetooth
                .disconnect(&addr)
                .await
                .map_err(|err| err.to_string())?;
            serde_json::json!({ "ok": true, "address": addr })
        }
        BluetoothSettingsOp::Pair(addr) => {
            bluetooth.pair(&addr).await.map_err(|err| err.to_string())?;
            serde_json::json!({ "ok": true, "address": addr })
        }
        BluetoothSettingsOp::CancelPairing(addr) => {
            bluetooth
                .cancel_pairing(&addr)
                .await
                .map_err(|err| err.to_string())?;
            serde_json::json!({ "ok": true, "address": addr })
        }
        BluetoothSettingsOp::Remove(addr) => {
            bluetooth
                .remove(&addr)
                .await
                .map_err(|err| err.to_string())?;
            serde_json::json!({ "ok": true, "address": addr })
        }
        BluetoothSettingsOp::SetTrusted { address, trusted } => {
            bluetooth
                .set_trusted(&address, trusted)
                .await
                .map_err(|err| err.to_string())?;
            serde_json::json!({ "ok": true, "address": address, "trusted": trusted })
        }
    };
    hub.sync_service_snapshots();
    Ok(reply)
}

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn handle_settings_bluetooth_command(
        &mut self,
        request: SettingsRequest<'_>,
    ) -> CommandResult {
        if request.action == "bluetooth-status" {
            return serde_json::to_value(self.hub.bluetooth().snapshot())
                .map_err(|err| format!("failed to serialize bluetooth snapshot: {err}"));
        }
        let op = parse_bluetooth_settings_op(request)?;
        let hub = self.hub.clone();
        self.block_on_settings_future(request.action, execute_bluetooth_settings_op(&hub, op))?
    }

    pub(super) fn dispatch_deferred_bluetooth_settings_command(
        &self,
        route: CommandRoute<'_>,
        args: &[String],
    ) {
        let request = SettingsRequest {
            action: route.action,
            args,
        };
        let op = match parse_bluetooth_settings_op(request) {
            Ok(op) => op,
            Err(err) => {
                self.finish_shell_command_reply(route, Err(err));
                return;
            }
        };
        let Some(reply_tx) = self.sync_reply_tx.clone() else {
            return;
        };
        let seq = route.seq;
        let action_owned = route.action.to_owned();
        let hub = self.hub.clone();
        self.hub.runtime_handle().spawn(async move {
            let result = match tokio::time::timeout(
                DEFERRED_BLUETOOTH_TIMEOUT,
                execute_bluetooth_settings_op(&hub, op),
            )
            .await
            {
                Ok(res) => res,
                Err(_) => Err(format!(
                    "{action_owned} timed out after {}ms",
                    DEFERRED_BLUETOOTH_TIMEOUT.as_millis()
                )),
            };
            if seq == 0 {
                if let Err(err_msg) = result {
                    tracing::debug!(
                        target: super::LOG_TARGET,
                        action = %action_owned,
                        error = %err_msg,
                        "fire-and-forget bluetooth settings command failed"
                    );
                }
                return;
            }
            let (ok, payload) = encode_shell_command_reply(result);
            if reply_tx
                .send(DeferredShellReply { seq, ok, payload })
                .is_err()
            {
                tracing::debug!(
                    target: super::LOG_TARGET,
                    seq,
                    "dropping deferred bluetooth shell_reply because shell event loop shut down"
                );
            }
        });
    }
}
