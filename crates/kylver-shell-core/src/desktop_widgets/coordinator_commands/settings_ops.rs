// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_luau::ext_manifest::{DesktopPermissions, ExtensionManifest};
use serde_json::{Value, json};

use crate::desktop_permissions::GrantDecision;

use super::super::config::{
    ConfigAnchor, DesktopWidgetPlacement, DesktopWidgetsConfig, save_config_atomic,
};
use super::super::coordinator_lifecycle::{reconcile_output_surfaces, retry_placement};
use super::super::coordinator_types::CoordinatorState;
use super::super::discovery::discover_desktop_packages;
use super::super::placement_resolve::resolve_layout;

pub(super) fn require_non_empty_arg<'a>(
    args: &'a [String],
    index: usize,
    name: &str,
) -> Result<&'a str, String> {
    let raw = args
        .get(index)
        .ok_or_else(|| format!("missing {name} argument"))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{name} must not be empty"));
    }
    Ok(trimmed)
}

fn ensure_catalog_loaded(state: &mut CoordinatorState) {
    if !state.disabled_by_flag && state.catalog.packages.is_empty() {
        state.catalog = discover_desktop_packages(
            state.paths.bundled_dir.as_deref(),
            state.paths.user_dir.as_deref(),
        );
    }
}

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
        .map(|w| placement_json(state, w, &active_rects, &parked_reasons))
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

fn placement_json(
    state: &CoordinatorState,
    w: &DesktopWidgetPlacement,
    active_rects: &BTreeMap<&str, [f32; 2]>,
    parked_reasons: &BTreeMap<&str, String>,
) -> Value {
    let effective_size = active_rects.get(w.id.as_str()).copied().unwrap_or(w.size);
    let parked_reason = parked_reasons.get(w.id.as_str()).cloned();
    let health = state.health_records.get(&w.id);
    json!({
        "id": w.id,
        "plugin": w.plugin,
        "output": w.output,
        "workspace": w.workspace,
        "z": w.z,
        "opacity": w.opacity,
        "requested_opacity": w.opacity,
        "effective_opacity": w.opacity,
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
}

pub(super) fn catalog_payload(state: &mut CoordinatorState) -> Value {
    ensure_catalog_loaded(state);
    let granted_rules: std::collections::BTreeSet<(&str, &str)> = state
        .grants
        .records()
        .filter(|r| r.decision == GrantDecision::Granted)
        .filter_map(|r| {
            state
                .instances
                .get(&r.placement_id)
                .map(|inst| (inst.plugin_id.as_str(), r.rule_id.as_str()))
        })
        .collect();
    let items: Vec<Value> = state
        .catalog
        .packages
        .values()
        .map(|pkg| {
            let missing_permissions = pkg
                .manifest
                .permissions
                .as_ref()
                .map_or_else(Vec::new, |perms| {
                    ungranted_permission_labels(&pkg.id, perms, &granted_rules)
                });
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

fn ungranted_permission_labels(
    plugin_id: &str,
    perms: &DesktopPermissions,
    granted: &std::collections::BTreeSet<(&str, &str)>,
) -> Vec<String> {
    let mut labels = Vec::new();
    let mut push = |prefix: &str, id: &str| {
        if !granted.contains(&(plugin_id, id)) {
            labels.push(format!("{prefix}:{id}"));
        }
    };
    perms.ipc.call.iter().for_each(|r| push("ipc.call", &r.id));
    perms
        .ipc
        .receive
        .iter()
        .for_each(|r| push("ipc.receive", &r.id));
    perms
        .process
        .run
        .iter()
        .for_each(|r| push("process.run", &r.id));
    perms
        .services
        .read
        .iter()
        .for_each(|s| push("service", s.as_str()));
    labels
}

pub(super) fn grants_payload(state: &CoordinatorState) -> Value {
    let mut rules: Vec<Value> = state
        .grants
        .records()
        .map(|rec| {
            let detail = lookup_rule_detail(state, &rec.placement_id, &rec.rule_id);
            json!({
                "placement_id": rec.placement_id,
                "rule_id": rec.rule_id,
                "decision": decision_label(rec.decision),
                "grant_revision": rec.grant_revision,
                "origin": format!("{:?}", rec.origin()),
                "detail": detail,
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
                    "detail": lookup_rule_detail(state, placement_id, rule_id),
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

fn lookup_rule_detail(state: &CoordinatorState, placement_id: &str, rule_id: &str) -> String {
    let plugin_id = state
        .instances
        .get(placement_id)
        .map(|inst| inst.plugin_id.as_str())
        .or_else(|| {
            state
                .editor
                .current_config()
                .widgets
                .iter()
                .find(|w| w.id == placement_id)
                .map(|w| w.plugin.as_str())
        });
    let Some(manifest) = plugin_id
        .and_then(|id| state.catalog.packages.get(id))
        .map(|pkg| &pkg.manifest)
    else {
        return String::new();
    };
    describe_manifest_rule(manifest, rule_id)
}

fn describe_manifest_rule(manifest: &ExtensionManifest, rule_id: &str) -> String {
    let Some(perms) = &manifest.permissions else {
        return String::new();
    };
    if let Some(r) = perms.ipc.call.iter().find(|r| r.id == rule_id) {
        return format!(
            "IPC call {}:{} ({:?}, min {} ms, timeout {} ms)",
            r.target, r.action, r.trigger, r.min_interval_ms, r.timeout_ms
        );
    }
    if let Some(r) = perms.ipc.receive.iter().find(|r| r.id == rule_id) {
        return format!("IPC receive {} from [{}]", r.action, r.callers.join(", "));
    }
    if let Some(r) = perms.process.run.iter().find(|r| r.id == rule_id) {
        let argv = if r.args.is_empty() {
            r.program.clone()
        } else {
            format!("{} {}", r.program, r.args.join(" "))
        };
        return format!(
            "Run `{argv}` ({:?}, min {} ms, max {} B)",
            r.trigger, r.min_interval_ms, r.max_output_bytes
        );
    }
    if perms.services.read.iter().any(|s| s == rule_id) {
        return format!("Read service snapshot `{rule_id}`");
    }
    String::new()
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
    let raw = require_non_empty_arg(args, 0, "pause_animations")?;
    let paused = parse_bool_arg(raw)?;
    mutate_live_config(state, |cfg| cfg.pause_animations = paused)?;
    Ok(json!({ "ok": true, "pause_animations": paused }))
}

pub(super) fn set_enabled_command(
    state: &mut CoordinatorState,
    args: &[String],
) -> Result<Value, String> {
    let placement_id = require_non_empty_arg(args, 0, "placement_id")?;
    let enabled = parse_bool_arg(require_non_empty_arg(args, 1, "enabled")?)?;
    let mut found = false;
    mutate_live_config(state, |cfg| {
        if let Some(w) = cfg.widgets.iter_mut().find(|w| w.id == placement_id) {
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
    let placement_id = require_non_empty_arg(args, 0, "placement_id")?;
    let mut removed = false;
    mutate_live_config(state, |cfg| {
        let before = cfg.widgets.len();
        cfg.widgets.retain(|w| w.id != placement_id);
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
    let placement_id = require_non_empty_arg(args, 0, "placement_id")?;
    let target_output = match args.get(1) {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err("output must not be empty".to_owned());
            }
            trimmed.to_owned()
        }
        None => state
            .editor
            .primary_output_identity()
            .unwrap_or("primary")
            .to_owned(),
    };
    let mut found = false;
    mutate_live_config(state, |cfg| {
        if let Some(w) = cfg.widgets.iter_mut().find(|w| w.id == placement_id) {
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
    let placement_id = require_non_empty_arg(args, 0, "placement_id")?;
    if !retry_placement(state, placement_id) {
        return Err(format!("unknown placement `{placement_id}`"));
    }
    Ok(json!({ "ok": true, "id": placement_id }))
}

pub(super) fn add_widget_command(
    state: &mut CoordinatorState,
    args: &[String],
) -> Result<Value, String> {
    let plugin_id = require_non_empty_arg(args, 0, "plugin_id")?;
    ensure_catalog_loaded(state);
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
    let new_id = unique_placement_id(state, plugin_id);
    let placement = DesktopWidgetPlacement {
        id: new_id.clone(),
        plugin: plugin_id.to_owned(),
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

fn unique_placement_id(state: &CoordinatorState, plugin_id: &str) -> String {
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
    new_id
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
