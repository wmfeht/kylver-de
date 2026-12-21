// SPDX-License-Identifier: MIT

//! Keyboard backlight reads and bounded adjustments.

use kylver_luau::{HostError, HostResult};
use kylver_services::ShellSnapshot;
use serde_json::Value;

use super::arguments::{parse_json_strict_i32, parse_json_strict_u32};
use super::{FAST_BRIDGE_OP_TIMEOUT, RealHostBridge, serialize_json};

impl RealHostBridge {
    pub(super) fn kbd_brightness_get(&self, snap: &ShellSnapshot) -> HostResult<Value> {
        if snap.monitor.kbd_backlight.available || self.offline_backlight() {
            return serialize_json(&snap.monitor.kbd_backlight);
        }
        let status = self
            .try_block_on_timeout(
                FAST_BRIDGE_OP_TIMEOUT,
                "kbd_backlight.get",
                self.hub
                    .spawn_blocking(kylver_services::read_kbd_backlight_status),
            )?
            .map_err(|err| {
                HostError::OperationFailed(format!("kbd backlight read failed: {err}"))
            })?;
        serialize_json(&status)
    }

    fn offline_backlight(&self) -> bool {
        self.offline_io_sandbox || self.hub.monitors().is_offline()
    }

    pub(super) fn kbd_brightness_set(
        &self,
        snap: &ShellSnapshot,
        params: &Value,
    ) -> HostResult<Value> {
        let raw_pct = match params {
            Value::Object(map) => ["percent", "value", "brightness"]
                .iter()
                .find_map(|k| map.get(*k)),
            Value::Array(arr) => arr.first(),
            other if !other.is_null() => Some(other),
            _ => None,
        }
        .ok_or_else(|| {
            HostError::InvalidArgument("kbd_brightness_set requires percent (0..=100)".to_owned())
        })?;
        let pct = parse_json_strict_u32(raw_pct, "kbd_brightness_set percent")?;
        if pct > 100 {
            return Err(HostError::InvalidArgument(format!(
                "kbd_brightness_set expects percent in 0..=100, got {pct}"
            )));
        }
        if self.offline_io_sandbox && !snap.monitor.kbd_backlight.available {
            return Err(HostError::OperationFailed(
                "keyboard backlight control unavailable in offline sandbox".to_owned(),
            ));
        }
        let status = self
            .hub
            .set_kbd_brightness(pct)
            .map_err(HostError::OperationFailed)?;
        serialize_json(&status)
    }

    pub(super) fn kbd_brightness_adjust(
        &self,
        snap: &ShellSnapshot,
        params: &Value,
    ) -> HostResult<Value> {
        let raw_delta = match params {
            Value::Object(map) => ["delta", "step"].iter().find_map(|k| map.get(*k)),
            Value::Array(arr) => arr.first(),
            other if !other.is_null() => Some(other),
            _ => None,
        }
        .ok_or_else(|| {
            HostError::InvalidArgument("kbd_brightness_adjust requires delta".to_owned())
        })?;
        let delta = parse_json_strict_i32(raw_delta, "kbd_brightness_adjust delta")?;
        if !(-100..=100).contains(&delta) {
            return Err(HostError::InvalidArgument(format!(
                "kbd_brightness_adjust expects delta in -100..=100, got {delta}"
            )));
        }
        if self.offline_io_sandbox && !snap.monitor.kbd_backlight.available {
            return Err(HostError::OperationFailed(
                "keyboard backlight control unavailable in offline sandbox".to_owned(),
            ));
        }
        let status = self
            .hub
            .adjust_kbd_brightness(delta)
            .map_err(HostError::OperationFailed)?;
        serialize_json(&status)
    }
}
