// SPDX-License-Identifier: MIT

//! Server-side `kylver_shell_v1` v7 HDR request handlers with inline wire-size guards.

use std::os::fd::OwnedFd;

use kylver_core::{OutputId, WindowId};
use kylver_protocol::{ipc::HdrSaveScope, wayland::unpack_u64};
use kylver_tokens::hdr::{HdrContentPatch, HdrRuleSource, OutputHdrPatch, SdrToHdrPatch};
use serde::Deserialize;
use tracing::{debug, warn};

use super::payloads::{MAX_INLINE_SHELL_REPLY_BYTES, read_hdr_patch_memfd};
use crate::{color_management::edid_calibration_from_summary, state::KylverState};

const MAX_HDR_LABEL_BYTES: usize = 256;

#[derive(Deserialize)]
struct WindowHdrPatchWire {
    #[serde(default)]
    sdr: Option<SdrToHdrPatch>,
    #[serde(default)]
    hdr: Option<HdrContentPatch>,
}

fn resolve_window_output(state: &KylverState, win_id: WindowId) -> Option<OutputId> {
    state
        .core
        .output_for_window(win_id)
        .or_else(|| state.focused_output().map(|m| m.id))
        .or_else(|| state.primary_output().map(|m| m.id))
}

fn resolve_output_target(
    state: &KylverState,
    output_name: &str,
) -> Option<(OutputId, String, String)> {
    let trimmed = output_name.trim();
    let managed = if trimmed.is_empty() {
        state.focused_output().or_else(|| state.primary_output())
    } else {
        state.outputs.output_by_name(trimmed)
    }?;
    Some((
        managed.id,
        managed.info.name.clone(),
        managed.info.serial.clone(),
    ))
}

fn window_override_summary(
    state: &KylverState,
    win_id: WindowId,
    output_id: Option<OutputId>,
) -> Option<(bool, HdrRuleSource)> {
    let res = state.resolve_window_hdr_on_output(win_id, output_id?)?;
    Some((
        res.resolved.source != HdrRuleSource::OutputDefault,
        res.resolved.source,
    ))
}

fn output_effective_peak(state: &KylverState, output_id: OutputId) -> Option<u32> {
    let managed = state.outputs.get(output_id)?;
    let serial = (!managed.info.serial.trim().is_empty()).then_some(managed.info.serial.as_str());
    let edid = edid_calibration_from_summary(&managed.info);
    let cal = state
        .hdr_store
        .effective_calibration(&managed.info.name, serial, edid);
    Some(cal.effective_peak_nits.round() as u32)
}

pub(super) fn set_window_hdr(state: &mut KylverState, (lo, hi): (u32, u32), patch_json: &str) {
    if patch_json.len() > MAX_INLINE_SHELL_REPLY_BYTES {
        warn!(
            bytes = patch_json.len(),
            cap = MAX_INLINE_SHELL_REPLY_BYTES,
            "ignoring oversized kylver_shell_manager_v1.set_window_hdr payload"
        );
        return;
    }
    let wid = WindowId(unpack_u64(lo, hi));
    if wid.0 == 0 || !state.windows.contains_key(&wid) {
        return;
    }
    let wire: WindowHdrPatchWire = match serde_json::from_str(patch_json) {
        Ok(parsed) => parsed,
        Err(err) => {
            warn!(window = wid.0, error = %err, "ignoring malformed set_window_hdr JSON");
            return;
        }
    };
    let output_id = resolve_window_output(state, wid);
    let prev_summary = window_override_summary(state, wid, output_id);
    if let Err(err) =
        state
            .hdr_store
            .set_window_session_override(wid, wire.sdr.as_ref(), wire.hdr.as_ref())
    {
        warn!(window = wid.0, error = %err, "rejected set_window_hdr patch");
        return;
    }
    state.notify_window_hdr_changed(wid);
    let next_summary = window_override_summary(state, wid, output_id);
    if prev_summary != next_summary {
        state.push_shell_state_snapshot();
    }
}

pub(super) fn save_window_hdr(
    state: &mut KylverState,
    (lo, hi): (u32, u32),
    scope_raw: &str,
    label_raw: &str,
    output_scoped: bool,
) {
    let wid = WindowId(unpack_u64(lo, hi));
    if wid.0 == 0 {
        return;
    }
    let scope = match scope_raw.trim() {
        "app" => HdrSaveScope::App,
        "window" => HdrSaveScope::Window,
        other => {
            warn!(
                window = wid.0,
                scope = other,
                "ignoring save_window_hdr with invalid scope"
            );
            return;
        }
    };
    let Some(oid) = resolve_window_output(state, wid) else {
        return;
    };
    let Some(lineage) = state.build_hdr_lineage_for_output(wid, oid) else {
        return;
    };
    let label = crate::hdr_store::truncate_utf8(label_raw, MAX_HDR_LABEL_BYTES);
    let nodes = lineage.nodes();
    match state.hdr_store.save_window_hdr(
        &nodes,
        lineage.output_cfg.as_ref(),
        lineage.calibration,
        scope,
        label,
        output_scoped,
    ) {
        Ok(outcome) => {
            debug!(window = wid.0, rule = %outcome.rule.id, "saved window HDR rule via shell v7");
            state.notify_all_hdr_state_changed();
        }
        Err(err) => warn!(window = wid.0, error = %err, "rejected save_window_hdr request"),
    }
}

pub(super) fn reset_window_hdr(state: &mut KylverState, (lo, hi): (u32, u32), delete_saved: bool) {
    let wid = WindowId(unpack_u64(lo, hi));
    if wid.0 == 0 {
        return;
    }
    let Some(oid) = resolve_window_output(state, wid) else {
        return;
    };
    let Some(lineage) = state.build_hdr_lineage_for_output(wid, oid) else {
        return;
    };
    let nodes = lineage.nodes();
    match state.hdr_store.reset_window_hdr(
        &nodes,
        lineage.output_cfg.as_ref(),
        lineage.calibration,
        delete_saved,
    ) {
        Ok(_) => state.notify_all_hdr_state_changed(),
        Err(err) => warn!(window = wid.0, error = %err, "rejected reset_window_hdr request"),
    }
}

pub(super) fn set_output_hdr(state: &mut KylverState, output_name: &str, patch_json: &str) {
    if patch_json.len() > MAX_INLINE_SHELL_REPLY_BYTES {
        warn!(
            output = output_name,
            bytes = patch_json.len(),
            cap = MAX_INLINE_SHELL_REPLY_BYTES,
            "ignoring oversized kylver_shell_manager_v1.set_output_hdr payload"
        );
        return;
    }
    apply_output_hdr_patch_json(state, output_name, patch_json);
}

pub(super) fn set_output_hdr_fd(
    state: &mut KylverState,
    output_name: &str,
    memfd: OwnedFd,
    byte_size: u32,
) {
    match read_hdr_patch_memfd(memfd, byte_size) {
        Ok(json) => apply_output_hdr_patch_json(state, output_name, &json),
        Err(err) => {
            warn!(
                output = output_name,
                byte_size,
                error = %err,
                "failed to read set_output_hdr_fd memfd payload"
            );
        }
    }
}

fn apply_output_hdr_patch_json(state: &mut KylverState, output_name: &str, patch_json: &str) {
    let patch: OutputHdrPatch = match serde_json::from_str(patch_json) {
        Ok(parsed) => parsed,
        Err(err) => {
            warn!(output = output_name, error = %err, "ignoring malformed set_output_hdr JSON");
            return;
        }
    };
    let Some((oid, name, serial_raw)) = resolve_output_target(state, output_name) else {
        warn!(
            output = output_name,
            "ignoring set_output_hdr for unknown output"
        );
        return;
    };
    let serial = (!serial_raw.trim().is_empty()).then_some(serial_raw.as_str());
    let prev_force = state
        .hdr_store
        .output_config_for(&name, serial)
        .is_some_and(|c| c.force_hdr_capable);
    let prev_peak = output_effective_peak(state, oid);
    let updated = match state
        .hdr_store
        .upsert_output_patch(&name, serial, &patch, true)
    {
        Ok(cfg) => cfg,
        Err(err) => {
            warn!(output = %name, error = %err, "rejected set_output_hdr patch");
            return;
        }
    };
    if prev_force != updated.force_hdr_capable {
        let _ = state.recompute_output_hdr_capability(oid, Some(prev_force));
    }
    let next_peak = output_effective_peak(state, oid);
    state.notify_color_management_output_changed(oid);
    state.hdr_state_dirty_for_popover = true;
    state.needs_redraw = true;
    if prev_force != updated.force_hdr_capable || prev_peak != next_peak {
        state.push_shell_state_snapshot();
    }
}

pub(super) fn set_output_hdr_enabled(state: &mut KylverState, output_name: &str, enabled: bool) {
    if let Err(err) = state.set_output_hdr_enabled(output_name, enabled) {
        warn!(output = output_name, enabled, error = %err, "rejected set_output_hdr_enabled");
        state.queue_hdr_revert_error_if_missing(output_name, err);
    }
    state.poll_hdr_runtime_events();
}

pub(super) fn confirm_output_hdr(state: &mut KylverState, output_name: &str, keep: bool) {
    let result = if keep {
        state.confirm_output_hdr(output_name)
    } else {
        state.revert_output_hdr(output_name)
    };
    if let Err(err) = result {
        warn!(output = output_name, keep, error = %err, "rejected confirm_output_hdr");
    }
    state.poll_hdr_runtime_events();
}

pub(super) fn set_hdr_ab_compare(state: &mut KylverState, (lo, hi): (u32, u32), bypass: bool) {
    let wid = WindowId(unpack_u64(lo, hi));
    if wid.0 == 0 {
        return;
    }
    if bypass
        && (state.core.is_locked()
            || state.core.is_overview_active()
            || !state.windows.contains_key(&wid))
    {
        return;
    }
    if state.hdr_store.set_hdr_ab_compare(wid, bypass) {
        state.notify_window_hdr_changed(wid);
    }
}
