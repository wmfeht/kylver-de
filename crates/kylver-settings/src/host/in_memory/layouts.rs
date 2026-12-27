// SPDX-License-Identifier: MIT

use kylver_luau::{DefaultValue, WorkspaceLayoutConfig};
use serde_json::Value;

use crate::host::{HostResult, InMemorySettingsHost, LayoutPluginSummary};

pub(in crate::host) fn list_layouts(host: &InMemorySettingsHost) -> Vec<LayoutPluginSummary> {
    host.lock().layouts.clone()
}

pub(in crate::host) fn reload_layouts(host: &InMemorySettingsHost) -> HostResult {
    let mut g = host.lock();
    g.layout_reloads = g.layout_reloads.saturating_add(1);
    Ok(())
}

pub(in crate::host) fn set_layout_enabled(
    host: &InMemorySettingsHost,
    id: &str,
    enabled: bool,
) -> HostResult {
    let mut g = host.lock();
    let Some(layout) = g.layouts.iter_mut().find(|l| l.id == id) else {
        return Err(format!("Layout plugin `{id}` not found"));
    };
    layout.enabled = enabled;
    g.workspace_layouts.set_enabled(id, enabled);
    Ok(())
}

pub(in crate::host) fn workspace_layouts(host: &InMemorySettingsHost) -> WorkspaceLayoutConfig {
    host.lock().workspace_layouts.clone()
}

pub(in crate::host) fn set_workspace_layout_assignment(
    host: &InMemorySettingsHost,
    workspace: u32,
    layout_id: Option<&str>,
) -> HostResult {
    if !(1..=10).contains(&workspace) {
        return Err(format!(
            "Workspace index {workspace} out of range (expected 1..=10)"
        ));
    }
    let mut g = host.lock();
    match layout_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => {
            g.workspace_layouts
                .workspaces
                .insert(workspace, id.to_owned());
        }
        None => {
            g.workspace_layouts.workspaces.remove(&workspace);
        }
    }
    Ok(())
}

pub(in crate::host) fn update_layout_default(
    host: &InMemorySettingsHost,
    id: &str,
    key: &str,
    value: Value,
) -> HostResult {
    let default_val = match value {
        Value::Bool(b) => DefaultValue::Bool(b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                DefaultValue::Int(i)
            } else if let Some(f) = n.as_f64() {
                DefaultValue::Float(f)
            } else {
                return Err(format!("Unsupported numeric default `{n}`"));
            }
        }
        Value::String(s) => DefaultValue::String(s),
        other => {
            return Err(format!(
                "Layout defaults only support bool, number, or string values (got {other})"
            ));
        }
    };
    let mut g = host.lock();
    let Some(layout) = g.layouts.iter_mut().find(|l| l.id == id) else {
        return Err(format!("Layout plugin `{id}` not found"));
    };
    layout.defaults.insert(key.to_owned(), default_val);
    layout.is_override = layout.is_bundled;
    g.layout_reloads = g.layout_reloads.saturating_add(1);
    Ok(())
}
