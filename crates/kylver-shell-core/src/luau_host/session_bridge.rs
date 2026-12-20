// SPDX-License-Identifier: MIT

//! Live idle and lock status and session controls.

use kylver_luau::{HostError, HostResult};
use kylver_services::idle::LockStatusSnapshot;
use serde_json::{Value, json};

use super::arguments::extract_bool;
use super::{RealHostBridge, service_err_to_host, snapshots::idle_snapshot};
use crate::surface::ShellAction;

impl RealHostBridge {
    pub(super) fn effective_lock_status(&self) -> LockStatusSnapshot {
        let (live, synced) = self.hub.idle().lock_status_with_sync();
        if synced {
            return live;
        }
        let raw = self.hub.snapshot().compositor;
        LockStatusSnapshot {
            locked: raw.raw().locked,
            secure: false,
            dpms_on: raw.raw().dpms_on,
        }
    }

    pub(super) fn live_idle_status_json(&self) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        let mut status = self.hub.idle().monitor_status();
        // Keep timeout/policy fields synced with live config even when running without IdleDaemon
        // (e.g. offline tests).
        if status.last_event == "service-ready" {
            status.screensaver = snap.config.idle.screensaver_secs;
            status.dpms_secs = snap.config.idle.dpms_secs;
            status.lock = snap.config.idle.lock_secs;
            status.suspend_secs = snap.config.idle.suspend_secs;
            status.dim_percent = snap.config.idle.dim_percent;
            status.suspend_on_battery_only = snap.config.idle.suspend_on_battery_only;
        }
        let active_inhibitors = self.hub.idle().snapshot().active_inhibitors;
        let mut val = idle_snapshot(&snap, &status)?;
        if let Some(obj) = val.as_object_mut() {
            obj.entry("stay_awake")
                .or_insert_with(|| json!(status.stay_awake));
            obj.entry("active_inhibitors")
                .or_insert_with(|| json!(active_inhibitors));
            obj.entry("app_inhibitors")
                .or_insert_with(|| json!(status.app_inhibitors));
            obj.entry("dpms_secs")
                .or_insert_with(|| json!(status.dpms_secs));
            obj.entry("suspend_secs")
                .or_insert_with(|| json!(status.suspend_secs));
            obj.entry("dpms_off")
                .or_insert_with(|| json!(status.dpms_off));
        }
        Ok(val)
    }

    pub(super) fn handle_idle_call(&self, method: &str, params: Value) -> HostResult<Value> {
        match method {
            "snapshot" | "status" | "read" | "monitor_status" => self.live_idle_status_json(),
            "is_inhibited" => {
                let inhibited = self.hub.idle().snapshot().is_inhibited()
                    || self.hub.idle().monitor_status().is_inhibited()
                    || !self
                        .hub
                        .snapshot()
                        .compositor
                        .raw()
                        .wayland_inhibitors
                        .is_empty();
                Ok(json!(inhibited))
            }
            "set_inhibited" | "set_stay_awake" | "set_enabled" => {
                let enabled = extract_bool(&params, &["inhibited", "enabled", "value"])
                    .ok_or_else(|| {
                        HostError::InvalidArgument("idle.set_inhibited requires boolean".to_owned())
                    })?;
                let _ = self
                    .try_block_on(self.hub.idle().set_inhibited(enabled))?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                self.live_idle_status_json()
            }
            "toggle" | "toggle_stay_awake" | "toggle_enabled" => {
                let _ = self
                    .try_block_on(self.hub.idle().toggle())?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                self.live_idle_status_json()
            }
            other => Err(HostError::Unsupported(format!("service.idle.{other}"))),
        }
    }

    pub(super) fn handle_lock_call(&self, method: &str) -> HostResult<Value> {
        match method {
            "status" | "snapshot" | "read" => {
                let status = self.effective_lock_status();
                Ok(json!({
                    "locked": status.locked,
                    "secure": status.secure,
                    "dpms_on": status.dpms_on,
                }))
            }
            "is_locked" => Ok(json!(self.effective_lock_status().locked)),
            "lock" => {
                self.dispatcher.dispatch(ShellAction::RequestLock);
                Ok(json!(true))
            }
            other => Err(HostError::Unsupported(format!("lock.{other}"))),
        }
    }
}
