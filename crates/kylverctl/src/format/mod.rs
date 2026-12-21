// SPDX-License-Identifier: MIT

//! Human-readable table/summary and structured JSON formatters for `kylverctl` responses.

mod actions;
mod doctor;
mod hdr;
mod input;
mod layout_decoration;
mod monitor;
mod rules;
mod session;
mod status;
mod sync;
mod table;
mod theme;
mod wallpaper;

use anyhow::{Context, Result};
use kylver_protocol::ipc::{
    CaptureAction, ControlRequest, ControlResponse, DecorationCommand, DpmsAction, InputCommand,
    IpcError, LockAction, MonitorCommand, NightLightCommand, ThemeCommand, WallpaperCommand,
};
use serde_json::Value;

use actions::format_action_confirmation;
pub use doctor::format_doctor_report;

/// Formats a [`ControlResponse`] for stdout according to the requested output mode.
///
/// When `json` is `true`, the full [`ControlResponse`] is pretty-printed as JSON. Otherwise a
/// concise human-readable table, summary, or single-line confirmation is produced.
///
/// # Errors
/// Returns an error if JSON serialization fails.
pub fn format_response(
    request: &ControlRequest,
    response: &ControlResponse,
    json: bool,
) -> Result<String> {
    if json {
        return serde_json::to_string_pretty(response)
            .context("failed to serialize control response as JSON");
    }

    let ControlResponse::Ok { message, data } = response else {
        return Ok(format_error_response(response, false));
    };

    Ok(format_human(request, message.as_deref(), data.as_ref()))
}

fn format_human(request: &ControlRequest, message: Option<&str>, data: Option<&Value>) -> String {
    match request {
        ControlRequest::Status => status::format_status(message, data),
        ControlRequest::WindowList => status::format_window_list(message, data),
        ControlRequest::LayoutList => layout_decoration::format_layout_list(message, data),
        ControlRequest::LayoutGet { .. } => layout_decoration::format_layout_get(message, data),
        ControlRequest::ShellList => status::format_shell_list(message, data),
        ControlRequest::Theme {
            command: ThemeCommand::Get,
        } => theme::format_theme_get(message, data),
        ControlRequest::Theme {
            command: ThemeCommand::List,
        } => theme::format_theme_list(message, data),
        ControlRequest::Decoration {
            command: DecorationCommand::List,
        } => layout_decoration::format_decoration_list(message, data),
        ControlRequest::Decoration {
            command: DecorationCommand::Get,
        } => layout_decoration::format_decoration_get(message, data),
        ControlRequest::Wallpaper {
            command: WallpaperCommand::List { .. },
        } => wallpaper::format_wallpaper_list(message, data),
        ControlRequest::Wallpaper {
            command: WallpaperCommand::Get,
        } => wallpaper::format_wallpaper_get(message, data),
        ControlRequest::Monitor {
            command: MonitorCommand::List,
        } => monitor::format_monitor_list(message, data),
        ControlRequest::Monitor {
            command: MonitorCommand::Get { .. },
        } => monitor::format_monitor_get(message, data),
        ControlRequest::NightLight {
            command: NightLightCommand::Get,
        } => session::format_night_light_status(message, data),
        ControlRequest::Capture {
            action: CaptureAction::Status,
        } => session::format_capture_status(message, data),
        ControlRequest::Lock {
            action: LockAction::Status,
        } => session::format_lock_status(message, data),
        ControlRequest::Dpms {
            action: DpmsAction::Status,
            ..
        } => session::format_dpms_status(message, data),
        ControlRequest::Input {
            command: InputCommand::Status,
        } => input::format_input_status(message, data),
        ControlRequest::Input {
            command: InputCommand::Devices,
        } => input::format_input_devices(message, data),
        ControlRequest::Input {
            command: InputCommand::LayoutGet,
        } => input::format_input_layout_get(message, data),
        ControlRequest::Input {
            command:
                InputCommand::LayoutNext | InputCommand::LayoutPrev | InputCommand::LayoutSet { .. },
        } => input::format_input_layout_change(request, message, data),
        ControlRequest::Sync { command } => sync::format_sync_response(command, message, data),
        ControlRequest::Hdr { command } => hdr::format_hdr_response(command, message, data),
        ControlRequest::Rules { command } => rules::format_rules_response(command, message, data),
        _ => format_action_confirmation(request, message, data),
    }
}

/// Formats an error [`ControlResponse`] for stderr.
#[must_use]
pub fn format_error_response(response: &ControlResponse, json: bool) -> String {
    if json {
        return serde_json::to_string_pretty(response).unwrap_or_else(|_| {
            r#"{"status":"err","message":"failed to encode error response"}"#.to_owned()
        });
    }

    match response {
        ControlResponse::Err { message } => format!("error: {message}"),
        ControlResponse::Ok { message, .. } => message
            .as_deref()
            .filter(|m| !m.trim().is_empty())
            .map_or_else(|| "ok".to_owned(), |m| m.trim().to_owned()),
    }
}

/// Formats a socket transport or framing [`IpcError`] for stderr.
#[must_use]
pub fn format_transport_error(err: &IpcError, json: bool) -> String {
    if json {
        let payload = ControlResponse::err(err.to_string());
        return format_error_response(&payload, true);
    }
    format!("error: {err}")
}

fn format_list<T>(
    items: Option<Vec<T>>,
    empty: &str,
    render: impl FnOnce(&[T]) -> String,
    fallback: impl FnOnce(&str) -> String,
) -> String {
    match items.as_deref() {
        None => fallback(empty),
        Some([]) => empty.to_owned(),
        Some(items) => render(items),
    }
}

const fn pluralize<'a>(count: usize, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 { singular } else { plural }
}

fn fallback_text(message: Option<&str>, data: Option<&Value>, default_text: &str) -> String {
    if let Some(msg) = message.filter(|m| !m.trim().is_empty()) {
        return msg.trim().to_owned();
    }
    if let Some(val) = data
        && let Ok(pretty) = serde_json::to_string_pretty(val)
    {
        return pretty;
    }
    default_text.to_owned()
}

fn non_empty_or<'a>(raw: &'a str, fallback: &'a str) -> &'a str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        fallback
    } else {
        trimmed
    }
}

fn object_with_any<'a>(data: Option<&'a Value>, keys: &[&str]) -> Option<&'a Value> {
    data.filter(|value| keys.iter().any(|key| value.get(*key).is_some()))
}

fn list_value<'a>(data: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    let value = data?;
    value.get(key).or_else(|| value.is_array().then_some(value))
}

#[cfg(test)]
mod tests;
