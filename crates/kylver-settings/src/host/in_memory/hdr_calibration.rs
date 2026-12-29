// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{CalibrationPatchEncoding, HdrCommand, OutputSummary};
use kylver_services::calibration::{ArgyllToolStatus, SensorProbeResult};

use super::trimmed_non_empty;
use crate::host::{
    CalibrationPatchSetRequest, CalibrationPatchSummarySnapshot, CalibrationPreflightReport,
    HdrSettingsSnapshot, HostResult, InMemorySettingsHost, OutputCalibrationStatusSnapshot,
};

pub(in crate::host) fn hdr_calibration_status(
    host: &InMemorySettingsHost,
    output: Option<&str>,
) -> HostResult<Vec<OutputCalibrationStatusSnapshot>> {
    let target = output
        .map(|s| trimmed_non_empty(s, "Output connector name"))
        .transpose()?;
    let mut g = host.lock();
    g.hdr_commands.push(HdrCommand::CalibrationStatus {
        output: target.clone(),
    });
    if let Some(name) = target {
        return Ok(vec![status_entry_for(&g.hdr, &g.displays.outputs, &name)]);
    }
    let out = g
        .displays
        .outputs
        .iter()
        .map(|d| status_entry_for(&g.hdr, &g.displays.outputs, &d.name))
        .collect();
    Ok(out)
}

pub(in crate::host) fn hdr_calibration_reload(
    host: &InMemorySettingsHost,
    output: Option<&str>,
) -> HostResult {
    let target = output
        .map(|s| trimmed_non_empty(s, "Output connector name"))
        .transpose()?;
    let mut g = host.lock();
    g.hdr_commands
        .push(HdrCommand::CalibrationReload { output: target });
    g.hdr_reload_calls = g.hdr_reload_calls.saturating_add(1);
    Ok(())
}

pub(in crate::host) fn hdr_calibration_patch_set(
    host: &InMemorySettingsHost,
    request: &CalibrationPatchSetRequest,
) -> HostResult {
    let name = trimmed_non_empty(&request.output, "Output connector name")?;
    validate_patch_rgb(request.rgb, request.surround_rgb)?;
    let mut g = host.lock();
    let hdr_enabled = g
        .displays
        .outputs
        .iter()
        .find(|o| o.name == name)
        .is_some_and(|o| o.hdr_enabled);
    validate_patch_polarity(hdr_enabled, request.encoding)?;
    let ttl_secs = request.ttl_secs.clamp(1, 60);
    g.hdr_commands.push(HdrCommand::CalibrationPatchSet {
        output: name.clone(),
        session_id: request.session_id,
        encoding: request.encoding,
        rgb: request.rgb,
        surround_rgb: request.surround_rgb,
        window_area_fraction: request.window_area_fraction.clamp(0.02, 1.0),
        apply_calibration_lut: request.apply_calibration_lut,
        ttl_secs,
    });
    let cal_enabled = g
        .hdr
        .outputs
        .get(&name)
        .is_some_and(|c| c.calibration_enabled);
    let entry = g
        .hdr
        .calibration_status
        .entry(name.clone())
        .or_insert_with(|| OutputCalibrationStatusSnapshot {
            output: name,
            hdr_enabled,
            calibration_enabled: cal_enabled,
            ..OutputCalibrationStatusSnapshot::default()
        });
    entry.hdr_enabled = hdr_enabled;
    let next_rev = entry.active_patch.as_ref().map_or(1, |p| p.revision + 1);
    entry.active_patch = Some(CalibrationPatchSummarySnapshot {
        session_id: request.session_id,
        revision: next_rev,
        encoding: request.encoding,
        rgb: request.rgb,
        apply_calibration_lut: request.apply_calibration_lut,
        remaining_ms: u64::from(ttl_secs) * 1000,
    });
    Ok(())
}

pub(in crate::host) fn hdr_calibration_patch_clear(
    host: &InMemorySettingsHost,
    output: &str,
    session_id: u64,
) -> HostResult {
    let name = trimmed_non_empty(output, "Output connector name")?;
    let mut g = host.lock();
    g.hdr_commands.push(HdrCommand::CalibrationPatchClear {
        output: name.clone(),
        session_id,
    });
    if let Some(entry) = g.hdr.calibration_status.get_mut(&name)
        && entry
            .active_patch
            .as_ref()
            .is_some_and(|p| p.session_id == session_id)
    {
        entry.active_patch = None;
    }
    Ok(())
}

pub(in crate::host) fn hdr_calibration_preflight(
    host: &InMemorySettingsHost,
    output: &str,
) -> HostResult<CalibrationPreflightReport> {
    let name = trimmed_non_empty(output, "Output connector name")?;
    let g = host.lock();
    let hdr_enabled = g
        .displays
        .outputs
        .iter()
        .find(|o| o.name == name)
        .is_some_and(|o| o.hdr_enabled);
    Ok(CalibrationPreflightReport {
        tools: ArgyllToolStatus {
            spotread: Some("/usr/bin/spotread".into()),
            colprof: Some("/usr/bin/colprof".into()),
            collink: Some("/usr/bin/collink".into()),
        },
        sensor: SensorProbeResult {
            connected: true,
            instrument_name: Some("Mock Colorimeter".to_owned()),
            detail: "In-memory calibration fixture".to_owned(),
        },
        ccss_entries: Vec::new(),
        hdr_enabled,
    })
}

pub(in crate::host) fn color_profile_pick_open(
    _host: &InMemorySettingsHost,
) -> HostResult<Option<std::path::PathBuf>> {
    Ok(None)
}

pub(in crate::host) fn color_profile_pick_save(
    _host: &InMemorySettingsHost,
    _default_name: &str,
) -> HostResult<Option<std::path::PathBuf>> {
    Ok(None)
}

fn status_entry_for(
    hdr: &HdrSettingsSnapshot,
    outputs: &[OutputSummary],
    name: &str,
) -> OutputCalibrationStatusSnapshot {
    if let Some(existing) = hdr.calibration_status.get(name) {
        return existing.clone();
    }
    let hdr_enabled = outputs
        .iter()
        .find(|o| o.name == name)
        .is_some_and(|o| o.hdr_enabled);
    let calibration_enabled = hdr.outputs.get(name).is_some_and(|c| c.calibration_enabled);
    OutputCalibrationStatusSnapshot {
        output: name.to_owned(),
        hdr_enabled,
        calibration_enabled,
        ..OutputCalibrationStatusSnapshot::default()
    }
}

fn validate_patch_rgb(rgb: [f32; 3], surround: [f32; 3]) -> HostResult {
    if !rgb.iter().chain(surround.iter()).all(|v| v.is_finite()) {
        return Err("Calibration patch RGB values must be finite".to_owned());
    }
    Ok(())
}

fn validate_patch_polarity(hdr_enabled: bool, encoding: CalibrationPatchEncoding) -> HostResult {
    let mismatch = matches!(
        (hdr_enabled, encoding),
        (true, CalibrationPatchEncoding::SdrRgb)
            | (
                false,
                CalibrationPatchEncoding::PqBt2020 | CalibrationPatchEncoding::LinearBt2020Nits
            )
    );
    if mismatch {
        return Err("Calibration patch encoding does not match output HDR polarity".to_owned());
    }
    Ok(())
}
