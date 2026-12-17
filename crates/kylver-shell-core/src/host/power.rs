// SPDX-License-Identifier: MIT

//! Power profile and battery charge limit settings.

use kylver_services::{MAX_CHARGE_LIMIT_PERCENT, MIN_CHARGE_LIMIT_PERCENT};

use super::settings::{parse_bool_arg, parse_non_empty_arg, parse_u8_range_arg};
use super::transport::HostTransport;
use super::{CommandResult, HostRuntime};

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn handle_settings_power_command(
        &mut self,
        action: &str,
        args: &[String],
    ) -> Result<serde_json::Value, String> {
        match action {
            "power-status" => {
                let power = self.hub.power().snapshot();
                let idle_snap = self.hub.idle().snapshot();
                let idle_monitor = self.hub.idle().monitor_status();
                Ok(serde_json::json!({
                    "power": power,
                    "charge_limit_supported": power.charge_limit.supported,
                    "charge_limit_enabled": power.charge_limit.enabled,
                    "charge_limit_pct": power.charge_limit.percent,
                    "stay_awake": idle_snap.stay_awake,
                    "active_inhibitors": idle_snap.app_inhibitors,
                    "idle_monitor": idle_monitor,
                }))
            }

            "power-set-profile" => self.set_profile(args),
            "power-set-charge-limit" => self.set_charge_limit(args),
            other => Err(format!("unknown settings command `{other}`")),
        }
    }

    fn set_profile(&self, args: &[String]) -> CommandResult {
        let profile = parse_non_empty_arg(args.first(), "power-set-profile", "profile")?;
        let invalid_name = profile.starts_with('-') || profile.chars().any(char::is_control);
        if profile.len() > 64 || invalid_name {
            return Err(format!("invalid power profile `{profile}`"));
        }
        if self.hub.is_session_services_running() {
            self.block_on_settings_future(
                "power-set-profile",
                self.hub.power().set_power_profile(profile),
            )?
            .map_err(|err| err.to_string())?;
        } else {
            let mut snap = self.hub.power().snapshot();
            if !snap.power_profiles.available {
                return Err("power-profiles-daemon is offline".to_owned());
            }
            if !snap.power_profiles.profiles.is_empty()
                && !snap.power_profiles.profiles.iter().any(|p| p == profile)
            {
                return Err(format!("unknown power profile `{profile}`"));
            }
            snap.power_profiles.active_profile = profile.to_owned();
            self.hub.power().set_snapshot(snap);
        }
        self.hub.sync_service_snapshots();
        Ok(serde_json::json!({ "ok": true, "profile": profile }))
    }

    fn set_charge_limit(&self, args: &[String]) -> CommandResult {
        let enabled = parse_bool_arg(args.first().map(String::as_str)).ok_or_else(|| {
            "power-set-charge-limit requires [\"true\"|\"false\", percent (50..=95)]".to_owned()
        })?;
        let pct = parse_u8_range_arg(
            args.get(1),
            MIN_CHARGE_LIMIT_PERCENT,
            MAX_CHARGE_LIMIT_PERCENT,
            "power-set-charge-limit requires percent in 50..=95",
        )?;
        let power = self.hub.power().clone();
        let updated = self
            .block_on_settings_future(
                "power-set-charge-limit",
                self.hub
                    .spawn_blocking(move || power.set_charge_limit(enabled, Some(pct))),
            )?
            .map_err(|err| format!("power charge limit task failed: {err}"))?
            .map_err(|err| err.to_string())?;
        self.hub.sync_service_snapshots();
        Ok(serde_json::json!({ "ok": true, "charge_limit": updated }))
    }
}
