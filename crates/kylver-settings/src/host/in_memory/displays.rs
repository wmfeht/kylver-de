// SPDX-License-Identifier: MIT

use crate::host::{
    DisplaysSnapshot, HostResult, InMemorySettingsHost, KylverSettingsHost, NightLightSettings,
    apply_display_layout_with_rollback,
};
use kylver_protocol::ipc::{MonitorCommand, MonitorLayoutEntry, OutputSummary, VrrMode};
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
        MonitorCommand::Set { .. } => {
            let Some(entry) = entry_from_set(command) else {
                unreachable!("matched MonitorCommand::Set");
            };
            apply_layout_entry(&mut state, entry)
        }
        MonitorCommand::ApplyLayout { outputs } => apply_layout_batch(&mut state, outputs),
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
    let baseline = host.load_displays().outputs;
    apply_display_layout_with_rollback(outputs, &baseline, |cmd| host.apply_monitor_command(cmd))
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

pub(in crate::host) fn show_display_identify(
    host: &InMemorySettingsHost,
    request: &crate::host::DisplayIdentifyRequest,
) -> HostResult {
    let mut g = host
        .display_identify
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(err) = g.fail_next.take() {
        return Err(err);
    }
    g.active = Some(request.clone());
    g.calls.push(Some(request.clone()));
    Ok(())
}

pub(in crate::host) fn clear_display_identify(host: &InMemorySettingsHost) -> HostResult {
    let mut g = host
        .display_identify
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    g.active = None;
    g.calls.push(None);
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

pub(in crate::host) fn set_gpu_config(
    host: &InMemorySettingsHost,
    config: kylver_tokens::GpuConfig,
) -> HostResult<kylver_tokens::GpuConfig> {
    let normalized = config.normalized();
    host.lock().displays.gpu_config = normalized.clone();
    Ok(normalized)
}

fn entry_from_set(command: MonitorCommand) -> Option<MonitorLayoutEntry> {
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
        confirm,
        suppress_confirm_popover: _,
    } = command
    else {
        return None;
    };
    Some(MonitorLayoutEntry {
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
        suppress_confirm_popover: false,
    })
}

fn validate_hdr_toggle(
    trimmed: &str,
    hdr: Option<bool>,
    next_enabled: bool,
    hdr_capable: bool,
) -> HostResult {
    if hdr != Some(true) {
        return Ok(());
    }
    if next_enabled && hdr_capable {
        return Ok(());
    }
    Err(format!(
        "Cannot enable HDR on `{trimmed}` (enabled={next_enabled}, hdr_capable={hdr_capable})"
    ))
}

fn apply_mode_and_mirror(out: &mut OutputSummary, entry: &MonitorLayoutEntry) {
    out.width = entry.width.unwrap_or(out.width);
    out.height = entry.height.unwrap_or(out.height);
    out.refresh_mhz = entry.refresh_mhz.unwrap_or(out.refresh_mhz);
    if let Some(scale) = entry.scale_120 {
        out.scale_120 = scale.clamp(60, 480);
    }
    if let Some(transform) = entry.transform {
        out.transform = transform % 4;
    }
    out.x = entry.x.unwrap_or(out.x);
    out.y = entry.y.unwrap_or(out.y);
    if let Some(mirror) = entry.mirror_of.as_deref() {
        let m = mirror.trim();
        out.mirror_of = (!m.is_empty()).then(|| m.to_owned());
    }
}

fn apply_enabled_transition(out: &mut OutputSummary, next_enabled: bool) {
    let was_enabled = out.enabled;
    out.enabled = next_enabled;
    if was_enabled && !next_enabled {
        if out.hdr_revert_remaining_secs.is_some() {
            out.hdr_enabled = false;
            out.hdr_revert_remaining_secs = None;
        }
        out.hdr_active = false;
    }
}

fn apply_layout_entry(
    state: &mut super::InMemoryInner,
    entry: MonitorLayoutEntry,
) -> HostResult<OutputSummary> {
    let trimmed = entry.name.trim();
    if let Some(err) = state.fail_monitor_set_for.get(trimmed).cloned() {
        return Err(err);
    }
    let out = editable_output(&mut state.displays.outputs, trimmed, entry.enabled)?;
    let next_enabled = entry.enabled.unwrap_or(out.enabled);
    validate_hdr_toggle(trimmed, entry.hdr, next_enabled, out.hdr_capable)?;
    apply_mode_and_mirror(out, &entry);
    apply_enabled_transition(out, next_enabled);
    apply_hdr_flag(out, entry.hdr, entry.confirm);
    out.vrr = entry.vrr.unwrap_or(out.vrr);
    update_vrr(out);
    out.tearing = entry.tearing.unwrap_or(out.tearing);
    Ok(out.clone())
}

fn projected_entry_rank(outputs: &[OutputSummary], entry: &MonitorLayoutEntry) -> u8 {
    let existing = outputs.iter().find(|o| o.name == entry.name.trim());
    let enabled = entry
        .enabled
        .unwrap_or_else(|| existing.is_some_and(|o| o.enabled));
    if !enabled {
        return 2;
    }
    let mirror = match entry.mirror_of.as_deref() {
        Some(m) => m.trim(),
        None => existing
            .and_then(|o| o.mirror_of.as_deref())
            .map(str::trim)
            .unwrap_or_default(),
    };
    if mirror.is_empty() { 0 } else { 1 }
}

fn apply_layout_batch(
    state: &mut super::InMemoryInner,
    mut entries: Vec<MonitorLayoutEntry>,
) -> HostResult<OutputSummary> {
    if entries.is_empty() {
        return Err("Display layout must contain at least one monitor".to_owned());
    }
    entries.sort_by_key(|entry| projected_entry_rank(&state.displays.outputs, entry));
    let snapshot = state.displays.outputs.clone();
    let mut last = None;
    for entry in entries {
        match apply_layout_entry(state, entry) {
            Ok(updated) => last = Some(updated),
            Err(err) => {
                state.displays.outputs = snapshot;
                return Err(err);
            }
        }
    }
    last.ok_or_else(|| "Display layout must contain at least one monitor".to_owned())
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
