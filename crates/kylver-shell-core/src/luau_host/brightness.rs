// SPDX-License-Identifier: MIT

//! Select explicit, focused or fallback monitor brightness and request lazy refresh.

use kylver_luau::{HostError, HostResult};
use kylver_services::ShellSnapshot;
use serde_json::{Value, json};

use super::arguments::{extract_f64, extract_i64, extract_str, extract_str_at, extract_u64};
use super::{RealHostBridge, serialize_json};

impl RealHostBridge {
    pub(super) fn brightness_get(&self, snap: &ShellSnapshot, params: &Value) -> HostResult<Value> {
        let connector_opt = extract_str(params, &["connector", "monitor", "name", "output"])
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(connector) = connector_opt {
            return self.connector_brightness(snap, connector);
        }

        let preferred = self
            .preferred_display(snap)
            .or_else(|| available_display(snap).map(|info| (info.connector.as_str(), info)));
        if let Some((name, info)) = preferred {
            let _ = self.hub.monitors().request_connector_refresh_if_stale(name);
            return serialize_json(info);
        }

        if snap.monitor.display_backlight.available {
            return serialize_json(&snap.monitor.display_backlight);
        }

        serialize_json(&kylver_services::BacklightStatus {
            available: false,
            percent: 100,
            device: None,
        })
    }

    fn connector_brightness(&self, snap: &ShellSnapshot, connector: &str) -> HostResult<Value> {
        let _ = self
            .hub
            .monitors()
            .request_connector_refresh_if_stale(connector);
        if let Some(info) = snap
            .brightness_by_connector
            .get(connector)
            .cloned()
            .or_else(|| self.hub.monitors().get_cached(connector))
        {
            return serialize_json(&info);
        }
        if kylver_services::is_internal_connector(connector)
            && snap.monitor.display_backlight.available
        {
            let bl = &snap.monitor.display_backlight;
            let backend = match &bl.device {
                Some(device) => kylver_services::BrightnessBackend::Sysfs {
                    device: device.clone(),
                },
                None => kylver_services::BrightnessBackend::Unavailable,
            };
            return serialize_json(&kylver_services::DisplayBrightnessInfo {
                connector: connector.to_owned(),
                available: bl.available,
                percent: bl.percent,
                backend,
            });
        }

        serialize_json(&kylver_services::DisplayBrightnessInfo::unavailable(
            connector,
        ))
    }

    fn preferred_display<'a>(
        &self,
        snap: &'a ShellSnapshot,
    ) -> Option<(&'a str, &'a kylver_services::DisplayBrightnessInfo)> {
        let focused = snap.compositor.focused_output()?;
        let info = snap.brightness_by_connector.get(&focused.name)?;
        if info.available || self.offline_io_sandbox {
            return Some((&focused.name, info));
        }
        if self.hub.monitors().is_offline() || !focused.internal {
            return Some((&focused.name, info));
        }
        None
    }

    pub(super) fn brightness_set(&self, snap: &ShellSnapshot, params: &Value) -> HostResult<Value> {
        let pct = extract_u64(params, &["percent", "value", "brightness"])
            .and_then(|v| u32::try_from(v).ok())
            .or_else(|| {
                extract_f64(params, &["percent", "value", "brightness"]).and_then(|v| {
                    if v.is_finite() && v >= 0.0 {
                        Some(v.round() as u32)
                    } else {
                        None
                    }
                })
            })
            .ok_or_else(|| {
                HostError::InvalidArgument("brightness_set requires percent (1..=100)".to_owned())
            })?;
        let connector_opt = extract_str_at(params, &["connector", "monitor", "name", "output"], 1)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let target_output = connector_opt.or_else(|| focused_connector(snap));
        let missing = target_output.is_none() && snap.brightness_by_connector.is_empty();
        if self.offline_io_sandbox && missing {
            return Err(HostError::OperationFailed(
                "backlight control unavailable in offline sandbox".to_owned(),
            ));
        }

        let entry = self
            .hub
            .monitors()
            .set_monitor_brightness(target_output, pct)
            .map_err(HostError::OperationFailed)?;
        Ok(monitor_brightness_entry_to_json(&entry))
    }

    pub(super) fn brightness_adjust(
        &self,
        snap: &ShellSnapshot,
        params: &Value,
    ) -> HostResult<Value> {
        let delta = extract_i64(params, &["delta", "step"])
            .and_then(|v| i32::try_from(v).ok())
            .or_else(|| {
                extract_f64(params, &["delta", "step"]).and_then(|v| {
                    if v.is_finite() {
                        Some(v.round() as i32)
                    } else {
                        None
                    }
                })
            })
            .ok_or_else(|| {
                HostError::InvalidArgument("brightness_adjust requires delta".to_owned())
            })?;
        let connector_opt = extract_str_at(params, &["connector", "monitor", "name", "output"], 1)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let target = connector_opt
            .or_else(|| focused_connector(snap))
            .or_else(|| available_display(snap).map(|info| info.connector.as_str()));
        if let Some(connector) = target {
            let updated = self
                .hub
                .adjust_connector_brightness(connector, delta)
                .map_err(HostError::OperationFailed)?;
            return serialize_json(&updated);
        }

        if self.offline_io_sandbox || self.hub.monitors().is_offline() {
            return Err(HostError::OperationFailed(
                "backlight control unavailable in offline sandbox".to_owned(),
            ));
        }
        let status = self
            .hub
            .adjust_display_brightness(delta)
            .map_err(HostError::OperationFailed)?;
        serialize_json(&status)
    }
}

fn focused_connector(snap: &ShellSnapshot) -> Option<&str> {
    let focused = snap.compositor.focused_output()?;
    let info = snap.brightness_by_connector.get(&focused.name)?;
    info.available.then_some(focused.name.as_str())
}

fn available_display(snap: &ShellSnapshot) -> Option<&kylver_services::DisplayBrightnessInfo> {
    snap.brightness_by_connector
        .values()
        .find(|info| info.available)
}

fn monitor_brightness_entry_to_json(entry: &kylver_services::MonitorBrightnessEntry) -> Value {
    json!({
        "connector": entry.output_name,
        "output_name": entry.output_name,
        "available": entry.available,
        "percent": entry.percent,
        "backend": entry.backend,
        "device": entry.device,
    })
}
