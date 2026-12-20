// SPDX-License-Identifier: MIT

//! Wallpaper list and active wallpaper.

use serde_json::Value;

use super::{fallback_text, table::format_table};

pub(super) fn format_wallpaper_list(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(entries) = data
        .and_then(|v| v.get("wallpapers"))
        .and_then(Value::as_array)
    else {
        return fallback_text(message, data, "No wallpapers found.");
    };

    if entries.is_empty() {
        return "No wallpapers found.".to_owned();
    }

    let rows: Vec<Vec<String>> = entries
        .iter()
        .filter_map(|v| {
            let obj = v.as_object()?;
            let label = obj.get("label").and_then(Value::as_str).unwrap_or("-");
            let path = obj.get("path").and_then(Value::as_str).unwrap_or("-");
            let active = obj
                .get("is_active")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let state = if active { "active" } else { "-" };
            Some(vec![label.to_owned(), state.to_owned(), path.to_owned()])
        })
        .collect();
    if rows.is_empty() {
        return "No wallpapers found.".to_owned();
    }
    format_table(&["WALLPAPER", "STATE", "PATH"], &rows)
}

pub(super) fn format_wallpaper_get(message: Option<&str>, data: Option<&Value>) -> String {
    if let Some(obj) = data.and_then(Value::as_object) {
        let path = obj
            .get("wallpaper")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty());
        let fit = obj.get("fit").and_then(Value::as_str).unwrap_or("cover");
        let theme = obj
            .get("theme")
            .and_then(Value::as_str)
            .unwrap_or("default");
        return match path {
            Some(p) => format!("Wallpaper: {p} (fit: {fit}, theme: {theme})"),
            None => format!("Wallpaper: none (solid theme backdrop, theme: {theme})"),
        };
    }
    fallback_text(message, data, "none")
}
