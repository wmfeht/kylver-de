// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;

use kylver_luau::desktop::{DesktopContext, DesktopWidgetInstance};

use crate::desktop_permissions::{GrantBinding, GrantDecision, InboundRegistration};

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

pub(crate) fn register_granted_inbound_rules(state: &mut CoordinatorState, placement_id: &str) {
    let Some(inst) = state.instances.get(placement_id) else {
        return;
    };
    let rules = inst.inbound_rules.clone();
    let origin = inst.source;
    let package_digest = inst.package_digest.clone();
    let fingerprints = inst.rule_fingerprints.clone();
    for rule in rules {
        let Some(fp) = fingerprints.get(&rule.id) else {
            continue;
        };
        let binding = GrantBinding {
            origin,
            package_digest: package_digest.clone(),
            normalized_rule_fingerprint: fp.clone(),
        };
        let (decision, _) = state
            .grants
            .effective_decision(placement_id, &rule.id, &binding);
        if decision == GrantDecision::Granted {
            let _ = state.inbound.register_action(InboundRegistration {
                placement_id,
                rule,
                subscribed: true,
                granted: true,
            });
        }
    }
}

pub(crate) fn restore_after_unlock(state: &mut CoordinatorState) {
    state.policy.set_locked(false);
    let ids: Vec<String> = state.instances.keys().cloned().collect();
    for id in ids {
        restore_placement_after_unlock(state, &id);
    }
}

fn restore_placement_after_unlock(state: &mut CoordinatorState, id: &str) {
    let is_healthy = state
        .instances
        .get(id)
        .is_some_and(|inst| matches!(inst.health.status, WidgetHealthStatus::Healthy));
    if !is_healthy {
        return;
    }
    let is_private = state
        .editor
        .live_config
        .widgets
        .iter()
        .any(|w| w.id == id && w.private);
    if let Some(inst) = state.instances.get_mut(id) {
        state.policy.activate_placement(id, inst.generation);
        inst.needs_fresh_snapshot |= is_private;
    }
    register_granted_inbound_rules(state, id);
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
    let has_instance = if let Some(inst) = state.instances.get_mut(placement_id) {
        inst.health.clear_for_retry();
        state
            .policy
            .activate_placement(placement_id, inst.generation);
        true
    } else {
        false
    };
    if has_instance && !state.locked {
        register_granted_inbound_rules(state, placement_id);
    }
    true
}

pub(crate) fn swap_candidate_generation(
    state: &mut CoordinatorState,
    candidate: SwapCandidate<'_>,
    context: DesktopContext,
    now_ms: u64,
) -> SwapOutcome {
    let Some(meta) = capture_swap_meta(state, &candidate) else {
        return SwapOutcome::MissingInstance;
    };
    if meta.trust_changed {
        invalidate_trust_before_swap(state, &candidate, &meta);
    }
    let SwapCandidate {
        placement_id,
        bundle,
        new_source,
        new_package_digest,
        new_permissions_fingerprint,
    } = candidate;
    let mounted = DesktopWidgetInstance::mount(placement_id, bundle, context, now_ms);
    let identity = SwappedIdentity {
        placement_id,
        new_source,
        new_package_digest,
        new_permissions_fingerprint,
    };
    match mounted {
        Ok((new_inst, _)) => install_swapped_instance(state, identity, meta, new_inst),
        Err(err) => {
            let error = err.to_string();
            if meta.trust_changed {
                state.instances.remove(placement_id);
                record_instance_fault(state, placement_id, &error, now_ms);
                SwapOutcome::StoppedTrustChangedMountFailed { error }
            } else {
                record_instance_fault(state, placement_id, &error, now_ms);
                SwapOutcome::RejectedKeepPrevious { error }
            }
        }
    }
}

struct SwappedIdentity<'a> {
    placement_id: &'a str,
    new_source: kylver_luau::ManifestSource,
    new_package_digest: &'a str,
    new_permissions_fingerprint: &'a str,
}

struct SwapMeta {
    trust_changed: bool,
    output_id: String,
    plugin_id: String,
    rule_fingerprints: std::collections::BTreeMap<String, String>,
    inbound_rules: Vec<kylver_luau::ext_manifest::IpcReceiveRule>,
}

fn capture_swap_meta(state: &CoordinatorState, candidate: &SwapCandidate<'_>) -> Option<SwapMeta> {
    let existing = state.instances.get(candidate.placement_id)?;
    let trust_changed = existing.source != candidate.new_source
        || existing.package_digest != candidate.new_package_digest
        || existing.permissions_fingerprint != candidate.new_permissions_fingerprint;
    Some(SwapMeta {
        trust_changed,
        output_id: existing.output_identity.clone(),
        plugin_id: existing.plugin_id.clone(),
        rule_fingerprints: existing.rule_fingerprints.clone(),
        inbound_rules: existing.inbound_rules.clone(),
    })
}

fn invalidate_trust_before_swap(
    state: &mut CoordinatorState,
    candidate: &SwapCandidate<'_>,
    meta: &SwapMeta,
) {
    state.policy.disable_placement(candidate.placement_id);
    state.inbound.unregister_placement(candidate.placement_id);
    for (rule_id, fp) in &meta.rule_fingerprints {
        let binding = GrantBinding {
            origin: candidate.new_source,
            package_digest: candidate.new_package_digest.to_owned(),
            normalized_rule_fingerprint: fp.clone(),
        };
        let _ = state
            .grants
            .reconcile_binding(candidate.placement_id, rule_id, &binding);
    }
}

fn install_swapped_instance(
    state: &mut CoordinatorState,
    id: SwappedIdentity<'_>,
    meta: SwapMeta,
    new_inst: DesktopWidgetInstance,
) -> SwapOutcome {
    let generation = state.alloc_generation();
    let scene = new_inst.scene().clone();
    let mut health = state
        .health_records
        .get(id.placement_id)
        .cloned()
        .unwrap_or_default();
    health.clear_for_retry();
    let replacement = LiveWidgetInstance {
        placement_id: id.placement_id.to_owned(),
        plugin_id: meta.plugin_id,
        output_identity: meta.output_id,
        generation,
        source: id.new_source,
        package_digest: id.new_package_digest.to_owned(),
        permissions_fingerprint: id.new_permissions_fingerprint.to_owned(),
        rule_fingerprints: meta.rule_fingerprints,
        inbound_rules: meta.inbound_rules,
        instance: new_inst,
        last_safe_scene: scene,
        health: health.clone(),
        fading_out: false,
        needs_fresh_snapshot: false,
    };
    state
        .health_records
        .insert(id.placement_id.to_owned(), health);
    state
        .instances
        .insert(id.placement_id.to_owned(), replacement);
    state.policy.replace_placement(id.placement_id, generation);
    if !meta.trust_changed && !state.locked {
        register_granted_inbound_rules(state, id.placement_id);
    }
    SwapOutcome::Swapped {
        generation,
        stopped_old_first: meta.trust_changed,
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
