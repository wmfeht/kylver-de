// SPDX-License-Identifier: MIT

use super::brightness_worker::{BrightnessDispatcher, BrightnessTarget};
use crate::host::{
    DisplaysSnapshot, HostResult, KylverSettingsHost, LiveSettingsHost, NightLightSettings,
    apply_display_layout_with_rollback, build_night_light_commands, order_display_layout_entries,
};
use kylver_protocol::ipc::{
    ControlRequest, ControlResponse, MonitorCommand, NightLightCommand, NightLightSnapshot,
    OutputSummary, send_request,
};
use kylver_services::{
    BacklightStatus, BrightnessBackend, DisplayBrightnessInfo, read_backlight_status,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use crate::host::display::MAX_NIGHT_LIGHT_TRANSITION_MINS;

pub(in crate::host) fn load_displays(host: &LiveSettingsHost) -> DisplaysSnapshot {
    let status = host.query_compositor_status();
    let outputs = load_outputs_with_fallback(host, status.as_ref());
    let (gpus, gpu_config) = status
        .map(|snap| (snap.gpus, snap.gpu_config))
        .unwrap_or_default();
    let night_light = load_night_light(host);
    let (backlight, ddc_brightness) = brightness(host);
    DisplaysSnapshot {
        outputs,
        night_light,
        backlight,
        ddc_brightness,
        gpus,
        gpu_config,
    }
}

pub(in crate::host) fn apply_monitor_command(
    host: &LiveSettingsHost,
    command: MonitorCommand,
) -> HostResult<OutputSummary> {
    match host.send_ipc(&ControlRequest::Monitor { command })? {
        ControlResponse::Ok {
            data: Some(val), ..
        } => serde_json::from_value::<OutputSummary>(val)
            .map_err(|err| format!("Invalid monitor summary payload: {err}")),
        ControlResponse::Ok { data: None, .. } => {
            Err("Compositor returned no monitor summary payload".to_owned())
        }
        ControlResponse::Err { message } => Err(message),
    }
}

fn is_unsupported_apply_layout(message: &str) -> bool {
    message.contains("unknown variant") && message.contains("apply-layout")
}

fn validate_fallback_baseline(outputs: &[OutputSummary], baseline: &[OutputSummary]) -> HostResult {
    let missing: Vec<&str> = outputs
        .iter()
        .map(|o| o.name.trim())
        .filter(|name| !name.is_empty() && !baseline.iter().any(|b| b.name.trim() == *name))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "Unable to snapshot current display layout before fallback apply: missing baseline snapshot for {}",
            missing.join(", ")
        ));
    }
    Ok(())
}

pub(in crate::host) fn save_display_layout(
    host: &LiveSettingsHost,
    outputs: &[OutputSummary],
) -> HostResult {
    let entries = order_display_layout_entries(outputs)?;
    match host.send_ipc(&ControlRequest::Monitor {
        command: MonitorCommand::ApplyLayout { outputs: entries },
    })? {
        ControlResponse::Ok { .. } => Ok(()),
        ControlResponse::Err { message } if is_unsupported_apply_layout(&message) => {
            let baseline = load_outputs_checked(host)?;
            validate_fallback_baseline(outputs, &baseline)?;
            apply_display_layout_with_rollback(outputs, &baseline, |cmd| {
                host.apply_monitor_command(cmd)
            })
        }
        ControlResponse::Err { message } => Err(message),
    }
}

pub(in crate::host) fn confirm_monitor(
    host: &LiveSettingsHost,
    name: &str,
) -> HostResult<OutputSummary> {
    host.apply_monitor_command(MonitorCommand::Confirm {
        name: name.to_owned(),
    })
}

pub(in crate::host) fn revert_monitor(
    host: &LiveSettingsHost,
    name: &str,
) -> HostResult<OutputSummary> {
    host.apply_monitor_command(MonitorCommand::Revert {
        name: name.to_owned(),
    })
}

pub(in crate::host) fn show_display_identify(
    host: &LiveSettingsHost,
    request: &crate::host::DisplayIdentifyRequest,
) -> HostResult {
    let payload = serde_json::json!({
        "number": request.number,
        "label": request.label,
        "output": request.output,
        "detail": request.detail,
    });
    match host.send_ipc(&ControlRequest::ShellDispatch {
        target: "osd".to_owned(),
        action: "identify".to_owned(),
        args: vec![payload.to_string()],
    })? {
        ControlResponse::Ok { .. } => Ok(()),
        ControlResponse::Err { message } => Err(message),
    }
}

pub(in crate::host) fn clear_display_identify(host: &LiveSettingsHost) -> HostResult {
    match host.send_ipc(&ControlRequest::ShellDispatch {
        target: "osd".to_owned(),
        action: "identify-clear".to_owned(),
        args: Vec::new(),
    })? {
        ControlResponse::Ok { .. } => Ok(()),
        ControlResponse::Err { message } => Err(message),
    }
}

pub(in crate::host) fn make_brightness_dispatcher(
    socket_path: PathBuf,
    isolated_paths: bool,
) -> BrightnessDispatcher {
    BrightnessDispatcher::new(Arc::new(move |target, percent| match target {
        BrightnessTarget::Backlight => {
            if isolated_paths {
                return Err("Backlight control is unavailable in isolated test paths".to_owned());
            }
            kylver_services::set_backlight_percent(percent).map(|_| ())
        }
        BrightnessTarget::Ddc(connector) => {
            let req = ControlRequest::ShellDispatch {
                target: "settings".to_owned(),
                action: "monitor-set-brightness".to_owned(),
                args: vec![connector.clone(), percent.to_string()],
            };
            match send_request(&socket_path, &req).map_err(|err| err.to_string())? {
                ControlResponse::Ok { .. } => Ok(()),
                ControlResponse::Err { message } => Err(message),
            }
        }
    }))
}

pub(in crate::host) fn set_backlight_percent(
    host: &LiveSettingsHost,
    percent: u32,
) -> HostResult<BacklightStatus> {
    let clamped = percent.clamp(1, 100);
    if host.isolated_paths {
        return Err("Backlight control is unavailable in isolated test paths".to_owned());
    }
    let cached_avail = *host
        .cached_backlight_available
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let device = match cached_avail {
        Some(true) => host
            .cached_backlight_device
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone(),
        Some(false) => {
            return Err("No backlight device available".to_owned());
        }
        None => {
            let status = read_backlight_status();
            *host
                .cached_backlight_available
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(status.available);
            if let Some(dev) = status.device.clone() {
                *host
                    .cached_backlight_device
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(dev);
            }
            if !status.available {
                return Err("No backlight device available".to_owned());
            }
            host.cached_observed_brightness
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert("__backlight__".to_owned(), status.percent);
            status.device
        }
    };
    let observed = host
        .cached_observed_brightness
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get("__backlight__")
        .copied();
    host.brightness_dispatcher
        .enqueue(BrightnessTarget::Backlight, clamped, observed)?;
    Ok(BacklightStatus {
        available: true,
        percent: clamped,
        device,
    })
}

pub(in crate::host) fn set_ddc_brightness(
    host: &LiveSettingsHost,
    connector: &str,
    percent: u32,
) -> HostResult<u32> {
    let (trimmed, clamped) = crate::host::display::brightness_request(connector, percent)?;
    let observed = host
        .cached_observed_brightness
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(trimmed)
        .copied();
    host.brightness_dispatcher.enqueue(
        BrightnessTarget::Ddc(trimmed.to_owned()),
        clamped,
        observed,
    )?;
    Ok(clamped)
}

pub(in crate::host) fn take_brightness_errors(
    host: &LiveSettingsHost,
) -> Vec<(Option<String>, String)> {
    host.brightness_dispatcher
        .take_errors()
        .into_iter()
        .map(|(target, err)| match target {
            BrightnessTarget::Backlight => (None, err),
            BrightnessTarget::Ddc(connector) => (Some(connector), err),
        })
        .collect()
}

pub(in crate::host) fn is_brightness_held(
    host: &LiveSettingsHost,
    connector: Option<&str>,
) -> bool {
    let target = match connector {
        None => BrightnessTarget::Backlight,
        Some(name) => BrightnessTarget::Ddc(name.to_owned()),
    };
    host.brightness_dispatcher.is_holding(&target)
}

pub(in crate::host) fn set_night_light(
    host: &LiveSettingsHost,
    settings: &NightLightSettings,
) -> HostResult<NightLightSettings> {
    let commands = build_night_light_commands(settings);
    let mut out = settings.clone();
    for command in commands {
        match host.send_ipc(&ControlRequest::NightLight { command })? {
            ControlResponse::Ok {
                data: Some(val), ..
            } => {
                if let Ok(snap) = serde_json::from_value::<NightLightSnapshot>(val) {
                    out = NightLightSettings::from(snap);
                }
            }
            ControlResponse::Ok { data: None, .. } => {}
            ControlResponse::Err { message } => return Err(message),
        }
    }
    crate::host::display::copy_schedule(settings, &mut out);
    Ok(out)
}

pub(in crate::host) fn set_gpu_config(
    host: &LiveSettingsHost,
    config: kylver_tokens::GpuConfig,
) -> HostResult<kylver_tokens::GpuConfig> {
    match host.send_ipc(&ControlRequest::SetGpuConfig(config))? {
        ControlResponse::Ok {
            data: Some(val), ..
        } => serde_json::from_value::<kylver_tokens::GpuConfig>(val)
            .map_err(|err| format!("Invalid GPU config payload: {err}")),
        ControlResponse::Ok { data: None, .. } => {
            Err("Compositor returned no GPU config payload".to_owned())
        }
        ControlResponse::Err { message } => Err(message),
    }
}

fn load_outputs_checked(host: &LiveSettingsHost) -> HostResult<Vec<OutputSummary>> {
    let list_err = match host.send_ipc(&ControlRequest::Monitor {
        command: MonitorCommand::List,
    }) {
        Ok(ControlResponse::Ok {
            data: Some(val), ..
        }) => match serde_json::from_value::<Vec<OutputSummary>>(val) {
            Ok(list) => return Ok(list),
            Err(err) => format!("Invalid monitor list payload: {err}"),
        },
        Ok(ControlResponse::Ok { data: None, .. }) => {
            "Compositor returned no monitor list payload".to_owned()
        }
        Ok(ControlResponse::Err { message }) => message,
        Err(err) => err,
    };

    host.query_compositor_status()
        .map(|status| status.outputs)
        .ok_or_else(|| {
            format!(
                "Unable to snapshot current display layout before fallback apply: {list_err}; status fallback unavailable"
            )
        })
}

fn load_outputs_with_fallback(
    host: &LiveSettingsHost,
    status: Option<&kylver_protocol::ipc::CompositorSnapshot>,
) -> Vec<OutputSummary> {
    if let Ok(ControlResponse::Ok {
        data: Some(val), ..
    }) = host.send_ipc(&ControlRequest::Monitor {
        command: MonitorCommand::List,
    }) && let Ok(list) = serde_json::from_value::<Vec<OutputSummary>>(val)
    {
        return list;
    }
    status.map(|snap| snap.outputs.clone()).unwrap_or_default()
}

fn load_night_light(host: &LiveSettingsHost) -> NightLightSettings {
    let mut night_light = NightLightSettings::default();
    read_schedule(host, &mut night_light);
    if let Ok(ControlResponse::Ok {
        data: Some(val), ..
    }) = host.send_ipc(&ControlRequest::NightLight {
        command: NightLightCommand::Get,
    }) && let Ok(live) = serde_json::from_value::<NightLightSnapshot>(val)
    {
        night_light.enabled = live.enabled;
        night_light.active = live.active;
        if !live.mode.is_empty() {
            night_light.mode = live.mode;
        }
        night_light.effective_kelvin = live.effective_kelvin;
        night_light.target_night_kelvin = live.target_night_kelvin;
        night_light.hardware_ctm_active = live.hardware_ctm_active;
        night_light.yielded_outputs = live.yielded_outputs;
    }

    night_light
}

fn brightness(host: &LiveSettingsHost) -> (BacklightStatus, BTreeMap<String, u32>) {
    let mut backlight = if host.isolated_paths {
        BacklightStatus::default()
    } else {
        read_backlight_status()
    };
    let mut ddc_brightness = BTreeMap::new();

    if let Some(map) =
        host.shell_snapshot::<BTreeMap<String, DisplayBrightnessInfo>>("monitors-brightness")
    {
        for (connector, info) in map {
            if !info.available {
                continue;
            }
            match info.backend {
                BrightnessBackend::DdcCi { .. } => {
                    ddc_brightness.insert(connector, info.percent);
                }
                BrightnessBackend::Sysfs { device } if !backlight.available => {
                    backlight = BacklightStatus {
                        available: true,
                        percent: info.percent,
                        device: Some(device),
                    };
                }
                BrightnessBackend::Sysfs { .. } | BrightnessBackend::Unavailable => {}
            }
        }
    }

    let now = Instant::now();
    *host
        .cached_backlight_available
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(backlight.available);
    if let Some(dev) = backlight.device.clone() {
        *host
            .cached_backlight_device
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(dev);
    } else if !backlight.available {
        *host
            .cached_backlight_device
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
    {
        let mut observed = host
            .cached_observed_brightness
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if backlight.available {
            observed.insert("__backlight__".to_owned(), backlight.percent);
        } else {
            observed.remove("__backlight__");
        }
        for (connector, &pct) in &ddc_brightness {
            observed.insert(connector.clone(), pct);
        }
    }
    let active_ddc: BTreeSet<String> = ddc_brightness.keys().cloned().collect();
    host.brightness_dispatcher
        .prune_disconnected(backlight.available, &active_ddc);

    if backlight.available
        && let Some(held) = host.brightness_dispatcher.held_percent(
            &BrightnessTarget::Backlight,
            backlight.percent,
            now,
        )
    {
        backlight.percent = held;
    }
    for (connector, pct) in &mut ddc_brightness {
        if let Some(held) = host.brightness_dispatcher.held_percent(
            &BrightnessTarget::Ddc(connector.clone()),
            *pct,
            now,
        ) {
            *pct = held;
        }
    }

    (backlight, ddc_brightness)
}

fn read_schedule(host: &LiveSettingsHost, target: &mut NightLightSettings) {
    let path = host.config_root().join("night_light.toml");
    let Ok(raw) = fs::read_to_string(&path) else {
        return;
    };
    let Ok(doc) = toml::from_str::<toml::Value>(&raw) else {
        return;
    };
    if let Some(enabled) = doc.get("enabled").and_then(toml::Value::as_bool) {
        target.enabled = enabled;
    }
    if let Some(temp) = doc
        .get("night_temp_k")
        .and_then(toml::Value::as_integer)
        .and_then(|v| u32::try_from(v).ok())
    {
        target.target_night_kelvin = temp.clamp(1700, 6500);
    }
    if let Some(mins) = doc
        .get("transition_mins")
        .and_then(toml::Value::as_integer)
        .and_then(|v| u16::try_from(v).ok())
    {
        target.transition_mins = mins.min(MAX_NIGHT_LIGHT_TRANSITION_MINS);
    }
    if let Some(mode_tbl) = doc.get("mode").and_then(toml::Value::as_table) {
        read_mode(mode_tbl, target);
    }
}

fn read_mode(mode_tbl: &toml::Table, target: &mut NightLightSettings) {
    if let Some(kind) = mode_tbl.get("kind").and_then(toml::Value::as_str) {
        target.mode = kind.to_owned();
    }
    if let Some(start) = mode_tbl
        .get("start_minute")
        .and_then(toml::Value::as_integer)
        .and_then(|v| u16::try_from(v).ok())
    {
        target.start_minute = start % 1440;
    }
    if let Some(end) = mode_tbl
        .get("end_minute")
        .and_then(toml::Value::as_integer)
        .and_then(|v| u16::try_from(v).ok())
    {
        target.end_minute = end % 1440;
    }

    if let Some(lat) = mode_tbl.get("latitude_deg").and_then(coordinate) {
        target.latitude_deg = Some(lat.clamp(-90.0, 90.0));
    }
    if let Some(lon) = mode_tbl.get("longitude_deg").and_then(coordinate) {
        target.longitude_deg = Some(lon.clamp(-180.0, 180.0));
    }
}

fn coordinate(value: &toml::Value) -> Option<f64> {
    value
        .as_float()
        .or_else(|| value.as_integer().map(|n| n as f64))
        .filter(|n| n.is_finite())
}
