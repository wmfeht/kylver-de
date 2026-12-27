// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_core::{Action, LayoutValue, OutputId, WorkspaceKey};
use kylver_protocol::ipc::ControlResponse;
use serde_json::json;

use crate::state::KylverState;

fn resolve_target_output(
    state: &KylverState,
    output_name: Option<&str>,
) -> Result<Option<OutputId>, String> {
    let Some(name) = output_name.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    state
        .outputs
        .output_by_name(name)
        .filter(|o| o.is_independent())
        .map(|o| Some(o.id))
        .ok_or_else(|| format!("unknown or non-independent output `{name}`"))
}

pub(super) fn switch_workspace(
    state: &mut KylverState,
    id: u32,
    output_name: Option<&str>,
) -> ControlResponse {
    if id > WorkspaceKey::MAX_INDEX {
        return ControlResponse::err(format!(
            "workspace index {id} out of range (expected 1..={})",
            WorkspaceKey::MAX_INDEX
        ));
    }
    let target = id.max(1);
    let output = match resolve_target_output(state, output_name) {
        Ok(out) => out,
        Err(err) => return ControlResponse::err(err),
    };
    if let Some(output_id) = output {
        state.dispatch(Action::SwitchWorkspaceOnOutput {
            output: output_id,
            workspace: target,
        });
    } else {
        state.dispatch(Action::SwitchWorkspace(target));
    }
    ControlResponse::ok(format!("Switched to workspace {target}"))
}

fn layout_entries(state: &KylverState) -> Vec<serde_json::Value> {
    let user_root = state
        .workspace_layouts_path
        .as_deref()
        .and_then(std::path::Path::parent)
        .map(|d| d.join("layouts"))
        .map(|p| std::fs::canonicalize(&p).unwrap_or(p));
    state
        .core
        .available_layouts()
        .iter()
        .map(|id| {
            let manifest = state.layout_registry.manifest_for(id);
            let dir = state.layout_registry.dir_for(id);
            let is_user_dir = dir
                .zip(user_root.as_deref())
                .is_some_and(|(plugin_dir, root)| {
                    let canon_dir =
                        std::fs::canonicalize(plugin_dir).unwrap_or_else(|_| plugin_dir.to_owned());
                    canon_dir.starts_with(root)
                });
            json!({
                "id": id,
                "name": manifest.map_or_else(|| id.clone(), |m| m.name.clone()),
                "version": manifest.map_or("", |m| m.version.as_str()),
                "description": manifest.map_or("", |m| m.description.as_str()),
                "icon": manifest.and_then(|m| m.icon.as_deref()),
                "focus_policy": state.layout_registry.focus_policy_for(id),
                "entry": manifest.map_or("layout.luau", |m| m.entry.as_str()),
                "dir": dir,
                "is_user_dir": is_user_dir,
                "enabled": !state.core.is_layout_disabled(id),
                "defaults": manifest.map(|m| &m.defaults),
                "settings_schema": manifest.map(|m| &m.settings_schema),
            })
        })
        .collect()
}

fn layout_list_response(state: &KylverState, message: String) -> ControlResponse {
    let layouts = state.core.enabled_layouts();
    let disabled: Vec<String> = state.core.disabled_layouts().iter().cloned().collect();
    let active = state.core.active_layout_id().to_owned();
    let entries = layout_entries(state);
    ControlResponse::ok_data(
        message,
        json!({
            "layouts": layouts,
            "disabled": disabled,
            "active": active,
            "entries": entries,
        }),
    )
}

pub(super) fn list(state: &KylverState) -> ControlResponse {
    layout_list_response(state, "layouts".to_owned())
}

pub(super) fn reload(state: &mut KylverState) -> ControlResponse {
    state.reload_layouts();
    let active = state.core.active_layout_id().to_owned();
    layout_list_response(state, format!("Layouts reloaded ({active})"))
}

pub(super) fn active(state: &KylverState, output_name: Option<&str>) -> ControlResponse {
    let output = match resolve_target_output(state, output_name) {
        Ok(out) => out,
        Err(err) => return ControlResponse::err(err),
    };
    let active = output
        .map_or_else(
            || state.core.active_layout_id(),
            |id| state.core.active_layout_id_on(id),
        )
        .to_owned();
    ControlResponse::ok_data(active.clone(), json!({ "active_layout": active }))
}

pub(super) fn set(state: &mut KylverState, id: &str, output_name: Option<&str>) -> ControlResponse {
    let output = match resolve_target_output(state, output_name) {
        Ok(out) => out,
        Err(err) => return ControlResponse::err(err),
    };
    let result = if let Some(output_id) = output {
        state.set_layout_on_output(output_id, id)
    } else {
        state.set_layout(id)
    };
    match result {
        Ok(resolved) => ControlResponse::ok_data(
            format!("Layout set to {resolved}"),
            json!({ "active_layout": resolved }),
        ),
        Err(err) => ControlResponse::err(err),
    }
}

pub(super) fn cycle(state: &mut KylverState, output_name: Option<&str>) -> ControlResponse {
    let output = match resolve_target_output(state, output_name) {
        Ok(out) => out,
        Err(err) => return ControlResponse::err(err),
    };
    let target_output = output.unwrap_or_else(|| state.core.focused_output());
    state.dispatch(Action::CycleWorkspaceLayoutOnOutput {
        output: target_output,
    });
    let active = state.core.active_layout_id_on(target_output).to_owned();
    ControlResponse::ok_data(
        format!("Active layout: {active}"),
        json!({ "active_layout": active }),
    )
}

pub(crate) fn command(
    state: &mut KylverState,
    command: &str,
    args: BTreeMap<String, serde_json::Value>,
    output_name: Option<&str>,
) -> ControlResponse {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return ControlResponse::err("layout command name must not be empty");
    }
    let output = match resolve_target_output(state, output_name) {
        Ok(out) => out,
        Err(err) => return ControlResponse::err(err),
    };
    let target_output = output.unwrap_or_else(|| state.core.focused_output());
    let cmd_name = trimmed.to_owned();
    let layout_args: BTreeMap<String, LayoutValue> = args
        .into_iter()
        .map(|(k, v)| (k, json_to_layout_value(v, 0)))
        .collect();
    if let Some(output_id) = output {
        state.dispatch(Action::LayoutCommandOnOutput {
            output: output_id,
            command: cmd_name.clone(),
            args: layout_args,
        });
    } else {
        state.dispatch(Action::LayoutCommand {
            command: cmd_name.clone(),
            args: layout_args,
        });
    }
    let active_layout = state.core.active_layout_id_on(target_output).to_owned();
    ControlResponse::ok_data(
        format!("Dispatched layout command {cmd_name}"),
        json!({
            "command": cmd_name,
            "active_layout": active_layout,
            "active_workspace": state.core.active_workspace_on(target_output),
            "focused_window_id": state.core.focused_window().map(|id| id.0),
        }),
    )
}

pub(super) const MAX_JSON_LAYOUT_VALUE_DEPTH: usize = 16;

pub(super) fn json_to_layout_value(value: serde_json::Value, depth: usize) -> LayoutValue {
    if depth >= MAX_JSON_LAYOUT_VALUE_DEPTH {
        return LayoutValue::Null;
    }
    match value {
        serde_json::Value::Null => LayoutValue::Null,
        serde_json::Value::Bool(b) => LayoutValue::Bool(b),
        serde_json::Value::Number(n) => number(n),
        serde_json::Value::String(s) => LayoutValue::String(s),
        serde_json::Value::Array(items) => LayoutValue::List(
            items
                .into_iter()
                .map(|item| json_to_layout_value(item, depth + 1))
                .collect(),
        ),
        serde_json::Value::Object(map) => LayoutValue::Map(
            map.into_iter()
                .map(|(k, v)| (k, json_to_layout_value(v, depth + 1)))
                .collect(),
        ),
    }
}

fn number(n: serde_json::Number) -> LayoutValue {
    if let Some(i) = n.as_i64() {
        LayoutValue::Int(i)
    } else if let Some(u) = n.as_u64() {
        if let Ok(i) = i64::try_from(u) {
            LayoutValue::Int(i)
        } else {
            LayoutValue::Float(u as f64)
        }
    } else if let Some(f) = n.as_f64() {
        LayoutValue::Float(f)
    } else {
        LayoutValue::Null
    }
}
