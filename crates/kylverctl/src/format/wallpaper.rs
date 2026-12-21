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
    let Some(obj) = data.and_then(Value::as_object) else {
        return fallback_text(message, data, "none");
    };
    let path = obj
        .get("wallpaper")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty());
    let fit = obj.get("fit").and_then(Value::as_str).unwrap_or("cover");
    let theme = obj
        .get("theme")
        .and_then(Value::as_str)
        .unwrap_or("default");
    let mode = obj.get("mode").and_then(Value::as_str).unwrap_or("same");

    let mut lines = Vec::new();
    match path {
        Some(p) => lines.push(format!(
            "Wallpaper: {p} (fit: {fit}, mode: {mode}, theme: {theme})"
        )),
        None => lines.push(format!(
            "Wallpaper: none (solid theme backdrop, mode: {mode}, theme: {theme})"
        )),
    }

    if let Some(span) = obj.get("span").and_then(Value::as_object)
        && let Some(span_path) = span
            .get("path")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
    {
        let span_fit = span.get("fit").and_then(Value::as_str).unwrap_or("cover");
        lines.push(format!("Span: {span_path} (fit: {span_fit})"));
    }

    if let Some(outputs) = obj.get("outputs").and_then(Value::as_array)
        && !outputs.is_empty()
    {
        let rows: Vec<Vec<String>> = outputs
            .iter()
            .filter_map(|v| {
                let o = v.as_object()?;
                let name = o.get("name").and_then(Value::as_str).unwrap_or("-");
                let source = o.get("source").and_then(Value::as_str).unwrap_or("-");
                let out_fit = o.get("fit").and_then(Value::as_str).unwrap_or("cover");
                let out_path = o
                    .get("path")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("(none)");
                let crop = format_crop(o.get("crop"));
                Some(vec![
                    name.to_owned(),
                    source.to_owned(),
                    out_fit.to_owned(),
                    crop,
                    out_path.to_owned(),
                ])
            })
            .collect();
        if !rows.is_empty() {
            lines.push(format_table(
                &["OUTPUT", "SOURCE", "FIT", "CROP", "PATH"],
                &rows,
            ));
        }
    }

    lines.join("\n")
}

fn format_crop(crop: Option<&Value>) -> String {
    let Some(obj) = crop.and_then(Value::as_object) else {
        return "-".to_owned();
    };
    let get = |k| obj.get(k).and_then(Value::as_f64);
    let (Some(x), Some(y), Some(w), Some(h)) = (get("x"), get("y"), get("width"), get("height"))
    else {
        return "-".to_owned();
    };
    format!("{x:.2},{y:.2} {w:.2}x{h:.2}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn format_wallpaper_get_displays_mode_span_and_output_table() {
        let data = json!({
            "wallpaper": "/wp/default.png",
            "fit": "cover",
            "mode": "span",
            "theme": "everforest",
            "span": { "path": "/wp/wide.png", "fit": "stretch" },
            "outputs": [
                {
                    "name": "DP-1",
                    "source": "span",
                    "fit": "stretch",
                    "crop": { "x": 0.0, "y": 0.0, "width": 0.5, "height": 1.0 },
                    "path": "/wp/wide.png"
                },
                {
                    "name": "DP-2",
                    "source": "mirror",
                    "fit": "stretch",
                    "crop": { "x": 0.0, "y": 0.0, "width": 0.5, "height": 1.0 },
                    "path": "/wp/wide.png"
                }
            ]
        });
        let text = format_wallpaper_get(None, Some(&data));
        assert!(text.contains("mode: span"));
        assert!(text.contains("Span: /wp/wide.png (fit: stretch)"));
        assert!(text.contains("DP-1"));
        assert!(text.contains("0.00,0.00 0.50x1.00"));
        assert!(text.contains("mirror"));
    }
}
