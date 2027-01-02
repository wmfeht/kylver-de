// SPDX-License-Identifier: MIT

use serde_json::{Value, json};

use crate::desktop_permissions::{
    GrantBinding, GrantDecision, GrantKey, InboundCallRequest, PEER_AUTH_CHANNEL_NAME,
    PlacementInteractionState,
};

use super::config::{DesktopWidgetsConfig, save_config_atomic};
use super::coordinator_lifecycle::{enter_focus, reconcile_output_surfaces};
use super::coordinator_types::{ControlCommand, CoordinatorState, DESKTOP_INBOUND_TARGET_PREFIX};
use super::export_import::{
    SanitizedWidgetExport, apply_import, preview_import, sanitize_for_export,
};
use super::placement_reducer::reduce_placement_editor;
use super::placement_resolve::resolve_layout;
use super::placement_types::{PlacementEditorAction, PlacementEditorEffect};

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
    let draft: DesktopWidgetsConfig =
        serde_json::from_str(raw).map_err(|err| format!("invalid draft config: {err}"))?;
    let prev = std::mem::take(&mut state.editor);
    let (mut next, _) = reduce_placement_editor(prev, PlacementEditorAction::EnterEditor);
    next.draft_config = draft;
    let (next, effects) = reduce_placement_editor(next, PlacementEditorAction::Done);
    state.editor = next;
    let mut saved = false;
    for effect in effects {
        if let PlacementEditorEffect::SaveConfig(cfg) = effect {
            let Some(path) = state.paths.config_path.clone() else {
                let prev = std::mem::take(&mut state.editor);
                let (next, _) = reduce_placement_editor(
                    prev,
                    PlacementEditorAction::SaveFailed {
                        error: "no config path configured".to_owned(),
                    },
                );
                state.editor = next;
                return Err("no config path configured".to_owned());
            };
            match save_config_atomic(&path, &cfg) {
                Ok(digest) => {
                    let prev = std::mem::take(&mut state.editor);
                    let (next, _) = reduce_placement_editor(
                        prev,
                        PlacementEditorAction::SaveSucceeded {
                            saved_digest: digest,
                        },
                    );
                    state.editor = next;
                    saved = true;
                }
                Err(err) => {
                    let msg = err.to_string();
                    let prev = std::mem::take(&mut state.editor);
                    let (next, _) = reduce_placement_editor(
                        prev,
                        PlacementEditorAction::SaveFailed { error: msg.clone() },
                    );
                    state.editor = next;
                    return Err(msg);
                }
            }
        }
    }
    if saved {
        reconcile_output_surfaces(state);
        Ok(json!({ "ok": true, "saved": true }))
    } else {
        Err(state
            .editor
            .last_error
            .clone()
            .unwrap_or_else(|| "draft validation failed".to_owned()))
    }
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
    let inst = state
        .instances
        .get(placement_id)
        .ok_or_else(|| format!("unknown active placement `{placement_id}`"))?;
    let binding = GrantBinding {
        origin: inst.source,
        package_digest: inst.package_digest.clone(),
        normalized_rule_fingerprint: rule_id.clone(),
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
    if decision != GrantDecision::Granted {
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
    let prev = std::mem::take(&mut state.editor);
    let (next, _) = reduce_placement_editor(prev, PlacementEditorAction::AddWidget(imported));
    state.editor = next;
    Ok(json!({ "ok": true, "preview": false, "id": export.id }))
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
        peer_authenticated: true,
        args: cmd.args.to_vec(),
        payload_bytes,
        now_ms: cmd.now_ms,
    };
    match state.inbound.submit(&req) {
        crate::desktop_permissions::InboundAck::Accepted => Ok(json!({ "accepted": true })),
        crate::desktop_permissions::InboundAck::Denied { reason } => Err(reason.to_string()),
    }
}
