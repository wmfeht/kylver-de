// SPDX-License-Identifier: MIT

//! Clock, configuration, launcher and system tray services.

use kylver_luau::{HostError, HostResult, ServiceDomain};
use kylver_services::tz;
use serde_json::{Value, json};

use super::arguments::{extract_f64_at, extract_i64, extract_i64_at, extract_str, extract_str_at};
use super::{RealHostBridge, serialize_json, service_err_to_host, snapshot_domain_to_json};
use crate::surface::ShellAction;

impl RealHostBridge {
    pub(super) fn handle_clock_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" | "now" => {
                snapshot_domain_to_json(&snap, ServiceDomain::Clock)
            }
            "format" => {
                let fmt = extract_str(&params, &["format", "fmt"]).unwrap_or("%H:%M");
                let now = chrono::Local::now();
                Ok(json!(now.format(fmt).to_string()))
            }
            other => Err(HostError::Unsupported(format!("service.clock.{other}"))),
        }
    }

    pub(super) fn handle_config_call(&self, method: &str, _params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" | "get" => {
                snapshot_domain_to_json(&snap, ServiceDomain::Config)
            }
            "reload" => {
                let cfg = self.hub.reload_config();
                serialize_json(&cfg)
            }
            other => Err(HostError::Unsupported(format!("service.config.{other}"))),
        }
    }

    pub(super) fn handle_launcher_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" => {
                snapshot_domain_to_json(&snap, ServiceDomain::Launcher)
            }
            "toggle" => {
                let route = extract_str(&params, &["route"]).map(str::to_owned);
                self.dispatcher.dispatch(ShellAction::ToggleLauncher(route));
                Ok(json!({ "ok": true }))
            }
            "show" | "summon" => {
                let route = extract_str(&params, &["route"]).map(str::to_owned);
                self.dispatcher.dispatch(ShellAction::ShowLauncher(route));
                Ok(json!({ "ok": true }))
            }
            "close" | "hide" => {
                self.dispatcher.dispatch(ShellAction::HideLauncher);
                Ok(json!({ "ok": true }))
            }
            "settings" => {
                let page = extract_str(&params, &["page"])
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(str::to_owned);
                self.dispatcher.dispatch(ShellAction::OpenSettings(page));
                Ok(json!({ "ok": true }))
            }
            "is_visible" => {
                let visible = self
                    .popups
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .active_popout_owner()
                    == Some(crate::host::DEFAULT_LAUNCHER_PANEL_ID);
                Ok(json!(visible))
            }
            other => Err(HostError::Unsupported(format!("service.launcher.{other}"))),
        }
    }

    pub(super) fn handle_tray_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" => snapshot_domain_to_json(&snap, ServiceDomain::Tray),
            "items" => Ok(snap.tray.items_json()),
            "activate" => {
                let id = extract_str_at(&params, &["id", "item_id"], 0).ok_or_else(|| {
                    HostError::InvalidArgument("tray.activate requires id".to_owned())
                })?;
                let x = extract_i64_at(&params, &["x"], 1).unwrap_or(0) as i32;
                let y = extract_i64_at(&params, &["y"], 2).unwrap_or(0) as i32;
                self.try_block_on(self.hub.tray().activate(id, x, y))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "secondary_activate" => {
                let id = extract_str_at(&params, &["id", "item_id"], 0).ok_or_else(|| {
                    HostError::InvalidArgument("tray.secondary_activate requires id".to_owned())
                })?;
                let x = extract_i64_at(&params, &["x"], 1).unwrap_or(0) as i32;
                let y = extract_i64_at(&params, &["y"], 2).unwrap_or(0) as i32;
                self.try_block_on(self.hub.tray().secondary_activate(id, x, y))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "scroll" => {
                let id = extract_str_at(&params, &["id", "item_id"], 0).ok_or_else(|| {
                    HostError::InvalidArgument("tray.scroll requires id".to_owned())
                })?;
                let delta = extract_i64_at(&params, &["delta"], 1).unwrap_or(0) as i32;
                let orientation =
                    extract_str_at(&params, &["orientation"], 2).unwrap_or("vertical");
                self.try_block_on(self.hub.tray().scroll(id, delta, orientation))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "open_dbusmenu" => {
                let id = extract_str(&params, &["id", "item_id"]).ok_or_else(|| {
                    HostError::InvalidArgument("tray.open_dbusmenu requires id".to_owned())
                })?;
                let menu = self
                    .try_block_on(self.hub.tray().open_dbusmenu(id))?
                    .map_err(service_err_to_host)?;
                serialize_json(&menu)
            }
            "click_menu_item" => {
                let id = extract_str_at(&params, &["id", "item_id"], 0).ok_or_else(|| {
                    HostError::InvalidArgument("tray.click_menu_item requires id".to_owned())
                })?;
                let menu_id = extract_i64_at(&params, &["menu_id"], 1).ok_or_else(|| {
                    HostError::InvalidArgument("tray.click_menu_item requires menu_id".to_owned())
                })? as i32;
                self.try_block_on(self.hub.tray().click_menu_item(id, menu_id))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "context_menu_fallback" => {
                let id = extract_str_at(&params, &["id", "item_id"], 0).ok_or_else(|| {
                    HostError::InvalidArgument("tray.context_menu_fallback requires id".to_owned())
                })?;
                let x = extract_i64_at(&params, &["x"], 1).unwrap_or(0) as i32;
                let y = extract_i64_at(&params, &["y"], 2).unwrap_or(0) as i32;
                self.try_block_on(self.hub.tray().context_menu_fallback(id, x, y))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            other => Err(HostError::Unsupported(format!("service.tray.{other}"))),
        }
    }
}

impl RealHostBridge {
    pub(super) fn query_timezone(&self, action: &str, params: Value) -> HostResult<Value> {
        let now_secs = extract_i64(&params, &["unix_secs", "timestamp"])
            .unwrap_or_else(|| chrono::Utc::now().timestamp());
        match action {
            "list" | "list_zones" => Ok(json!(tz::list_zones())),
            "info" | "zone_info" => {
                let iana = extract_str(&params, &["zone", "iana", "tz"]).ok_or_else(|| {
                    HostError::InvalidArgument("tz.info requires `zone`".to_owned())
                })?;
                let info = tz::zone_info_at(iana, now_secs).ok_or_else(|| {
                    HostError::InvalidArgument(format!("unknown timezone `{iana}`"))
                })?;
                serialize_json(&info)
            }
            "offset" | "offset_secs" => {
                let iana = extract_str(&params, &["zone", "iana", "tz"]).ok_or_else(|| {
                    HostError::InvalidArgument("tz.offset requires `zone`".to_owned())
                })?;
                let offset = tz::zone_offset_secs(iana, now_secs).ok_or_else(|| {
                    HostError::InvalidArgument(format!("unknown timezone `{iana}`"))
                })?;
                Ok(json!(offset))
            }
            "format" => {
                let iana =
                    extract_str_at(&params, &["zone", "iana", "tz"], 0).ok_or_else(|| {
                        HostError::InvalidArgument("tz.format requires `zone`".to_owned())
                    })?;
                let fmt = extract_str_at(&params, &["format", "fmt"], 1).unwrap_or("%H:%M");
                let formatted = tz::format_in_zone(iana, now_secs, fmt).ok_or_else(|| {
                    HostError::InvalidArgument(format!("unknown timezone `{iana}`"))
                })?;
                Ok(json!(formatted))
            }
            "solar" | "solar_position" => {
                let lat = extract_f64_at(&params, &["lat", "latitude"], 0).unwrap_or(0.0);
                let lon = extract_f64_at(&params, &["lon", "longitude"], 1).unwrap_or(0.0);
                serialize_json(&tz::solar_position(now_secs, lat, lon))
            }
            "daylight" | "daylight_times" => {
                let lat = extract_f64_at(&params, &["lat", "latitude"], 0).unwrap_or(0.0);
                let lon = extract_f64_at(&params, &["lon", "longitude"], 1).unwrap_or(0.0);
                serialize_json(&tz::daylight_times(now_secs, lat, lon))
            }
            "lunar" | "lunar_phase" => serialize_json(&tz::lunar_phase(now_secs)),
            other => Err(HostError::Unsupported(format!("tz_query({other})"))),
        }
    }
}
