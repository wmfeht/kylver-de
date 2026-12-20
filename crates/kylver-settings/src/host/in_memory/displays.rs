use crate::host::{
    DisplaysSnapshot, HostResult, InMemorySettingsHost, NightLightSettings,
    order_display_layout_commands,
};
use kylver_protocol::ipc::{MonitorCommand, OutputSummary, VrrMode};
use kylver_services::BacklightStatus;

pub(in crate::host) fn load_displays(host: &InMemorySettingsHost) -> DisplaysSnapshot {
    host.lock().displays.clone()
}

pub(in crate::host) fn apply_monitor_command(
    host: &InMemorySettingsHost,
    command: MonitorCommand,
) -> HostResult<OutputSummary> {
    let mut state = host.lock();
    let outputs = &mut state.displays.outputs;
    match command {
        MonitorCommand::List => first_output(outputs),
        MonitorCommand::Get { name } => get_output(outputs, name.as_deref()),
        MonitorCommand::Set {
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
            ..
        } => {
            let out = editable_output(outputs, name.trim(), enabled)?;
            out.width = width.unwrap_or(out.width);
            out.height = height.unwrap_or(out.height);
            out.refresh_mhz = refresh_mhz.unwrap_or(out.refresh_mhz);
            if let Some(scale) = scale_120 {
                out.scale_120 = scale.clamp(60, 480);
            }
            if let Some(transform) = transform {
                out.transform = transform % 4;
            }
            out.x = x.unwrap_or(out.x);
            out.y = y.unwrap_or(out.y);
            if let Some(mirror) = mirror_of {
                let trimmed = mirror.trim();
                out.mirror_of = (!trimmed.is_empty()).then(|| trimmed.to_owned());
            }

            out.enabled = enabled.unwrap_or(out.enabled);
            out.vrr = vrr.unwrap_or(out.vrr);
            update_vrr(out);
            out.tearing = tearing.unwrap_or(out.tearing);
            Ok(out.clone())
        }
        MonitorCommand::Confirm { name } | MonitorCommand::Revert { name } => {
            get_output(outputs, Some(name.as_str()))
        }
    }
}

pub(in crate::host) fn save_display_layout(
    host: &InMemorySettingsHost,
    outputs: &[OutputSummary],
) -> HostResult {
    let _ = order_display_layout_commands(outputs)?;
    let mut g = host.lock();
    let mut normalized = outputs.to_vec();
    for out in &mut normalized {
        update_vrr(out);
    }
    g.displays.outputs = normalized;
    Ok(())
}

pub(in crate::host) fn set_backlight_percent(
    host: &InMemorySettingsHost,
    percent: u32,
) -> HostResult<BacklightStatus> {
    let mut g = host.lock();
    if !g.displays.backlight.available {
        return Err("No backlight device available".to_owned());
    }
    g.displays.backlight.percent = percent.clamp(1, 100);
    Ok(g.displays.backlight.clone())
}

pub(in crate::host) fn set_ddc_brightness(
    host: &InMemorySettingsHost,
    connector: &str,
    percent: u32,
) -> HostResult<u32> {
    let (trimmed, clamped) = crate::host::display::brightness_request(connector, percent)?;
    let mut g = host.lock();
    g.displays
        .ddc_brightness
        .insert(trimmed.to_owned(), clamped);
    Ok(clamped)
}

pub(in crate::host) fn set_night_light(
    host: &InMemorySettingsHost,
    settings: &NightLightSettings,
) -> HostResult<NightLightSettings> {
    let mut next = settings.clone();
    next.target_night_kelvin = next.target_night_kelvin.clamp(1700, 6500);
    crate::host::display::copy_schedule(settings, &mut next);
    next.active = next.enabled && next.mode != "off";
    next.effective_kelvin = if next.active {
        next.target_night_kelvin
    } else {
        6500
    };
    let mut g = host.lock();
    g.displays.night_light = next.clone();
    Ok(next)
}

fn update_vrr(out: &mut OutputSummary) {
    out.vrr_active = out.enabled && out.vrr_capable && matches!(out.vrr, VrrMode::On);
}

fn first_output(outputs: &[OutputSummary]) -> HostResult<OutputSummary> {
    outputs
        .first()
        .cloned()
        .ok_or_else(|| "No connected displays".to_owned())
}

fn get_output(outputs: &[OutputSummary], name: Option<&str>) -> HostResult<OutputSummary> {
    if let Some(target) = name.map(str::trim).filter(|s| !s.is_empty()) {
        return outputs
            .iter()
            .find(|o| o.name == target)
            .cloned()
            .ok_or_else(|| format!("Unknown monitor `{target}`"));
    }
    outputs
        .iter()
        .find(|o| o.focused)
        .cloned()
        .map_or_else(|| first_output(outputs), Ok)
}

fn editable_output<'a>(
    outputs: &'a mut [OutputSummary],
    target: &str,
    enabled: Option<bool>,
) -> HostResult<&'a mut OutputSummary> {
    let enabled_count = outputs.iter().filter(|o| o.enabled).count();
    let out = outputs
        .iter_mut()
        .find(|o| o.name == target)
        .ok_or_else(|| format!("Unknown monitor `{target}`"))?;
    let disabling = out.enabled && enabled == Some(false);
    if disabling && enabled_count <= 1 {
        return Err("Cannot disable the last active display".to_owned());
    }
    Ok(out)
}
