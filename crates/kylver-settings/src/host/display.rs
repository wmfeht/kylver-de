// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{MonitorCommand, MonitorLayoutEntry, NightLightCommand, OutputSummary};

use crate::host::NightLightSettings;

pub(super) const MAX_NIGHT_LIGHT_TRANSITION_MINS: u16 = 720;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayIdentifyRequest {
    pub number: u32,
    pub label: String,
    pub output: String,
    pub detail: Option<String>,
}

pub(super) fn brightness_request(connector: &str, percent: u32) -> Result<(&str, u32), String> {
    let trimmed = connector.trim();
    if trimmed.is_empty() {
        return Err("Display connector name must not be empty".to_owned());
    }

    Ok((trimmed, percent.min(100)))
}

pub(super) fn copy_schedule(settings: &NightLightSettings, out: &mut NightLightSettings) {
    let start_minute = settings.start_minute % 1440;
    let end_minute = settings.end_minute % 1440;

    out.start_minute = start_minute;
    out.end_minute = end_minute;
    out.latitude_deg = coordinate(settings.latitude_deg, 90.0);
    out.longitude_deg = coordinate(settings.longitude_deg, 180.0);
    out.transition_mins = settings
        .transition_mins
        .min(MAX_NIGHT_LIGHT_TRANSITION_MINS);
}

fn coordinate(value: Option<f64>, limit: f64) -> Option<f64> {
    value
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(-limit, limit))
}

#[must_use]
pub(crate) fn build_night_light_commands(settings: &NightLightSettings) -> Vec<NightLightCommand> {
    let raw_mode = settings.mode.trim().to_ascii_lowercase();
    let mode = if raw_mode.is_empty() {
        if settings.enabled {
            "manual".to_owned()
        } else {
            "off".to_owned()
        }
    } else {
        raw_mode
    };
    let temp_k = settings.target_night_kelvin.clamp(1700, 6500);
    let transition_mins = settings
        .transition_mins
        .min(MAX_NIGHT_LIGHT_TRANSITION_MINS);

    let (start_minute, end_minute) = if mode == "schedule" {
        (
            Some(settings.start_minute % 1440),
            Some(settings.end_minute % 1440),
        )
    } else {
        (None, None)
    };

    let (latitude_deg, longitude_deg) = if matches!(mode.as_str(), "auto-solar" | "solar") {
        (
            coordinate(settings.latitude_deg, 90.0),
            coordinate(settings.longitude_deg, 180.0),
        )
    } else {
        (None, None)
    };

    let mut commands = vec![NightLightCommand::Set {
        temperature_k: Some(temp_k),
        mode: Some(mode.clone()),
        start_minute,
        end_minute,
        latitude_deg,
        longitude_deg,
        transition_mins: Some(transition_mins),
    }];

    if !settings.enabled && mode != "off" {
        commands.push(NightLightCommand::Off);
    }

    commands
}

fn is_independent_output(output: &OutputSummary) -> bool {
    output.enabled
        && output
            .mirror_of
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .is_empty()
}

fn layout_sort_rank(output: &OutputSummary) -> u8 {
    if is_independent_output(output) {
        0
    } else if output.enabled {
        1
    } else {
        2
    }
}

pub(crate) fn build_monitor_layout_entry(
    output: &OutputSummary,
    confirm: bool,
    suppress_confirm_popover: bool,
) -> MonitorLayoutEntry {
    let mirror = output
        .mirror_of
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    MonitorLayoutEntry {
        name: output.name.trim().to_owned(),
        width: (output.width > 0).then_some(output.width),
        height: (output.height > 0).then_some(output.height),
        refresh_mhz: (output.refresh_mhz > 0).then_some(output.refresh_mhz),
        scale_120: (output.scale_120 > 0).then_some(output.scale_120),
        transform: Some(output.transform % 4),
        x: Some(output.x),
        y: Some(output.y),
        mirror_of: Some(mirror),
        enabled: Some(output.enabled),
        vrr: Some(output.vrr),
        tearing: Some(output.tearing),
        hdr: output.enabled.then_some(output.hdr_enabled),
        confirm,
        suppress_confirm_popover,
    }
}

#[must_use]
pub(crate) fn build_monitor_set_command(
    output: &OutputSummary,
    confirm: bool,
    suppress_confirm_popover: bool,
) -> MonitorCommand {
    let entry = build_monitor_layout_entry(output, confirm, suppress_confirm_popover);
    MonitorCommand::Set {
        name: entry.name,
        width: entry.width,
        height: entry.height,
        refresh_mhz: entry.refresh_mhz,
        scale_120: entry.scale_120,
        transform: entry.transform,
        x: entry.x,
        y: entry.y,
        mirror_of: entry.mirror_of,
        enabled: entry.enabled,
        vrr: entry.vrr,
        tearing: entry.tearing,
        hdr: entry.hdr,
        confirm: entry.confirm,
        suppress_confirm_popover: entry.suppress_confirm_popover,
    }
}

fn validate_and_order_outputs(outputs: &[OutputSummary]) -> Result<Vec<&OutputSummary>, String> {
    if outputs.is_empty() {
        return Err("Display layout must contain at least one monitor".to_owned());
    }
    if outputs.iter().any(|o| o.name.trim().is_empty()) {
        return Err("Display connector name must not be empty".to_owned());
    }
    if !outputs.iter().any(is_independent_output) {
        return Err("At least one enabled, non-mirrored display must remain active".to_owned());
    }

    let mut ordered: Vec<&OutputSummary> = outputs.iter().collect();
    ordered.sort_by_key(|o| layout_sort_rank(o));
    Ok(ordered)
}

pub(crate) fn order_display_layout_entries(
    outputs: &[OutputSummary],
) -> Result<Vec<MonitorLayoutEntry>, String> {
    let ordered = validate_and_order_outputs(outputs)?;
    Ok(ordered
        .into_iter()
        .map(|output| build_monitor_layout_entry(output, false, true))
        .collect())
}

pub(crate) fn order_display_layout_commands(
    outputs: &[OutputSummary],
) -> Result<Vec<MonitorCommand>, String> {
    let ordered = validate_and_order_outputs(outputs)?;
    Ok(ordered
        .into_iter()
        .map(|output| build_monitor_set_command(output, false, true))
        .collect())
}

pub(crate) fn apply_display_layout_with_rollback(
    outputs: &[OutputSummary],
    baseline: &[OutputSummary],
    mut apply_cmd: impl FnMut(MonitorCommand) -> Result<OutputSummary, String>,
) -> Result<(), String> {
    let commands = order_display_layout_commands(outputs)?;
    let mut applied_names: Vec<String> = Vec::with_capacity(commands.len());
    for cmd in commands {
        let name = match &cmd {
            MonitorCommand::Set { name, .. } => name.clone(),
            _ => String::new(),
        };
        if let Err(err) = apply_cmd(cmd) {
            let failed = rollback_display_layout(baseline, &applied_names, &mut apply_cmd);
            return Err(format_rollback_error(err, &failed));
        }
        applied_names.push(name);
    }
    Ok(())
}

fn resolve_rollback_targets<'a>(
    baseline: &'a [OutputSummary],
    applied_names: &[String],
) -> (Vec<&'a OutputSummary>, Vec<(String, String)>) {
    let mut targets: Vec<&OutputSummary> = Vec::with_capacity(applied_names.len());
    let mut missing = Vec::new();
    for applied in applied_names {
        let Some(base) = baseline.iter().find(|out| out.name.trim() == applied) else {
            missing.push((applied.clone(), "missing baseline snapshot".to_owned()));
            continue;
        };
        if !targets.iter().any(|t| t.name.trim() == applied) {
            targets.push(base);
        }
    }
    targets.sort_by_key(|out| layout_sort_rank(out));
    (targets, missing)
}

fn rollback_display_layout(
    baseline: &[OutputSummary],
    applied_names: &[String],
    apply_cmd: &mut impl FnMut(MonitorCommand) -> Result<OutputSummary, String>,
) -> Vec<(String, String)> {
    let (targets, mut failed) = resolve_rollback_targets(baseline, applied_names);
    for base in targets {
        // Preserve pending compositor HDR guard if the output was already unconfirmed pre-apply.
        let confirm = base.hdr_revert_remaining_secs.is_none();
        if let Err(rb_err) = apply_cmd(build_monitor_set_command(base, confirm, true)) {
            failed.push((base.name.clone(), rb_err));
        }
    }
    failed
}

fn format_rollback_error(err: String, failed: &[(String, String)]) -> String {
    if failed.is_empty() {
        return err;
    }
    let details: Vec<String> = failed
        .iter()
        .map(|(name, rb_err)| format!("{name}: {rb_err}"))
        .collect();
    format!("{err}; rollback failed for {}", details.join(", "))
}
