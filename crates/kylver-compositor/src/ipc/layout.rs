// SPDX-License-Identifier: MIT

//! Workspace layout selection and conversion to plugin values.

use std::collections::BTreeMap;

use kylver_core::{Action, LayoutValue};
use kylver_protocol::ipc::ControlResponse;
use serde_json::json;

use crate::state::KylverState;

pub(super) fn switch_workspace(state: &mut KylverState, id: u32) -> ControlResponse {
    let target = id.max(1);
    state.dispatch(Action::SwitchWorkspace(target));
    ControlResponse::ok(format!("Switched to workspace {target}"))
}

pub(super) fn list(state: &KylverState) -> ControlResponse {
    let layouts = state.core.available_layouts().to_vec();
    let active = state.core.active_layout_id().to_owned();
    ControlResponse::ok_data(
        "layouts",
        json!({
            "layouts": layouts,
            "active": active,
        }),
    )
}

pub(super) fn active(state: &KylverState) -> ControlResponse {
    let active = state.core.active_layout_id().to_owned();
    ControlResponse::ok_data(active.clone(), json!({ "active_layout": active }))
}

pub(super) fn set(state: &mut KylverState, id: &str) -> ControlResponse {
    match state.set_layout(id) {
        Ok(resolved) => ControlResponse::ok_data(
            format!("Layout set to {resolved}"),
            json!({ "active_layout": resolved }),
        ),
        Err(err) => ControlResponse::err(err),
    }
}

pub(super) fn cycle(state: &mut KylverState) -> ControlResponse {
    state.dispatch(Action::CycleWorkspaceLayout);
    let active = state.core.active_layout_id().to_owned();
    ControlResponse::ok_data(
        format!("Active layout: {active}"),
        json!({ "active_layout": active }),
    )
}

pub(super) fn command(
    state: &mut KylverState,
    command: &str,
    args: BTreeMap<String, serde_json::Value>,
) -> ControlResponse {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return ControlResponse::err("layout command name must not be empty");
    }
    let cmd_name = trimmed.to_owned();
    let layout_args: BTreeMap<String, LayoutValue> = args
        .into_iter()
        .map(|(k, v)| (k, json_to_layout_value(v, 0)))
        .collect();
    state.dispatch(Action::LayoutCommand {
        command: cmd_name.clone(),
        args: layout_args,
    });
    let active_layout = state.core.active_layout_id().to_owned();
    ControlResponse::ok_data(
        format!("Dispatched layout command {cmd_name}"),
        json!({
            "command": cmd_name,
            "active_layout": active_layout,
            "active_workspace": state.core.active_workspace(),
            "focused_window_id": state.core.focused_window().map(|id| id.0),
        }),
    )
}

/// Maximum nesting depth when converting JSON IPC arguments into [`LayoutValue`].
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
