// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;

use kylver_luau::desktop::{DesktopContext, DesktopWidgetInstance};

use super::coordinator_types::{
    CoordinatorState, DESKTOP_PLANE_PANEL_PREFIX, FocusSession, HOT_RELOAD_DEBOUNCE_MS,
    LiveWidgetInstance, PendingHotReload, SwapCandidate, SwapOutcome, WidgetHealthStatus,
};
use super::input_region::{WidgetInputContext, compute_widget_hit_rects};
use super::placement_resolve::resolve_layout;

fn can_mount_surfaces(state: &CoordinatorState) -> bool {
    !state.disabled_by_flag && state.editor.live_config.enabled && !state.locked
}

pub(crate) fn reconcile_output_surfaces(state: &mut CoordinatorState) {
    if !can_mount_surfaces(state) {
        state.mounted_output_surfaces.clear();
        return;
    }
    let layout = resolve_layout(
        &state.editor.live_config,
        &state.editor.outputs,
        state.editor.per_output_cap,
        state.editor.session_cap,
    );
    let active_outputs: BTreeSet<String> = layout
        .active
        .iter()
        .map(|p| p.output_identity.clone())
        .collect();
    state
        .mounted_output_surfaces
        .retain(|out, _| active_outputs.contains(out));
    for out in active_outputs {
        state
            .mounted_output_surfaces
            .entry(out.clone())
            .or_insert_with(|| format!("{DESKTOP_PLANE_PANEL_PREFIX}{out}"));
    }
}

pub(crate) fn enter_focus(
    state: &mut CoordinatorState,
    output_identity: &str,
    prior_focus_panel: Option<String>,
) -> Option<String> {
    if state.locked || state.editor.editing {
        return None;
    }
    let focused_widget_id = state
        .instances
        .values()
        .find(|inst| {
            inst.output_identity == output_identity
                && matches!(inst.health.status, WidgetHealthStatus::Healthy)
        })
        .map(|inst| inst.placement_id.clone());
    let ret = focused_widget_id.clone();
    state.focus = Some(FocusSession {
        output_identity: output_identity.to_owned(),
        focused_widget_id,
        prior_focus_panel,
    });
    ret
}

pub(crate) fn exit_focus_restore_prior(state: &mut CoordinatorState) -> Option<String> {
    state.focus.take().and_then(|s| s.prior_focus_panel)
}

pub(crate) fn schedule_hot_reload(state: &mut CoordinatorState, plugin_id: &str, now_ms: u64) {
    state.pending_reloads.insert(
        plugin_id.to_owned(),
        PendingHotReload {
            plugin_id: plugin_id.to_owned(),
            due_ms: now_ms.saturating_add(HOT_RELOAD_DEBOUNCE_MS),
        },
    );
}

pub(crate) fn take_due_hot_reloads(state: &mut CoordinatorState, now_ms: u64) -> Vec<String> {
    let due: Vec<String> = state
        .pending_reloads
        .iter()
        .filter(|(_, entry)| entry.due_ms <= now_ms)
        .map(|(id, _)| id.clone())
        .collect();
    for id in &due {
        state.pending_reloads.remove(id);
    }
    due
}

pub(crate) fn record_instance_fault(
    state: &mut CoordinatorState,
    placement_id: &str,
    message: &str,
    now_ms: u64,
) -> bool {
    let record = state
        .health_records
        .entry(placement_id.to_owned())
        .or_default();
    let quarantined = record.record_fault(message, now_ms);
    if let Some(inst) = state.instances.get_mut(placement_id) {
        inst.health = record.clone();
        if quarantined {
            state.policy.disable_placement(placement_id);
            state.inbound.unregister_placement(placement_id);
        }
    }
    quarantined
}

pub(crate) fn retry_placement(state: &mut CoordinatorState, placement_id: &str) -> bool {
    let Some(record) = state.health_records.get_mut(placement_id) else {
        return false;
    };
    record.clear_for_retry();
    if let Some(inst) = state.instances.get_mut(placement_id) {
        inst.health.clear_for_retry();
    }
    true
}

pub(crate) fn swap_candidate_generation(
    state: &mut CoordinatorState,
    candidate: SwapCandidate<'_>,
    context: DesktopContext,
    now_ms: u64,
) -> SwapOutcome {
    let (trust_changed, output_id, plugin_id) = {
        let Some(existing) = state.instances.get(candidate.placement_id) else {
            return SwapOutcome::MissingInstance;
        };
        let changed = existing.source != candidate.new_source
            || existing.permissions_fingerprint != candidate.new_permissions_fingerprint;
        (
            changed,
            existing.output_identity.clone(),
            existing.plugin_id.clone(),
        )
    };

    if trust_changed {
        state.policy.disable_placement(candidate.placement_id);
        state.inbound.unregister_placement(candidate.placement_id);
        state.grants.revoke_placement(candidate.placement_id);
    }

    let mounted =
        DesktopWidgetInstance::mount(candidate.placement_id, candidate.bundle, context, now_ms);
    match mounted {
        Ok((new_inst, _outcome)) => {
            let generation = state.alloc_generation();
            let scene = new_inst.scene().clone();
            let mut health = state
                .health_records
                .get(candidate.placement_id)
                .cloned()
                .unwrap_or_default();
            health.clear_for_retry();
            let replacement = LiveWidgetInstance {
                placement_id: candidate.placement_id.to_owned(),
                plugin_id,
                output_identity: output_id,
                generation,
                source: candidate.new_source,
                package_digest: candidate.new_package_digest.to_owned(),
                permissions_fingerprint: candidate.new_permissions_fingerprint.to_owned(),
                instance: new_inst,
                last_safe_scene: scene,
                health: health.clone(),
                fading_out: false,
            };
            state
                .health_records
                .insert(candidate.placement_id.to_owned(), health);
            state
                .instances
                .insert(candidate.placement_id.to_owned(), replacement);
            SwapOutcome::Swapped {
                generation,
                stopped_old_first: trust_changed,
            }
        }
        Err(err) => {
            let msg = err.to_string();
            if trust_changed {
                state.instances.remove(candidate.placement_id);
            }
            record_instance_fault(state, candidate.placement_id, &msg, now_ms);
            SwapOutcome::RejectedKeepPrevious { error: msg }
        }
    }
}

pub(crate) fn compute_output_input_region(
    state: &CoordinatorState,
    output_identity: &str,
) -> Vec<(i32, i32, i32, i32)> {
    let layout = resolve_layout(
        state.editor.current_config(),
        &state.editor.outputs,
        state.editor.per_output_cap,
        state.editor.session_cap,
    );
    let mut rects = Vec::new();
    for resolved in layout
        .active
        .iter()
        .filter(|r| r.output_identity == output_identity)
    {
        let Some(cfg) = state
            .editor
            .current_config()
            .widgets
            .iter()
            .find(|w| w.id == resolved.id)
        else {
            continue;
        };
        let Some(inst) = state.instances.get(&resolved.id) else {
            continue;
        };
        let scene_size = inst
            .last_safe_scene
            .root
            .box_rect
            .map_or((cfg.size[0], cfg.size[1]), |b| (b[2], b[3]));
        let ctx = WidgetInputContext {
            bounds: resolved.rect,
            scene_size,
            opacity: cfg.opacity,
            interactive: cfg.interactive,
            visible: matches!(inst.health.status, WidgetHealthStatus::Healthy),
            locked: state.locked,
            editing: state.editor.editing,
            fading_out: inst.fading_out,
        };
        rects.extend(compute_widget_hit_rects(
            ctx,
            &inst.last_safe_scene.hit_rects,
        ));
    }
    super::input_region::to_protocol_input_region(&rects)
}
