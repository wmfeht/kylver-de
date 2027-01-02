// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_luau::ext_manifest::DesktopPermissions;
use serde_json::{Value, json};

use crate::desktop_permissions::GrantDecision;

use super::super::config::{
    ConfigAnchor, DesktopWidgetPlacement, DesktopWidgetsConfig, save_config_atomic,
};
use super::super::coordinator_lifecycle::{reconcile_output_surfaces, retry_placement};
use super::super::coordinator_types::CoordinatorState;
use super::super::placement_resolve::resolve_layout;

pub(super) fn list_payload(state: &CoordinatorState) -> Value {
    let config = state.editor.current_config();
    let layout = resolve_layout(
        config,
        &state.editor.outputs,
        state.editor.per_output_cap,
        state.editor.session_cap,
    );
    let active_rects: BTreeMap<&str, [f32; 2]> = layout
        .active
        .iter()
        .map(|a| (a.id.as_str(), [a.rect.width, a.rect.height]))
        .collect();
    let parked_reasons: BTreeMap<&str, String> = layout
        .parked
        .iter()
        .map(|p| (p.id.as_str(), format!("{:?}", p.reason)))
        .collect();

    let widgets: Vec<Value> = config
        .widgets
        .iter()
        .map(|w| {
            let effective_size = active_rects.get(w.id.as_str()).copied().unwrap_or(w.size);
            let parked_reason = parked_reasons.get(w.id.as_str()).cloned();
            let health = state.health_records.get(&w.id);
            let effective_opacity = if config.pause_animations {
                w.opacity.min(1.0)
            } else {
                w.opacity
            };
            json!({
                "id": w.id,
                "plugin": w.plugin,
                "output": w.output,
                "workspace": w.workspace,
                "z": w.z,
                "opacity": w.opacity,
                "requested_opacity": w.opacity,
                "effective_opacity": effective_opacity,
                "requested_size": w.size,
                "effective_size": effective_size,
                "interactive": w.interactive,
                "enabled": w.enabled,
                "private": w.private,
                "parked": parked_reason.is_some(),
                "parked_reason": parked_reason,
                "health_status": health.map_or("healthy", |h| h.status.as_str()),
                "last_error": health.and_then(|h| h.last_error.clone()),
            })
        })
        .collect();
    let parked: Vec<Value> = layout
        .parked
        .iter()
        .map(|p| json!({ "id": p.id, "reason": format!("{:?}", p.reason) }))
        .collect();
    json!({
        "enabled": config.enabled && !state.disabled_by_flag,
        "pause_animations": config.pause_animations,
        "plane_mode": state.plane_mode.as_str(),
        "editing": state.editor.editing,
        "primary_output": state.editor.primary_output_identity(),
        "widgets": widgets,
        "parked": parked,
    })
}

pub(super) fn catalog_payload(state: &CoordinatorState) -> Value {
    let items: Vec<Value> = state
        .catalog
        .packages
        .values()
        .map(|pkg| {
            let missing_permissions = pkg
                .manifest
                .permissions
                .as_ref()
                .map_or_else(Vec::new, declared_permission_labels);
            json!({
                "id": pkg.id,
                "name": pkg.manifest.name,
                "version": pkg.manifest.version,
                "description": pkg.manifest.description,
                "source": format!("{:?}", pkg.source),
                "overrides_bundled": pkg.overrides_bundled,
                "package_digest": pkg.package_digest,
                "missing_permissions": missing_permissions,
            })
        })
        .collect();
    json!({ "packages": items })
}

fn declared_permission_labels(perms: &DesktopPermissions) -> Vec<String> {
    let mut labels = Vec::new();
    for rule in &perms.ipc.call {
        labels.push(format!("ipc.call:{}", rule.id));
    }
    for rule in &perms.ipc.receive {
        labels.push(format!("ipc.receive:{}", rule.id));
    }
    for rule in &perms.process.run {
        labels.push(format!("process.run:{}", rule.id));
    }
    for scope in &perms.services.read {
        labels.push(format!("service:{scope}"));
    }
    labels
}

pub(super) fn grants_payload(state: &CoordinatorState) -> Value {
    let mut rules: Vec<Value> = state
        .grants
        .records()
        .map(|rec| {
            json!({
                "placement_id": rec.placement_id,
                "rule_id": rec.rule_id,
                "decision": decision_label(rec.decision),
                "grant_revision": rec.grant_revision,
                "origin": format!("{:?}", rec.origin()),
            })
        })
        .collect();
    for (placement_id, inst) in &state.instances {
        for rule_id in inst.rule_fingerprints.keys() {
            if state.grants.record(placement_id, rule_id).is_none() {
                rules.push(json!({
                    "placement_id": placement_id,
                    "rule_id": rule_id,
                    "decision": "pending",
                    "grant_revision": 0,
                    "origin": format!("{:?}", inst.source),
                }));
            }
        }
    }
    let entries: Vec<Value> = state
        .audit
        .entries()
        .iter()
        .map(|e| {
            json!({
                "placement_id": e.placement_id,
                "rule_id": e.rule_id,
                "outcome": format!("{:?}", e.outcome),
                "timing_ms": e.timing_ms,
                "byte_count": e.byte_count,
            })
        })
        .collect();
    json!({ "count": state.grants.len(), "rules": rules, "audit": entries })
}

const fn decision_label(decision: GrantDecision) -> &'static str {
    match decision {
        GrantDecision::Granted => "granted",
        GrantDecision::Denied => "denied",
        GrantDecision::Pending => "pending",
    }
}

pub(super) fn set_pause_animations(
    state: &mut CoordinatorState,
    args: &[String],
) -> Result<Value, String> {
    let raw = args
        .first()
        .ok_or_else(|| "set-pause-animations requires boolean argument".to_owned())?;
    let paused = parse_bool_arg(raw)?;
    mutate_live_config(state, |cfg| cfg.pause_animations = paused)?;
    Ok(json!({ "ok": true, "pause_animations": paused }))
}

pub(super) fn set_enabled_command(
    state: &mut CoordinatorState,
    args: &[String],
) -> Result<Value, String> {
    let placement_id = args
        .first()
        .ok_or_else(|| "set-enabled requires placement_id and boolean".to_owned())?;
    let enabled = parse_bool_arg(
        args.get(1)
            .ok_or_else(|| "set-enabled requires boolean argument".to_owned())?,
    )?;
    let mut found = false;
    mutate_live_config(state, |cfg| {
        if let Some(w) = cfg.widgets.iter_mut().find(|w| w.id == *placement_id) {
            w.enabled = enabled;
            found = true;
        }
    })?;
    if !found {
        return Err(format!("unknown placement `{placement_id}`"));
    }
    if !enabled {
        state.policy.disable_placement(placement_id);
        state.inbound.unregister_placement(placement_id);
        state.instances.remove(placement_id);
    }
    Ok(json!({ "ok": true, "id": placement_id, "enabled": enabled }))
}

pub(super) fn remove_command(
    state: &mut CoordinatorState,
    args: &[String],
) -> Result<Value, String> {
    let placement_id = args
        .first()
        .ok_or_else(|| "remove requires placement_id argument".to_owned())?;
    let mut removed = false;
    mutate_live_config(state, |cfg| {
        let before = cfg.widgets.len();
        cfg.widgets.retain(|w| w.id != *placement_id);
        removed = cfg.widgets.len() < before;
    })?;
    if !removed {
        return Err(format!("unknown placement `{placement_id}`"));
    }
    state.policy.disable_placement(placement_id);
    state.inbound.unregister_placement(placement_id);
    state.grants.remove_placement(placement_id);
    state.instances.remove(placement_id);
    state.health_records.remove(placement_id);
    Ok(json!({ "ok": true, "removed": placement_id }))
}

pub(super) fn move_to_output_command(
    state: &mut CoordinatorState,
    args: &[String],
) -> Result<Value, String> {
    let placement_id = args
        .first()
        .ok_or_else(|| "move-to-output requires placement_id argument".to_owned())?;
    let target_output = args
        .get(1)
        .map(String::as_str)
        .or_else(|| state.editor.primary_output_identity())
        .unwrap_or("primary")
        .to_owned();
    let mut found = false;
    mutate_live_config(state, |cfg| {
        if let Some(w) = cfg.widgets.iter_mut().find(|w| w.id == *placement_id) {
            w.output.clone_from(&target_output);
            found = true;
        }
    })?;
    if !found {
        return Err(format!("unknown placement `{placement_id}`"));
    }
    Ok(json!({ "ok": true, "id": placement_id, "output": target_output }))
}

pub(super) fn retry_command(
    state: &mut CoordinatorState,
    args: &[String],
) -> Result<Value, String> {
    let placement_id = args
        .first()
        .ok_or_else(|| "retry requires placement_id argument".to_owned())?;
    let ok = retry_placement(state, placement_id);
    Ok(json!({ "ok": ok, "id": placement_id }))
}

pub(super) fn add_widget_command(
    state: &mut CoordinatorState,
    args: &[String],
) -> Result<Value, String> {
    let plugin_id = args
        .first()
        .ok_or_else(|| "add requires plugin_id argument".to_owned())?;
    let (size, output) = {
        let pkg = state
            .catalog
            .packages
            .get(plugin_id)
            .ok_or_else(|| format!("unknown desktop widget package `{plugin_id}`"))?;
        let sz = pkg
            .manifest
            .desktop
            .as_ref()
            .map_or([320.0, 200.0], |d| d.preferred_size);
        let out = state
            .editor
            .primary_output_identity()
            .unwrap_or("primary")
            .to_owned();
        (sz, out)
    };
    let slug = plugin_id.replace('.', "-");
    let mut new_id = slug.clone();
    let mut idx = 2usize;
    while state
        .editor
        .live_config
        .widgets
        .iter()
        .any(|w| w.id == new_id)
    {
        new_id = format!("{slug}-{idx}");
        idx += 1;
    }
    let placement = DesktopWidgetPlacement {
        id: new_id.clone(),
        plugin: plugin_id.clone(),
        output,
        workspace: "all".to_owned(),
        anchor: ConfigAnchor::TopLeft,
        offset: [48.0, 48.0],
        size,
        z: 10,
        opacity: 1.0,
        interactive: false,
        enabled: true,
        private: false,
        settings: BTreeMap::new(),
    };
    mutate_live_config(state, |cfg| {
        cfg.enabled = true;
        cfg.widgets.push(placement);
    })?;
    Ok(json!({ "ok": true, "id": new_id, "plugin": plugin_id }))
}

fn parse_bool_arg(raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "on" | "yes" => Ok(true),
        "false" | "0" | "off" | "no" => Ok(false),
        other => Err(format!("expected boolean argument, got `{other}`")),
    }
}

fn mutate_live_config(
    state: &mut CoordinatorState,
    mutate: impl FnOnce(&mut DesktopWidgetsConfig),
) -> Result<(), String> {
    let mut next = state.editor.live_config.clone();
    mutate(&mut next);
    if let Some(path) = state.paths.config_path.clone() {
        let digest = save_config_atomic(&path, &next).map_err(|err| err.to_string())?;
        state.editor.last_base_digest = digest;
    }
    state.editor.live_config = next.clone();
    if !state.editor.editing {
        state.editor.draft_config = next;
    }
    reconcile_output_surfaces(state);
    Ok(())
}
