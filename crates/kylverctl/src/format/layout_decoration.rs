// SPDX-License-Identifier: MIT

//! Active layout and decoration IDs, including legacy response shapes.

use serde_json::Value;

use super::table::render_choices;
use super::{fallback_text, list_value};

pub(super) fn format_layout_list(message: Option<&str>, data: Option<&Value>) -> String {
    const EMPTY: &str = "No layouts registered.";
    // Layouts require an all-string list; malformed entries invalidate the response.
    let Some(layouts) = list_value(data, "layouts")
        .or_else(|| data?.get("available_layouts"))
        .and_then(|value| serde_json::from_value::<Vec<String>>(value.clone()).ok())
    else {
        return fallback_text(message, data, EMPTY);
    };
    let active = data
        .and_then(|v| v.get("active").or_else(|| v.get("active_layout")))
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty());
    render_choices("LAYOUT", layouts, active, EMPTY)
}

pub(super) fn format_decoration_list(message: Option<&str>, data: Option<&Value>) -> String {
    const EMPTY: &str = "No decorations registered.";
    let Some(entries) = list_value(data, "decorations").and_then(Value::as_array) else {
        return fallback_text(message, data, EMPTY);
    };
    let ids = entries
        .iter()
        .filter_map(|v| v.as_str().or_else(|| v.get("id")?.as_str()))
        .map(str::to_owned)
        .collect();
    let active = data
        .and_then(|v| v.get("active").or_else(|| v.get("active_decoration")))
        .and_then(Value::as_str);
    render_choices("DECORATION", ids, active, EMPTY)
}

pub(super) fn format_layout_get(message: Option<&str>, data: Option<&Value>) -> String {
    active_id(message, data, ["active_layout", "layout", "id"])
}

pub(super) fn format_decoration_get(message: Option<&str>, data: Option<&Value>) -> String {
    active_id(message, data, ["active_decoration", "decoration", "id"])
}

fn active_id(message: Option<&str>, data: Option<&Value>, keys: [&str; 3]) -> String {
    let id = data.and_then(|value| {
        trimmed_id(value).or_else(|| keys.into_iter().find_map(|key| trimmed_id(value.get(key)?)))
    });
    id.map_or_else(|| fallback_text(message, data, "unknown"), str::to_owned)
}

fn trimmed_id(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}
