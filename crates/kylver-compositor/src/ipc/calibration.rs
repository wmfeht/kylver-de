// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_core::OutputId;
use kylver_gpu::compute_calibration_patch_rect;
use kylver_protocol::ipc::{CalibrationPatchEncoding, ControlResponse, OutputSummary};
use kylver_tokens::hdr::{OutputHdrPatch, OutputPatchField};

use crate::{
    hdr_store::{
        CalibrationReloadResult, CalibrationStatusQuery, OutputCalibrationStatus, PatchSetRequest,
    },
    state::KylverState,
};

use super::monitors::{resolve_target_output, serialize_ok};

pub(super) struct CalibrationPatchRequest<'a> {
    pub(super) output: &'a str,
    pub(super) session_id: u64,
    pub(super) encoding: CalibrationPatchEncoding,
    pub(super) rgb: [f32; 3],
    pub(super) surround_rgb: [f32; 3],
    pub(super) window_area_fraction: f32,
    pub(super) apply_calibration_lut: bool,
    pub(super) ttl_secs: u32,
}

pub(super) fn effective_output_hdr_enabled(
    state: &KylverState,
    output_id: OutputId,
    info: &OutputSummary,
) -> bool {
    info.hdr_enabled
        || (state.simulated_nested_hdr && state.primary_output().is_none_or(|p| p.id == output_id))
}

pub(super) fn patch_touches_calibration_lut(patch: &OutputHdrPatch) -> bool {
    patch.calibration_enabled.is_some()
        || patch.calibration_profile.is_some()
        || patch.calibration_sdr_profile.is_some()
        || patch.calibration_tetrahedral.is_some()
        || patch.clear_fields.iter().any(|f| {
            matches!(
                f,
                OutputPatchField::CalibrationEnabled
                    | OutputPatchField::CalibrationProfile
                    | OutputPatchField::CalibrationSdrProfile
                    | OutputPatchField::CalibrationTetrahedral
            )
        })
}

pub(super) fn reload_output_calibration_with_primaries(
    state: &mut KylverState,
    output_id: OutputId,
    info: &OutputSummary,
) -> CalibrationReloadResult {
    state.reload_output_calibration_with_primaries(output_id, info)
}

pub(super) fn reload_all_calibration_luts(state: &mut KylverState) -> Vec<CalibrationReloadResult> {
    let outputs: Vec<(OutputId, OutputSummary)> = state
        .outputs
        .iter()
        .map(|m| (m.id, m.info.clone()))
        .collect();
    outputs
        .iter()
        .map(|(oid, info)| reload_output_calibration_with_primaries(state, *oid, info))
        .collect()
}

pub(super) fn handle_command(
    state: &mut KylverState,
    command: kylver_protocol::ipc::HdrCommand,
) -> Option<ControlResponse> {
    use kylver_protocol::ipc::HdrCommand::*;
    match command {
        CalibrationStatus { output } => Some(calibration_status(state, output.as_deref())),
        CalibrationReload { output } => Some(calibration_reload(state, output.as_deref())),
        CalibrationPatchSet {
            output,
            session_id,
            encoding,
            rgb,
            surround_rgb,
            window_area_fraction,
            apply_calibration_lut,
            ttl_secs,
        } => Some(calibration_patch_set(
            state,
            CalibrationPatchRequest {
                output: &output,
                session_id,
                encoding,
                rgb,
                surround_rgb,
                window_area_fraction,
                apply_calibration_lut,
                ttl_secs,
            },
        )),
        CalibrationPatchClear { output, session_id } => {
            Some(calibration_patch_clear(state, &output, session_id))
        }
        _ => None,
    }
}

pub(super) fn calibration_status(state: &mut KylverState, output: Option<&str>) -> ControlResponse {
    let now = Instant::now();
    if !state
        .hdr_store
        .prune_expired_calibration_patches(now)
        .is_empty()
    {
        state.needs_redraw = true;
    }
    let targets = match resolve_status_targets(state, output) {
        Ok(list) => list,
        Err(err) => return ControlResponse::err(err),
    };
    let statuses: Vec<OutputCalibrationStatus> = targets
        .into_iter()
        .map(|(oid, info)| build_output_status(state, oid, &info, now))
        .collect();
    if output.is_some()
        && let Some(single) = statuses.first()
    {
        return serialize_ok("hdr-calibration-status", single);
    }
    serialize_ok(
        "hdr-calibration-status",
        &serde_json::json!({ "outputs": statuses }),
    )
}

pub(super) fn calibration_reload(state: &mut KylverState, output: Option<&str>) -> ControlResponse {
    let now = Instant::now();
    if let Some(name) = output {
        let (oid, info) = match resolve_target_output(state, name) {
            Ok(found) => found,
            Err(err) => return ControlResponse::err(err),
        };
        let result = reload_output_calibration_with_primaries(state, oid, &info);
        if let Some(err) = result.error {
            return ControlResponse::err(err);
        }
        let status = build_output_status(state, oid, &info, now);
        return serialize_ok(format!("Reloaded calibration for {}", info.name), &status);
    }

    let results = reload_all_calibration_luts(state);
    let errors: Vec<String> = results.into_iter().filter_map(|r| r.error).collect();
    let statuses: Vec<OutputCalibrationStatus> = state
        .outputs
        .iter()
        .map(|m| build_output_status(state, m.id, &m.info, now))
        .collect();
    let payload = serde_json::json!({
        "outputs": statuses,
        "errors": errors,
    });
    if errors.is_empty() {
        serialize_ok("Reloaded HDR calibration profiles", &payload)
    } else {
        ControlResponse::ok_data(
            "Reloaded HDR calibration profiles with errors (fail-closed)",
            payload,
        )
    }
}

pub(super) fn calibration_patch_set(
    state: &mut KylverState,
    req: CalibrationPatchRequest<'_>,
) -> ControlResponse {
    if state.core.is_locked() {
        return ControlResponse::err("session is locked");
    }
    let (oid, info) = match resolve_target_output(state, req.output) {
        Ok(found) => found,
        Err(err) => return ControlResponse::err(err),
    };
    let is_independent = state.outputs.get(oid).is_some_and(|m| m.is_independent());
    if !is_independent {
        return ControlResponse::err(format!(
            "output `{}` is disabled or mirrored and cannot display calibration patches",
            info.name
        ));
    }
    let hdr_enabled = effective_output_hdr_enabled(state, oid, &info);
    let now = Instant::now();
    let lease = match state
        .hdr_store
        .calibration_mut()
        .set_patch(PatchSetRequest {
            output_id: oid,
            output_name: info.name.clone(),
            hdr_enabled,
            session_id: req.session_id,
            encoding: req.encoding,
            rgb: req.rgb,
            surround_rgb: req.surround_rgb,
            window_area_fraction: req.window_area_fraction,
            apply_calibration_lut: req.apply_calibration_lut,
            ttl_secs: req.ttl_secs,
            now,
        }) {
        Ok(lease) => lease,
        Err(err) => return ControlResponse::err(err),
    };
    let output_size = (info.width.max(1), info.height.max(1));
    let rect_px = compute_calibration_patch_rect(output_size, lease.window_area_fraction);
    let frame_seq = state.last_output_vblank(oid).map_or(0, |s| s.sequence);
    state.needs_redraw = true;
    serialize_ok(
        format!("Calibration patch set on {}", info.name),
        &serde_json::json!({
            "output": info.name,
            "session_id": lease.session_id,
            "revision": lease.revision,
            "encoding": lease.encoding,
            "rgb": lease.rgb,
            "surround_rgb": lease.surround_rgb,
            "window_area_fraction": lease.window_area_fraction,
            "apply_calibration_lut": lease.apply_calibration_lut,
            "rect_px": rect_px,
            "frame_seq": frame_seq,
            "remaining_ms": lease.remaining_ms(now),
        }),
    )
}

pub(super) fn calibration_patch_clear(
    state: &mut KylverState,
    output: &str,
    session_id: u64,
) -> ControlResponse {
    let (oid, info) = match resolve_target_output(state, output) {
        Ok(found) => found,
        Err(err) => return ControlResponse::err(err),
    };
    let cleared =
        match state
            .hdr_store
            .calibration_mut()
            .clear_patch(oid, session_id, Instant::now())
        {
            Ok(cleared) => cleared,
            Err(err) => return ControlResponse::err(err),
        };
    if cleared {
        state.needs_redraw = true;
    }
    serialize_ok(
        format!("Calibration patch cleared on {}", info.name),
        &serde_json::json!({
            "output": info.name,
            "session_id": session_id,
            "cleared": cleared,
        }),
    )
}

fn resolve_status_targets(
    state: &KylverState,
    output: Option<&str>,
) -> Result<Vec<(OutputId, OutputSummary)>, String> {
    if let Some(name) = output {
        return Ok(vec![resolve_target_output(state, name)?]);
    }
    Ok(state
        .outputs
        .iter()
        .map(|m| (m.id, m.info.clone()))
        .collect())
}

fn build_output_status(
    state: &KylverState,
    output_id: OutputId,
    info: &OutputSummary,
    now: Instant,
) -> OutputCalibrationStatus {
    let serial = (!info.serial.trim().is_empty()).then_some(info.serial.as_str());
    let calibration_enabled = state
        .hdr_store
        .output_config_for(&info.name, serial)
        .is_some_and(|c| c.calibration_enabled);
    let hdr_enabled = effective_output_hdr_enabled(state, output_id, info);
    state
        .hdr_store
        .calibration()
        .status_for(CalibrationStatusQuery {
            output_id,
            output_name: &info.name,
            hdr_enabled,
            calibration_enabled,
            now,
        })
}
