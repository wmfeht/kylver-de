// SPDX-License-Identifier: MIT

//! Settings command routing, shared argument parsing and bounded service calls.

use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};

use kylver_services::pipewire::{VOLUME_MAX, VOLUME_MIN};

use super::transport::HostTransport;
use super::{CommandResult, HostRuntime, SETTINGS_IPC_TIMEOUT};

pub(super) enum SettingsFutureError {
    Timeout(String),
    Panic(String),
}

impl SettingsFutureError {
    fn into_message(self) -> String {
        match self {
            Self::Timeout(msg) | Self::Panic(msg) => msg,
        }
    }
}

pub(super) fn parse_bool_arg(raw: Option<&str>) -> Option<bool> {
    match raw?.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

pub(super) fn parse_non_empty_arg<'a>(
    raw: Option<&'a String>,
    action: &str,
    field: &str,
) -> Result<&'a str, String> {
    raw.map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{action} requires non-empty `{field}` argument"))
}

pub(super) fn parse_u32_arg(raw: Option<&String>, err_msg: &str) -> Result<u32, String> {
    raw.map(|s| s.trim())
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or_else(|| err_msg.to_owned())
}

fn parse_u32_range_arg(
    raw: Option<&String>,
    min: u32,
    max: u32,
    err_msg: &str,
) -> Result<u32, String> {
    let val = parse_u32_arg(raw, err_msg)?;
    if val < min || val > max {
        return Err(err_msg.to_owned());
    }
    Ok(val)
}

pub(super) fn parse_u8_range_arg(
    raw: Option<&String>,
    min: u8,
    max: u8,
    err_msg: &str,
) -> Result<u8, String> {
    let val = raw
        .map(|s| s.trim())
        .and_then(|s| s.parse::<u8>().ok())
        .ok_or_else(|| err_msg.to_owned())?;
    if val < min || val > max {
        return Err(err_msg.to_owned());
    }
    Ok(val)
}

pub(super) fn parse_volume_arg(raw: Option<&String>, action: &str) -> Result<f64, String> {
    let parsed = raw
        .map(|s| s.trim())
        .and_then(|s| s.parse::<f64>().ok())
        .ok_or_else(|| format!("{action} requires finite volume in {VOLUME_MIN}..={VOLUME_MAX}"))?;
    if !parsed.is_finite() || !(VOLUME_MIN..=VOLUME_MAX).contains(&parsed) {
        return Err(format!(
            "{action} volume must be finite and within {VOLUME_MIN}..={VOLUME_MAX}"
        ));
    }
    Ok(parsed)
}

#[derive(Clone, Copy)]
pub(super) struct SettingsRequest<'a> {
    pub(super) action: &'a str,
    pub(super) args: &'a [String],
}

impl<'a> SettingsRequest<'a> {
    pub(super) fn required(self, field: &str) -> Result<&'a str, String> {
        parse_non_empty_arg(self.args.first(), self.action, field)
    }

    pub(super) fn enabled(self) -> Result<bool, String> {
        let Self { action, args } = self;
        let enabled = parse_bool_arg(args.first().map(String::as_str))
            .ok_or_else(|| format!("{action} requires boolean argument (\"true\" or \"false\")"))?;

        Ok(enabled)
    }
}

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn handle_settings_command(
        &mut self,
        action: &str,
        args: &[String],
    ) -> Result<serde_json::Value, String> {
        let request = SettingsRequest { action, args };
        match action {
            "reload-shell-config" => {
                self.hub.reload_config();
                Ok(serde_json::json!({ "ok": true }))
            }
            "list-extensions" => self.list_extensions(),
            "set-extension-enabled" => self.set_extension_enabled(args),
            "reload-extension" => self.reload_extension(args),
            "update-extension-setting" => self.update_extension_setting(args),
            "notifications-status" => self.notifications_status(),

            "set-dnd" => self.set_dnd(request),
            "send-test-notification" => {
                let outcome = self.hub.notifications().send_test_with_outcome();
                Ok(serde_json::json!({
                    "id": outcome.id,
                    "ignored": outcome.ignored,
                    "shown_toast": outcome.shown_toast,
                    "suppression": outcome.suppression,
                }))
            }
            "idle-status" => {
                let snap = self.hub.idle().snapshot();
                Ok(serde_json::json!({
                    "stay_awake": snap.stay_awake,
                    "active_inhibitors": snap.active_inhibitors,
                }))
            }

            "set-stay-awake" | "power-set-stay-awake" => self.set_stay_awake(request),

            "bar-state" => Ok(serde_json::json!({ "hidden": self.bar_hidden })),
            "clear-command-history" => {
                let cleared = self
                    .hub
                    .clear_command_history()
                    .map_err(|err| format!("failed to clear command history: {err}"))?;
                Ok(serde_json::json!({ "ok": true, "cleared": cleared }))
            }
            "clear-launcher-history" => {
                self.hub.clear_launcher_history();
                Ok(serde_json::json!({ "ok": true }))
            }
            "monitors-brightness" => {
                let _ = self.hub.monitors().request_refresh_if_stale();
                let map = self.hub.snapshot().brightness_by_connector;
                serde_json::to_value(&map)
                    .map_err(|err| format!("failed to serialize monitor brightness: {err}"))
            }

            "monitor-set-brightness" => self.set_brightness(request),
            a if a.starts_with("network-") => self.handle_settings_network_command(request),
            a if a.starts_with("bluetooth-") => self.handle_settings_bluetooth_command(request),

            a if a.starts_with("audio-") => self.handle_settings_audio_command(a, args),
            a if a.starts_with("power-") => self.handle_settings_power_command(a, args),
            other => Err(format!("unknown settings command `{other}`")),
        }
    }

    fn notifications_status(&self) -> CommandResult {
        let snap = self.hub.notifications().snapshot();
        Ok(serde_json::json!({
            "dbus_owned": snap.dbus_owned,
            "owner_name": snap.owner_name,
            "dnd": snap.dnd,
            "fullscreen_quiet_active": snap.fullscreen_quiet_active,
            "muted_apps": snap.muted_apps,
        }))
    }

    fn set_dnd(&mut self, request: SettingsRequest<'_>) -> CommandResult {
        let enabled = request.enabled()?;
        let _ = self.hub.notifications().set_dnd(enabled);
        let dnd = self.hub.notifications().is_dnd();
        Ok(serde_json::json!({ "ok": true, "dnd": dnd }))
    }

    fn set_stay_awake(&mut self, request: SettingsRequest<'_>) -> CommandResult {
        let enabled = request.enabled()?;
        let next = self
            .hub
            .set_stay_awake(enabled)
            .map_err(|err| err.to_string())?;
        Ok(serde_json::json!({ "ok": true, "stay_awake": next.stay_awake }))
    }

    fn set_brightness(&self, request: SettingsRequest<'_>) -> CommandResult {
        let connector = request.required("connector")?;
        let percent = parse_u32_range_arg(
            request.args.get(1),
            0,
            100,
            "monitor-set-brightness requires [connector, percent (0..=100)]",
        )?;
        let updated = self.hub.set_connector_brightness(connector, percent)?;
        serde_json::to_value(&updated)
            .map_err(|err| format!("failed to serialize brightness update: {err}"))
    }

    pub(super) fn block_on_settings_future<F, R>(&self, op_name: &str, fut: F) -> Result<R, String>
    where
        F: Future<Output = R> + Send,
        R: Send,
    {
        self.block_on_settings_future_typed(op_name, fut)
            .map_err(SettingsFutureError::into_message)
    }

    pub(super) fn block_on_settings_future_typed<F, R>(
        &self,
        op_name: &str,
        fut: F,
    ) -> Result<R, SettingsFutureError>
    where
        F: Future<Output = R> + Send,
        R: Send,
    {
        let handle = self.hub.runtime_handle();
        let timeout = SETTINGS_IPC_TIMEOUT;
        let outcome = if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::scope(|scope| {
                scope
                    .spawn(move || {
                        catch_unwind(AssertUnwindSafe(|| {
                            handle.block_on(async move { tokio::time::timeout(timeout, fut).await })
                        }))
                    })
                    .join()
                    .unwrap_or_else(Err)
            })
        } else {
            catch_unwind(AssertUnwindSafe(|| {
                handle.block_on(async move { tokio::time::timeout(timeout, fut).await })
            }))
        };
        match outcome {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(_elapsed)) => Err(SettingsFutureError::Timeout(format!(
                "{op_name} timed out after {}ms",
                timeout.as_millis()
            ))),
            Err(_) => Err(SettingsFutureError::Panic(format!(
                "{op_name} panicked while executing"
            ))),
        }
    }
}
