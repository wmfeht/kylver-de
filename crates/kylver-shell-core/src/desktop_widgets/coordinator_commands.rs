// SPDX-License-Identifier: MIT

use kylver_luau::desktop::{DesktopValue, QueuedEvent};
use serde_json::{Value, json};

use crate::desktop_permissions::{
    GrantBinding, GrantDecision, GrantKey, InboundAck, InboundCallRequest, PEER_AUTH_CHANNEL_NAME,
    PlacementInteractionState,
};

use super::config::{DesktopWidgetsConfig, ExternalChangeStatus, load_config, save_config_atomic};
use super::config_merge::check_external_change;
use super::coordinator_lifecycle::{
    enter_focus, reconcile_output_surfaces, register_granted_inbound_rules,
};
use super::coordinator_types::{ControlCommand, CoordinatorState, DESKTOP_INBOUND_TARGET_PREFIX};
use super::export_import::{
    SanitizedWidgetExport, apply_import, preview_import, sanitize_for_export,
};
use super::placement_reducer::reduce_placement_editor;
use super::placement_resolve::resolve_layout;
use super::placement_types::{
    ExternalConflictPrompt, PlacementEditorAction, PlacementEditorEffect,
};

pub(crate) fn handle_control_command(
    state: &mut CoordinatorState,
    cmd: ControlCommand<'_>,
) -> Result<Value, String> {
    if let Some(placement_id) = cmd.target.strip_prefix(DESKTOP_INBOUND_TARGET_PREFIX) {
        return handle_inbound_ipc(state, placement_id, cmd);
    }
    match cmd.action {
        "list" => Ok(list_payload(state)),
        "catalog" => Ok(catalog_payload(state)),
        "grants" => Ok(grants_payload(state)),
        "health" => Ok(health_payload(state)),
        "open-editor" => open_editor(state),
        "focus" => focus_command(state, cmd.args),
        "submit-draft" => submit_draft_command(state, cmd.args),
        "grant" => set_grant_decision(state, cmd.args, GrantDecision::Granted),
        "deny" => set_grant_decision(state, cmd.args, GrantDecision::Denied),
        "revoke" => revoke_command(state, cmd.args),
        "export" => export_command(state, cmd.args),
        "import" => import_command(state, cmd.args),
        other => Err(format!("unknown desktop widget command `{other}`")),
    }
}

fn list_payload(state: &CoordinatorState) -> Value {
    let layout = resolve_layout(
        state.editor.current_config(),
        &state.editor.outputs,
        state.editor.per_output_cap,
        state.editor.session_cap,
    );
    let widgets: Vec<Value> = state
        .editor
        .current_config()
        .widgets
        .iter()
        .map(|w| {
            json!({
                "id": w.id,
                "plugin": w.plugin,
                "output": w.output,
                "workspace": w.workspace,
                "z": w.z,
                "opacity": w.opacity,
                "interactive": w.interactive,
                "enabled": w.enabled,
                "private": w.private,
            })
        })
        .collect();
    let parked: Vec<Value> = layout
        .parked
        .iter()
        .map(|p| json!({ "id": p.id, "reason": format!("{:?}", p.reason) }))
        .collect();
    json!({
        "enabled": state.editor.current_config().enabled && !state.disabled_by_flag,
        "plane_mode": state.plane_mode.as_str(),
        "editing": state.editor.editing,
        "widgets": widgets,
        "parked": parked,
    })
}

fn catalog_payload(state: &CoordinatorState) -> Value {
    let items: Vec<Value> = state
        .catalog
        .packages
        .values()
        .map(|pkg| {
            json!({
                "id": pkg.id,
                "name": pkg.manifest.name,
                "version": pkg.manifest.version,
                "description": pkg.manifest.description,
                "source": format!("{:?}", pkg.source),
                "overrides_bundled": pkg.overrides_bundled,
                "package_digest": pkg.package_digest,
            })
        })
        .collect();
    json!({ "packages": items })
}

fn grants_payload(state: &CoordinatorState) -> Value {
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
    json!({ "count": state.grants.len(), "audit": entries })
}

fn health_payload(state: &CoordinatorState) -> Value {
    let records: Vec<Value> = state
        .health_records
        .iter()
        .map(|(id, rec)| {
            json!({
                "id": id,
                "status": rec.status.as_str(),
                "fault_count": rec.fault_timestamps_ms.len(),
                "last_error": rec.last_error,
            })
        })
        .collect();
    json!({ "widgets": records })
}

fn open_editor(state: &mut CoordinatorState) -> Result<Value, String> {
    let prev = std::mem::take(&mut state.editor);
    let (next, _) = reduce_placement_editor(prev, PlacementEditorAction::EnterEditor);
    state.editor = next;
    Ok(json!({ "editing": state.editor.editing }))
}

fn focus_command(state: &mut CoordinatorState, args: &[String]) -> Result<Value, String> {
    let output = args
        .first()
        .map(String::as_str)
        .or_else(|| state.editor.primary_output_identity())
        .ok_or_else(|| "no active output available for desktop widget focus".to_owned())?
        .to_owned();
    let focused = enter_focus(state, &output, None);
    Ok(json!({ "output": output, "focused_widget_id": focused }))
}

fn submit_draft_command(state: &mut CoordinatorState, args: &[String]) -> Result<Value, String> {
    let raw = args
        .first()
        .ok_or_else(|| "submit-draft requires JSON DesktopWidgetsConfig argument".to_owned())?;
    let keep_draft = args
        .get(1)
        .is_some_and(|s| matches!(s.as_str(), "keep_draft" | "keep-draft"));
    let draft: DesktopWidgetsConfig =
        serde_json::from_str(raw).map_err(|err| format!("invalid draft config: {err}"))?;
    let prev = std::mem::take(&mut state.editor);
    let (mut next, _) = reduce_placement_editor(prev, PlacementEditorAction::EnterEditor);
    next.draft_config = draft;
    let (next, effects) = reduce_placement_editor(next, PlacementEditorAction::Done);
    state.editor = next;
    let Some(cfg) = effects.into_iter().find_map(|e| match e {
        PlacementEditorEffect::SaveConfig(c) => Some(c),
        _ => None,
    }) else {
        return Err(state
            .editor
            .last_error
            .clone()
            .unwrap_or_else(|| "draft validation failed".to_owned()));
    };
    persist_draft_checked(state, cfg, keep_draft)
}

fn check_external_before_save(
    state: &mut CoordinatorState,
    path: &std::path::Path,
    cfg: &DesktopWidgetsConfig,
) -> Result<(), String> {
    match check_external_change(
        path,
        &state.editor.last_base_digest,
        &state.editor.live_config,
        cfg,
    ) {
        Ok(ExternalChangeStatus::Unchanged) => Ok(()),
        Ok(ExternalChangeStatus::Modified {
            disk_digest,
            conflicting_ids,
        }) => {
            if let Ok(disk) = load_config(path) {
                state.editor.conflict_prompt = Some(ExternalConflictPrompt {
                    disk_digest,
                    conflicting_ids: conflicting_ids.clone(),
                    external_config: disk.config,
                });
            }
            Err(format!(
                "external config conflict on widgets: {}",
                conflicting_ids.join(", ")
            ))
        }
        Ok(ExternalChangeStatus::Removed) => {
            state.editor.conflict_prompt = Some(ExternalConflictPrompt {
                disk_digest: String::new(),
                conflicting_ids: Vec::new(),
                external_config: DesktopWidgetsConfig::default(),
            });
            Err("external config file was removed on disk".to_owned())
        }
        Err(err) => {
            let msg = format!("failed to inspect config on disk: {err}");
            record_save_failure(state, &msg);
            Err(msg)
        }
    }
}

fn persist_draft_checked(
    state: &mut CoordinatorState,
    cfg: DesktopWidgetsConfig,
    keep_draft: bool,
) -> Result<Value, String> {
    let Some(path) = state.paths.config_path.clone() else {
        record_save_failure(state, "no config path configured");
        return Err("no config path configured".to_owned());
    };
    if !keep_draft {
        check_external_before_save(state, &path, &cfg)?;
    }
    match save_config_atomic(&path, &cfg) {
        Ok(digest) => finish_draft_save(state, digest),
        Err(err) => {
            let msg = err.to_string();
            record_save_failure(state, &msg);
            Err(msg)
        }
    }
}

fn record_save_failure(state: &mut CoordinatorState, error: &str) {
    let prev = std::mem::take(&mut state.editor);
    let (next, _) = reduce_placement_editor(
        prev,
        PlacementEditorAction::SaveFailed {
            error: error.to_owned(),
        },
    );
    state.editor = next;
}

fn finish_draft_save(state: &mut CoordinatorState, saved_digest: String) -> Result<Value, String> {
    let prev = std::mem::take(&mut state.editor);
    let (next, effects) =
        reduce_placement_editor(prev, PlacementEditorAction::SaveSucceeded { saved_digest });
    state.editor = next;
    for effect in effects {
        if let PlacementEditorEffect::RemoveGrantsForPlacement { placement_id } = effect {
            state.policy.disable_placement(&placement_id);
            state.inbound.unregister_placement(&placement_id);
            state.grants.remove_placement(&placement_id);
        }
    }
    reconcile_output_surfaces(state);
    Ok(json!({ "ok": true, "saved": true }))
}

fn set_grant_decision(
    state: &mut CoordinatorState,
    args: &[String],
    decision: GrantDecision,
) -> Result<Value, String> {
    let placement_id = args
        .first()
        .ok_or_else(|| "missing placement_id argument".to_owned())?;
    let rule_id = args
        .get(1)
        .ok_or_else(|| "missing rule_id argument".to_owned())?;
    let (origin, package_digest, rule_fingerprint) = {
        let inst = state
            .instances
            .get(placement_id)
            .ok_or_else(|| format!("unknown active placement `{placement_id}`"))?;
        let fp = inst
            .rule_fingerprints
            .get(rule_id)
            .ok_or_else(|| format!("unknown rule `{rule_id}` on placement `{placement_id}`"))?;
        (inst.source, inst.package_digest.clone(), fp.clone())
    };
    let binding = GrantBinding {
        origin,
        package_digest,
        normalized_rule_fingerprint: rule_fingerprint,
    };
    let rev = state
        .grants
        .set_decision(
            GrantKey {
                placement_id,
                rule_id,
            },
            binding,
            decision,
        )
        .map_err(|err| err.to_string())?;
    if decision == GrantDecision::Granted {
        register_granted_inbound_rules(state, placement_id);
    } else {
        state.policy.revoke_rule(placement_id, rule_id);
        state.inbound.unregister_rule(placement_id, rule_id);
    }
    Ok(json!({ "ok": true, "grant_revision": rev }))
}

fn revoke_command(state: &mut CoordinatorState, args: &[String]) -> Result<Value, String> {
    let placement_id = args
        .first()
        .ok_or_else(|| "revoke requires placement_id argument".to_owned())?;
    let rev = match args.get(1) {
        Some(rule_id) => {
            state.policy.revoke_rule(placement_id, rule_id);
            state.inbound.unregister_rule(placement_id, rule_id);
            state.grants.revoke_rule(placement_id, rule_id)
        }
        None => {
            state.policy.disable_placement(placement_id);
            state.inbound.unregister_placement(placement_id);
            state.grants.revoke_placement(placement_id)
        }
    };
    Ok(json!({ "ok": true, "grant_revision": rev }))
}

fn export_command(state: &CoordinatorState, args: &[String]) -> Result<Value, String> {
    let placement_id = args
        .first()
        .ok_or_else(|| "export requires placement_id argument".to_owned())?;
    let placement = state
        .editor
        .current_config()
        .widgets
        .iter()
        .find(|w| w.id == *placement_id)
        .ok_or_else(|| format!("unknown placement `{placement_id}`"))?;
    let sanitized = sanitize_for_export(placement);
    serde_json::to_value(&sanitized).map_err(|err| err.to_string())
}

fn import_command(state: &mut CoordinatorState, args: &[String]) -> Result<Value, String> {
    let raw = args
        .first()
        .ok_or_else(|| "import requires JSON export payload".to_owned())?;
    let confirm = args
        .get(1)
        .is_some_and(|s| matches!(s.as_str(), "confirm" | "true"));
    let export: SanitizedWidgetExport =
        serde_json::from_str(raw).map_err(|err| format!("invalid import payload: {err}"))?;
    let existing = state.editor.existing_ids();
    let preview = preview_import(&export, &existing).map_err(|err| err.to_string())?;
    if !confirm {
        return Ok(json!({
            "preview": true,
            "id": preview.export.id,
            "replaces_existing_id": preview.replaces_existing_id,
            "stripped_fields": preview.stripped_fields,
        }));
    }
    let output = state
        .editor
        .primary_output_identity()
        .unwrap_or("primary")
        .to_owned();
    let imported =
        apply_import(&export, &output, &existing, confirm).map_err(|err| err.to_string())?;
    let action = if preview.replaces_existing_id {
        PlacementEditorAction::ReplaceWidget(imported)
    } else {
        PlacementEditorAction::AddWidget(imported)
    };
    let prev = std::mem::take(&mut state.editor);
    let (next, _) = reduce_placement_editor(prev, action);
    state.editor = next;
    if let Some(err) = state.editor.last_error.clone() {
        return Err(err);
    }
    Ok(json!({
        "ok": true,
        "preview": false,
        "id": export.id,
        "replaced": preview.replaces_existing_id,
    }))
}

fn handle_inbound_ipc(
    state: &mut CoordinatorState,
    placement_id: &str,
    cmd: ControlCommand<'_>,
) -> Result<Value, String> {
    let interaction = if state.locked {
        PlacementInteractionState::Locked
    } else if state.editor.editing {
        PlacementInteractionState::Editing
    } else if !state.instances.contains_key(placement_id) {
        PlacementInteractionState::Parked
    } else {
        PlacementInteractionState::Active
    };
    state.inbound.set_placement_state(placement_id, interaction);
    let endpoint = format!("{DESKTOP_INBOUND_TARGET_PREFIX}{placement_id}");
    let payload_bytes = cmd.args.iter().map(String::len).sum();
    let req = InboundCallRequest {
        endpoint,
        action: cmd.action.to_owned(),
        caller_channel: PEER_AUTH_CHANNEL_NAME.to_owned(),
        peer_authenticated: cmd.peer_authenticated,
        args: cmd.args.to_vec(),
        payload_bytes,
        now_ms: cmd.now_ms,
    };
    match state.inbound.submit(&req) {
        InboundAck::Accepted => {
            let rule = state
                .inbound
                .rule_id_for_action(placement_id, cmd.action)
                .ok_or_else(|| "inbound rule vanished after acceptance".to_owned())?
                .to_owned();
            let args = cmd
                .args
                .iter()
                .map(|a| DesktopValue::String(a.clone()))
                .collect();
            let inst = state
                .instances
                .get_mut(placement_id)
                .ok_or_else(|| "target placement missing".to_owned())?;
            inst.instance
                .enqueue(QueuedEvent::IpcReceive { rule, args })?;
            Ok(json!({ "accepted": true }))
        }
        InboundAck::Denied { reason } => Err(reason.to_string()),
    }
}
