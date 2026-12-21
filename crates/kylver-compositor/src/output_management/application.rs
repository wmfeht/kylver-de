// SPDX-License-Identifier: MIT

//! Commit validated updates, rolling back partial changes in dependency order.
use super::{
    ConfigError, KylverState, OutputConfigId, OutputId, OutputSummary, PlannedHeadUpdate, Resource,
    ZwlrOutputConfigurationV1, sync_outputs,
    validation::{ValidationError, validate_configuration},
};
use crate::monitors::{SavedMonitorConfig, TearingPolicy};
use std::collections::BTreeSet;
use tracing::{debug, warn};

/// Returns the dependency-safe ordering rank for applying or rolling back an output summary:
/// 1. `0`: independent enabled heads (`enabled && mirror_of.is_none()`),
/// 2. `1`: mirrored enabled heads (`enabled && mirror_of.is_some()`),
/// 3. `2`: disabled heads (`!enabled`).
///
/// Applying or restoring heads in ascending rank guarantees that independent outputs are always
/// active before mirrors attach to them and before other outputs are disabled, avoiding transient
/// "cannot disable the last active monitor" or "cannot mirror disabled monitor" errors mid-batch.
pub(crate) fn restoration_order_rank(summary: &OutputSummary) -> u8 {
    if summary.enabled && summary.mirror_of.is_none() {
        0
    } else if summary.enabled {
        1
    } else {
        2
    }
}

/// Applies `planned` output reconfigurations atomically in dependency order, rolling back any
/// already-applied heads in dependency-safe [`restoration_order_rank`] order on partial failure.
///
/// Returns the pre-apply `(OutputId, OutputSummary)` snapshots on success so the caller can diff
/// which outputs changed.
pub(super) fn apply_planned_outputs(
    state: &mut KylverState,
    planned: &mut [PlannedHeadUpdate],
) -> Result<Vec<(OutputId, OutputSummary)>, String> {
    planned.sort_by_key(|p| restoration_order_rank(&p.next_summary));

    let rollback: Vec<(OutputId, OutputSummary)> = planned
        .iter()
        .filter_map(|p| {
            state
                .outputs
                .get(p.output_id)
                .map(|m| (p.output_id, m.info.clone()))
        })
        .collect();

    state.output_management.suppress_sync = true;
    let result = apply_batch(state, planned, rollback);
    state.output_management.suppress_sync = false;
    result
}

fn apply_batch(
    state: &mut KylverState,
    planned: &[PlannedHeadUpdate],
    rollback: Vec<(OutputId, OutputSummary)>,
) -> Result<Vec<(OutputId, OutputSummary)>, String> {
    for (index, item) in planned.iter().enumerate() {
        if let Err(err) = state.reconfigure_output(item.output_id, item.next_summary.clone()) {
            warn!(error = %err, "atomic zwlr_output_configuration_v1::apply failed; rolling back");
            restore_outputs(state, rollback, &planned[..index]);
            return Err(err);
        }
    }
    Ok(rollback)
}

fn restore_outputs(
    state: &mut KylverState,
    rollback: Vec<(OutputId, OutputSummary)>,
    applied: &[PlannedHeadUpdate],
) {
    let applied_set: BTreeSet<_> = applied.iter().map(|item| item.output_id).collect();
    let mut to_restore: Vec<(OutputId, OutputSummary)> = rollback
        .into_iter()
        .filter(|(id, _)| applied_set.contains(id))
        .collect();
    to_restore.sort_by_key(|(_, prev)| restoration_order_rank(prev));
    for (out_id, prev_summary) in to_restore {
        if let Err(rb_err) = state.reconfigure_output(out_id, prev_summary) {
            warn!(
                ?out_id,
                error = %rb_err,
                "unexpected failure while rolling back output during zwlr_output_configuration_v1::apply"
            );
        }
    }
}

pub(super) fn handle_config_commit(
    state: &mut KylverState,
    resource: &ZwlrOutputConfigurationV1,
    config_id: OutputConfigId,
    apply: bool,
) {
    let Some(cfg) = state.output_management.configs.get_mut(&config_id) else {
        return;
    };
    if cfg.used {
        resource.post_error(
            ConfigError::AlreadyUsed,
            "configuration has already been tested or applied",
        );
        return;
    }
    cfg.used = true;

    let outcome = {
        let Some(cfg_ref) = state.output_management.configs.get(&config_id) else {
            return;
        };
        validate_configuration(state, cfg_ref)
    };

    match outcome {
        Err(ValidationError::Cancelled) => {
            debug!(
                ?config_id,
                apply, "zwlr_output_configuration_v1 cancelled due to stale serial"
            );
            resource.cancelled();
        }
        Err(ValidationError::ProtocolError(err, msg)) => {
            warn!(?config_id, ?err, %msg, "zwlr_output_configuration_v1 protocol error");
            resource.post_error(err, msg);
        }
        Err(ValidationError::Failed(reason)) => {
            debug!(?config_id, apply, %reason, "zwlr_output_configuration_v1 failed");
            resource.failed();
        }
        Ok(mut planned) if apply => commit_plan(state, resource, &mut planned),
        Ok(_) => resource.succeeded(),
    }
}

fn commit_plan(
    state: &mut KylverState,
    resource: &ZwlrOutputConfigurationV1,
    planned: &mut [PlannedHeadUpdate],
) {
    let Ok(rollback) = apply_planned_outputs(state, planned) else {
        resource.failed();
        return;
    };
    for item in planned {
        let previous = rollback.iter().find(|(id, _)| *id == item.output_id);
        if previous.is_none_or(|(_, prev)| configuration_changed(prev, &item.next_summary)) {
            persist_update(state, item);
        }
    }
    resource.succeeded();
    sync_outputs(state);
}

fn configuration_changed(prev: &OutputSummary, next: &OutputSummary) -> bool {
    mode_changed(prev, next) || layout_changed(prev, next) || prev.vrr != next.vrr
}

fn mode_changed(prev: &OutputSummary, next: &OutputSummary) -> bool {
    prev.width != next.width || prev.height != next.height || prev.refresh_mhz != next.refresh_mhz
}

fn layout_changed(prev: &OutputSummary, next: &OutputSummary) -> bool {
    prev.scale_120 != next.scale_120
        || prev.transform != next.transform
        || prev.x != next.x
        || prev.y != next.y
        || prev.enabled != next.enabled
        || prev.mirror_of != next.mirror_of
}

fn preserved_tearing(state: &KylverState, next: &OutputSummary) -> TearingPolicy {
    if next.tearing != TearingPolicy::Off {
        next.tearing
    } else {
        state
            .monitor_store
            .get_for_output(
                &next.name,
                (!next.serial.trim().is_empty()).then_some(next.serial.as_str()),
            )
            .map_or(TearingPolicy::Off, |cfg| cfg.tearing)
    }
}

fn preserved_hdr(state: &KylverState, next: &OutputSummary) -> bool {
    let serial = (!next.serial.trim().is_empty()).then_some(next.serial.as_str());
    state
        .monitor_store
        .get_for_output(&next.name, serial)
        .is_some_and(|cfg| cfg.hdr)
}

fn persist_update(state: &mut KylverState, item: &PlannedHeadUpdate) {
    let preserved_tearing = preserved_tearing(state, &item.next_summary);
    let saved_hdr = preserved_hdr(state, &item.next_summary);
    if let Some(managed) = state.outputs.get_mut(item.output_id) {
        let mut pending = item.pending_change.clone();
        pending.tearing = preserved_tearing;
        // Preserve live post-reconfigure HDR (keeps HDR active mid-countdown, clears on disable).
        pending.hdr = managed.info.hdr_enabled;
        managed.info.tearing = preserved_tearing;
        managed.pending_change = Some(pending);
    }
    let saved = SavedMonitorConfig {
        name: item.next_summary.name.clone(),
        id: None,
        width: Some(item.next_summary.width),
        height: Some(item.next_summary.height),
        refresh_mhz: Some(item.next_summary.refresh_mhz),
        scale_120: Some(item.next_summary.scale_120),
        transform: Some(item.next_summary.transform),
        x: Some(item.next_summary.x),
        y: Some(item.next_summary.y),
        mirror_of: item.next_summary.mirror_of.clone(),
        enabled: Some(item.next_summary.enabled),
        serial: (!item.next_summary.serial.trim().is_empty())
            .then(|| item.next_summary.serial.clone()),
        tearing: preserved_tearing,
        vrr: item.next_summary.vrr,
        hdr: saved_hdr,
    };
    if let Err(err) = state.monitor_store.upsert_and_save(saved) {
        warn!(error = %err, "failed to persist monitors.toml during zwlr_output_management apply");
    }
}
