// SPDX-License-Identifier: MIT

//! Translate monitor configuration into compositor control requests.

use std::path::PathBuf;

use kylver_luau::{HostError, HostResult};
use kylver_protocol::ipc::{
    ControlRequest, ControlResponse, MonitorCommand, default_socket_path, send_request,
    socket_path_for_display,
};
use kylver_services::{ServiceHub, ShellSnapshot};
use serde_json::{Value, json};

use super::RealHostBridge;
use super::arguments::{extract_f64, extract_i64, extract_str, extract_u64};

fn monitor_command(snap: &ShellSnapshot, params: &Value) -> HostResult<MonitorCommand> {
    let name = extract_str(params, &["name", "monitor"])
        .or_else(|| snap.compositor.focused_output().map(|o| o.name.as_str()))
        .ok_or_else(|| HostError::InvalidArgument("set_monitor requires monitor name".to_owned()))?
        .to_owned();
    let width = extract_u64(params, &["width"]).and_then(|v| u32::try_from(v).ok());
    let height = extract_u64(params, &["height"]).and_then(|v| u32::try_from(v).ok());

    let refresh_mhz = refresh_rate(params);
    let scale_120 = scale(params);

    let transform = extract_u64(params, &["transform"])
        .and_then(|v| u8::try_from(v).ok())
        .map(|t| t % 4);
    let x = extract_i64(params, &["x"]).and_then(|v| i32::try_from(v).ok());
    let y = extract_i64(params, &["y"]).and_then(|v| i32::try_from(v).ok());
    let mirror_of = params
        .get("mirror_of")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let enabled = params.get("enabled").and_then(Value::as_bool);
    let vrr = params
        .get("vrr")
        .and_then(Value::as_str)
        .and_then(kylver_protocol::ipc::VrrMode::parse);
    let tearing = match params.get("tearing").and_then(Value::as_str) {
        Some(raw) => Some(
            raw.parse::<kylver_protocol::ipc::TearingPolicy>()
                .map_err(HostError::InvalidArgument)?,
        ),
        None => None,
    };

    let hdr = params.get("hdr").and_then(Value::as_bool);

    Ok(MonitorCommand::Set {
        name,
        width,
        height,
        refresh_mhz,
        scale_120,
        transform,
        x,
        y,
        mirror_of,
        enabled,
        vrr,
        tearing,
        hdr,
        confirm: false,
        suppress_confirm_popover: false,
    })
}

fn update_fixture(
    hub: &ServiceHub,
    snap: &ShellSnapshot,
    command: MonitorCommand,
) -> HostResult<Value> {
    let MonitorCommand::Set {
        name,
        width,
        height,
        refresh_mhz,
        scale_120,
        transform,
        x,
        y,
        mirror_of,
        enabled,
        vrr,
        tearing,
        hdr,
        confirm: _,
        suppress_confirm_popover: _,
    } = command
    else {
        unreachable!("monitor_command only builds Set")
    };
    let mut compositor = snap.compositor.raw().clone();
    let output = compositor
        .outputs
        .iter_mut()
        .find(|o| o.name == name)
        .ok_or_else(|| HostError::InvalidArgument(format!("unknown output: {name}")))?;
    output.width = width.unwrap_or(output.width);
    output.height = height.unwrap_or(output.height);
    output.refresh_mhz = refresh_mhz.unwrap_or(output.refresh_mhz);
    output.scale_120 = scale_120.unwrap_or(output.scale_120);
    output.transform = transform.unwrap_or(output.transform);
    output.x = x.unwrap_or(output.x);
    output.y = y.unwrap_or(output.y);
    output.enabled = enabled.unwrap_or(output.enabled);
    output.vrr = vrr.unwrap_or(output.vrr);
    output.tearing = tearing.unwrap_or(output.tearing);
    output.hdr_enabled = hdr.unwrap_or(output.hdr_enabled);
    if let Some(target) = mirror_of {
        output.mirror_of = (!target.is_empty()).then_some(target);
    }
    let response = json!({"ok": true, "monitor": output});
    // Offline Night Light controls update the monitor service independently.
    if let Some(light) = &mut compositor.night_light {
        light.enabled = snap.monitor.night_light_enabled;
        light.effective_kelvin = snap.monitor.night_light_kelvin;
    }
    hub.update_compositor_snapshot(compositor);
    Ok(response)
}

pub(super) fn set_monitor(
    bridge: &RealHostBridge,
    snap: &ShellSnapshot,
    params: &Value,
) -> HostResult<Value> {
    let command = monitor_command(snap, params)?;
    if bridge.offline_io_sandbox || bridge.hub.monitors().is_offline() {
        return update_fixture(&bridge.hub, snap, command);
    }
    let req = ControlRequest::Monitor { command };
    let sock = resolve_compositor_control_socket(snap);
    match send_request(&sock, &req) {
        Ok(ControlResponse::Ok { message, data }) => Ok(json!({
            "ok": true,
            "message": message,
            "monitor": data,
        })),
        Ok(ControlResponse::Err { message }) => Err(HostError::OperationFailed(message)),
        Err(err) => Err(HostError::OperationFailed(format!(
            "failed to send monitor settings to compositor: {err}"
        ))),
    }
}

fn refresh_rate(params: &Value) -> Option<u32> {
    extract_u64(params, &["refresh_mhz"])
        .and_then(|v| u32::try_from(v).ok())
        .or_else(|| {
            extract_f64(params, &["refresh", "hz"]).and_then(|hz| {
                if hz.is_finite() && hz >= 1.0 {
                    Some((hz * 1000.0).round() as u32)
                } else {
                    None
                }
            })
        })
}

fn scale(params: &Value) -> Option<u32> {
    extract_u64(params, &["scale_120"])
        .and_then(|v| u32::try_from(v).ok())
        .or_else(|| {
            extract_f64(params, &["scale"]).and_then(|s| {
                if s.is_finite() && (0.5..=4.0).contains(&s) {
                    Some((s * 120.0).round() as u32)
                } else {
                    None
                }
            })
        })
}

pub(super) fn resolve_compositor_control_socket(snap: &ShellSnapshot) -> PathBuf {
    if let Some(explicit) = std::env::var_os("KYLVER_SOCKET").filter(|v| !v.is_empty()) {
        return PathBuf::from(explicit);
    }
    let display = snap.compositor.wayland_display();
    if !display.is_empty() {
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        return socket_path_for_display(runtime_dir.as_deref(), Some(display));
    }
    default_socket_path()
}
