// SPDX-License-Identifier: MIT

use std::sync::{Mutex, Weak};

use kylver_luau::{ExtensionManager, HostError, HostResult, ServiceDomain};
use kylver_services::ServiceHub;
use kylver_services::bluetooth::{DeviceCommand, DeviceOpOutcome};
use serde_json::{Value, json};

use crate::surface::{ShellAction, ShellDispatcher};

use super::arguments::{extract_bool, extract_bool_at, extract_str, extract_str_at};
use super::{
    FAST_BRIDGE_OP_TIMEOUT, LOG_TARGET, RealHostBridge, serialize_json, service_err_to_host,
    snapshot_domain_to_json,
};

const BLUETOOTH_EXT_ID: &str = "kylver.bluetooth";
const BLUETOOTH_ERROR_TOPIC: &str = "bluetooth.error";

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
            "connect" => self.bluetooth_device_op(&params, "connect", DeviceCommand::Connect),
            "disconnect" => {
                self.bluetooth_device_op(&params, "disconnect", DeviceCommand::Disconnect)
            }
            "pair" => self.bluetooth_device_op(&params, "pair", DeviceCommand::Pair),
            "remove" => self.bluetooth_device_op(&params, "remove", DeviceCommand::Remove),
            "set_trusted" => self.bluetooth_trust(&params),
            other => Err(HostError::Unsupported(format!("service.bluetooth.{other}"))),
        }
    }

    fn require_live_bluetooth(&self) -> HostResult<()> {
        if self.offline_io_sandbox || !self.hub.bluetooth().is_connected() {
            return Err(HostError::OperationFailed(
                "Bluetooth service is offline".to_owned(),
            ));
        }
        Ok(())
    }

    fn bluetooth_power(&self, params: &Value) -> HostResult<Value> {
        let powered = extract_bool(params, &["powered", "enabled", "value"]).ok_or_else(|| {
            HostError::InvalidArgument("bluetooth.set_powered requires powered bool".to_owned())
        })?;
        self.require_live_bluetooth()?;
        self.hub
            .bluetooth()
            .precheck_powered()
            .map_err(service_err_to_host)?;

        let hub = self.hub.clone();
        let weak_ext = self.weak_extensions();
        let dispatcher = self.dispatcher.clone();
        self.hub.runtime_handle().spawn(async move {
            let result = hub.bluetooth().set_powered(powered).await;
            finish_async_bluetooth_op(
                &hub,
                &weak_ext,
                &dispatcher,
                "bluetooth.set_powered",
                result,
            );
        });
        Ok(json!({ "ok": true, "powered": powered, "pending": true }))
    }

    fn bluetooth_discovery(&self, params: &Value) -> HostResult<Value> {
        let discovering =
            extract_bool(params, &["discovering", "enabled", "value"]).ok_or_else(|| {
                HostError::InvalidArgument(
                    "bluetooth.set_discovery requires discovering bool".to_owned(),
                )
            })?;
        self.require_live_bluetooth()?;
        let should_run = self
            .hub
            .bluetooth()
            .precheck_discovery(discovering)
            .map_err(service_err_to_host)?;
        if !should_run {
            return Ok(json!({ "ok": true, "discovering": false }));
        }

        let hub = self.hub.clone();
        let weak_ext = self.weak_extensions();
        let dispatcher = self.dispatcher.clone();
        self.hub.runtime_handle().spawn(async move {
            let result = hub.bluetooth().set_discovery(discovering).await;
            finish_async_bluetooth_op(
                &hub,
                &weak_ext,
                &dispatcher,
                "bluetooth.set_discovery",
                result,
            );
        });
        Ok(json!({ "ok": true, "discovering": discovering, "pending": true }))
    }

    fn bluetooth_device_op(
        &self,
        params: &Value,
        method: &'static str,
        command: DeviceCommand,
    ) -> HostResult<Value> {
        let address = extract_str(params, &["address", "mac"]).ok_or_else(|| {
            HostError::InvalidArgument(format!("bluetooth.{method} requires address"))
        })?;
        self.dispatch_bluetooth_device_command(address, method, command)
    }

    fn bluetooth_trust(&self, params: &Value) -> HostResult<Value> {
        let address = extract_str_at(params, &["address", "mac"], 0).ok_or_else(|| {
            HostError::InvalidArgument("bluetooth.set_trusted requires address".to_owned())
        })?;
        let trusted = extract_bool_at(params, &["trusted", "value"], 1).ok_or_else(|| {
            HostError::InvalidArgument("bluetooth.set_trusted requires trusted bool".to_owned())
        })?;
        self.dispatch_bluetooth_device_command(
            address,
            "set_trusted",
            DeviceCommand::SetTrusted(trusted),
        )
    }

    fn dispatch_bluetooth_device_command(
        &self,
        address: &str,
        method: &'static str,
        command: DeviceCommand,
    ) -> HostResult<Value> {
        self.require_live_bluetooth()?;
        let hub = self.hub.clone();
        let weak_ext = self.weak_extensions();
        let dispatcher = self.dispatcher.clone();
        let rt = self.hub.runtime_handle();
        let op_name = format!("bluetooth.{method}");
        self.hub
            .bluetooth()
            .enqueue_device_command(&rt, address, command, move |outcome| {
                finish_async_bluetooth_outcome(&hub, &weak_ext, &dispatcher, &op_name, outcome);
            })
            .map_err(service_err_to_host)?;
        Ok(json!({ "ok": true, "pending": true }))
    }
}

fn finish_async_bluetooth_op(
    hub: &ServiceHub,
    weak_ext: &Option<Weak<Mutex<ExtensionManager>>>,
    dispatcher: &ShellDispatcher,
    op_name: &str,
    result: Result<(), kylver_services::ServiceError>,
) {
    let outcome = match result {
        Ok(()) => DeviceOpOutcome::Completed,
        Err(err) => DeviceOpOutcome::Failed(err),
    };
    finish_async_bluetooth_outcome(hub, weak_ext, dispatcher, op_name, outcome);
}

pub(super) fn finish_async_bluetooth_outcome(
    hub: &ServiceHub,
    weak_ext: &Option<Weak<Mutex<ExtensionManager>>>,
    dispatcher: &ShellDispatcher,
    op_name: &str,
    outcome: DeviceOpOutcome,
) {
    hub.sync_service_snapshots();
    match outcome {
        DeviceOpOutcome::Completed => {}
        DeviceOpOutcome::Skipped(reason) => {
            tracing::debug!(
                target: LOG_TARGET,
                operation = op_name,
                reason = %reason,
                "skipped queued Bluetooth operation"
            );
        }
        DeviceOpOutcome::Failed(err) => {
            let message = err.to_string();
            tracing::warn!(
                target: LOG_TARGET,
                operation = op_name,
                error = %message,
                "async Bluetooth D-Bus operation failed"
            );
            notify_bluetooth_async_error(hub, weak_ext, dispatcher, op_name, message);
        }
    }
}

fn lookup_bluetooth_handle(
    ext_arc: &Mutex<ExtensionManager>,
) -> Option<kylver_luau::ExtensionHandle> {
    let mgr = ext_arc
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    mgr.extension_handle(BLUETOOTH_EXT_ID)
}

fn deliver_bluetooth_error(
    handle: kylver_luau::ExtensionHandle,
    dispatcher: &ShellDispatcher,
    op_name: &str,
    error: String,
) {
    let payload = json!({
        "error": error,
        "operation": op_name,
    });
    let disp = dispatcher.clone();
    let _ = handle.spawn_event_if_idle(BLUETOOTH_ERROR_TOPIC.to_owned(), payload, move |changed| {
        if changed {
            disp.dispatch(ShellAction::RequestRedraw);
        }
    });
}

fn notify_bluetooth_async_error(
    hub: &ServiceHub,
    weak_ext: &Option<Weak<Mutex<ExtensionManager>>>,
    dispatcher: &ShellDispatcher,
    op_name: &str,
    error: String,
) {
    let Some(ext_arc) = weak_ext.as_ref().and_then(Weak::upgrade) else {
        return;
    };
    let handle = match ext_arc.try_lock() {
        Ok(mgr) => mgr.extension_handle(BLUETOOTH_EXT_ID),
        Err(std::sync::TryLockError::Poisoned(p)) => {
            p.into_inner().extension_handle(BLUETOOTH_EXT_ID)
        }
        Err(std::sync::TryLockError::WouldBlock) => {
            let ext = ext_arc.clone();
            let disp = dispatcher.clone();
            let op = op_name.to_owned();
            drop(hub.spawn_blocking(move || {
                if let Some(handle) = lookup_bluetooth_handle(&ext) {
                    deliver_bluetooth_error(handle, &disp, &op, error);
                }
            }));
            return;
        }
    };
    if let Some(handle) = handle {
        deliver_bluetooth_error(handle, dispatcher, op_name, error);
    }
}
