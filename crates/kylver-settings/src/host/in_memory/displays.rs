// SPDX-License-Identifier: MIT

use crate::host::{
    DisplaysSnapshot, HostResult, InMemorySettingsHost, KylverSettingsHost, NightLightSettings,
    order_display_layout_commands,
};
use kylver_protocol::ipc::{MonitorCommand, OutputSummary, VrrMode};
use kylver_services::BacklightStatus;

const DEFAULT_HDR_REVERT_SECS: u8 = 15;

pub(in crate::host) fn load_displays(host: &InMemorySettingsHost) -> DisplaysSnapshot {
    host.lock().displays.clone()
}

pub(in crate::host) fn apply_monitor_command(
    host: &InMemorySettingsHost,
    command: MonitorCommand,
) -> HostResult<OutputSummary> {
    let mut state = host.lock();
    state.monitor_commands.push(command.clone());
    match command {
        MonitorCommand::List => first_output(&state.displays.outputs),
        MonitorCommand::Get { name } => get_output(&state.displays.outputs, name.as_deref()),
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
            hdr,
            confirm,
            suppress_confirm_popover: _,
        } => {
            let trimmed = name.trim();
            if let Some(err) = state.fail_monitor_set_for.get(trimmed).cloned() {
                return Err(err);
            }
            let out = editable_output(&mut state.displays.outputs, trimmed, enabled)?;
            let next_enabled = enabled.unwrap_or(out.enabled);
            if hdr == Some(true) && (!next_enabled || !out.hdr_capable) {
                return Err(format!(
                    "Cannot enable HDR on `{trimmed}` (enabled={next_enabled}, hdr_capable={})",
                    out.hdr_capable
                ));
            }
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
                let m = mirror.trim();
                out.mirror_of = (!m.is_empty()).then(|| m.to_owned());
            }

            let was_enabled = out.enabled;
            out.enabled = next_enabled;
            if was_enabled && !next_enabled {
                if out.hdr_revert_remaining_secs.is_some() {
                    out.hdr_enabled = false;
                    out.hdr_revert_remaining_secs = None;
                }
                out.hdr_active = false;
            }
            apply_hdr_flag(out, hdr, confirm);
            out.vrr = vrr.unwrap_or(out.vrr);
            update_vrr(out);
            out.tearing = tearing.unwrap_or(out.tearing);
            Ok(out.clone())
        }
        MonitorCommand::Confirm { name } => {
            let trimmed = name.trim();
            if let Some(err) = state.fail_confirm_monitors.get(trimmed).cloned() {
                return Err(err);
            }
            let out = find_output_mut(&mut state.displays.outputs, trimmed)?;
            out.hdr_revert_remaining_secs = None;
            out.hdr_active = out.enabled && out.hdr_enabled;
            Ok(out.clone())
        }
        MonitorCommand::Revert { name } => {
            let trimmed = name.trim();
            if let Some(err) = state.fail_revert_monitors.get(trimmed).cloned() {
                return Err(err);
            }
            let out = find_output_mut(&mut state.displays.outputs, trimmed)?;
            if out.hdr_revert_remaining_secs.take().is_some() {
                out.hdr_enabled = false;
                out.hdr_active = false;
            }
            Ok(out.clone())
        }
    }
}

pub(in crate::host) fn save_display_layout(
    host: &InMemorySettingsHost,
    outputs: &[OutputSummary],
) -> HostResult {
    let commands = order_display_layout_commands(outputs)?;
    for cmd in commands {
        let _ = host.apply_monitor_command(cmd)?;
    }
    Ok(())
}

pub(in crate::host) fn confirm_monitor(
    host: &InMemorySettingsHost,
    name: &str,
) -> HostResult<OutputSummary> {
    host.apply_monitor_command(MonitorCommand::Confirm {
        name: name.to_owned(),
    })
}

pub(in crate::host) fn revert_monitor(
    host: &InMemorySettingsHost,
    name: &str,
) -> HostResult<OutputSummary> {
    host.apply_monitor_command(MonitorCommand::Revert {
        name: name.to_owned(),
    })
}

pub(in crate::host) fn set_backlight_percent(
    host: &InMemorySettingsHost,
    percent: u32,
) -> HostResult<BacklightStatus> {
    let mut g = host.lock();
    if !g.displays.backlight.available {
        return Err("No backlight device available".to_owned());
    }
    g.async_brightness_errors
        .retain(|(target, _)| target.is_some());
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
    if let Some(err) = g.fail_ddc_set.clone() {
        return Err(err);
    }
    g.async_brightness_errors
        .retain(|(target, _)| target.as_deref() != Some(trimmed));
    g.displays
        .ddc_brightness
        .insert(trimmed.to_owned(), clamped);
    Ok(clamped)
}

pub(in crate::host) fn take_brightness_errors(
    host: &InMemorySettingsHost,
) -> Vec<(Option<String>, String)> {
    std::mem::take(&mut host.lock().async_brightness_errors)
}

pub(in crate::host) fn is_brightness_held(
    host: &InMemorySettingsHost,
    connector: Option<&str>,
) -> bool {
    let target = connector.map(str::to_owned);
    host.lock().held_brightness_targets.contains(&target)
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

fn apply_hdr_flag(out: &mut OutputSummary, hdr: Option<bool>, confirm: bool) {
    match hdr {
        Some(true) => {
            if !out.hdr_enabled {
                out.hdr_enabled = true;
                out.hdr_revert_remaining_secs = (!confirm).then_some(DEFAULT_HDR_REVERT_SECS);
            } else if confirm {
                out.hdr_revert_remaining_secs = None;
            }
            out.hdr_active = out.enabled && out.hdr_enabled;
        }
        Some(false) => {
            out.hdr_enabled = false;
            out.hdr_active = false;
            out.hdr_revert_remaining_secs = None;
        }
        None => {
            out.hdr_active = out.enabled && out.hdr_enabled;
        }
    }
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

fn find_output_mut<'a>(
    outputs: &'a mut [OutputSummary],
    target: &str,
) -> HostResult<&'a mut OutputSummary> {
    outputs
        .iter_mut()
        .find(|o| o.name == target)
        .ok_or_else(|| format!("Unknown monitor `{target}`"))
}

fn editable_output<'a>(
    outputs: &'a mut [OutputSummary],
    target: &str,
    enabled: Option<bool>,
) -> HostResult<&'a mut OutputSummary> {
    let enabled_count = outputs.iter().filter(|o| o.enabled).count();
    let out = find_output_mut(outputs, target)?;
    let disabling = out.enabled && enabled == Some(false);
    if disabling && enabled_count <= 1 {
        return Err("Cannot disable the last active display".to_owned());
    }
    Ok(out)
}
