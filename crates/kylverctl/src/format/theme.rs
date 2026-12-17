// SPDX-License-Identifier: MIT

//! Theme token and summary views.

use std::fmt::Write as _;

use kylver_tokens::SemanticTokens;
use serde_json::Value;

use super::{fallback_text, list_value, table::render_choices};

pub(super) fn format_theme_list(message: Option<&str>, data: Option<&Value>) -> String {
    const EMPTY: &str = "No themes available.";
    let Some(entries) = list_value(data, "themes").and_then(Value::as_array) else {
        return fallback_text(message, data, EMPTY);
    };
    let names = entries
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let active = data
        .and_then(|v| v.get("active").or_else(|| v.get("active_preset")))
        .and_then(Value::as_str);
    render_choices("THEME", names, active, EMPTY)
}

pub(super) fn format_theme_get(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(value) = data.filter(|v| v.is_object()) else {
        return fallback_text(message, data, "ok");
    };
    if let Some(tokens) = value.get("tokens").and_then(semantic_tokens) {
        let preset = value
            .get("active_preset")
            .or_else(|| value.get("preset"))
            .and_then(Value::as_str);
        let revision = value.get("revision").and_then(Value::as_u64);
        return render_semantic_tokens(&tokens, preset, revision);
    }

    if let Some(tokens) = semantic_tokens(value) {
        return render_semantic_tokens(&tokens, None, None);
    }
    value
        .as_object()
        .and_then(render_theme_summary_object)
        .unwrap_or_else(|| fallback_text(message, data, "ok"))
}

fn semantic_tokens(value: &Value) -> Option<SemanticTokens> {
    let obj = value.as_object()?;
    obj.get("surface")?;
    obj.get("text")?;
    obj.get("border")?;
    serde_json::from_value(value.clone()).ok()
}

fn render_semantic_tokens(
    tokens: &SemanticTokens,
    preset: Option<&str>,
    revision: Option<u64>,
) -> String {
    let mut out = String::new();
    let polarity = if tokens.is_light { "light" } else { "dark" };
    let _ = writeln!(out, "Theme:       {} ({polarity})", tokens.name);

    if let Some(active_preset) = preset.filter(|p| !p.trim().is_empty() && *p != tokens.name) {
        let _ = writeln!(out, "Preset:      {active_preset}");
    }
    if let Some(rev) = revision {
        let _ = writeln!(out, "Revision:    {rev}");
    }

    let roundness_pct = (tokens.roundness * 100.0).round();
    let _ = writeln!(
        out,
        "Roundness:   {roundness_pct:.0}% ({:.2}x, base radius {:.1}px)",
        tokens.roundness, tokens.base_radius
    );
    let _ = writeln!(out, "Decoration:  {}", tokens.decoration);
    let _ = writeln!(
        out,
        "Surfaces:    base {}  raised {}  bar {}  accent {}",
        tokens.surface.base, tokens.surface.raised, tokens.surface.bar, tokens.surface.accent
    );
    let _ = writeln!(
        out,
        "Text:        strong {}  base {}  muted {}  accent {}",
        tokens.text.strong, tokens.text.base, tokens.text.muted, tokens.text.accent
    );
    let _ = writeln!(
        out,
        "Typography:  sans \"{}\", mono \"{}\" ({:.1}px)",
        tokens.typography.sans, tokens.typography.mono, tokens.typography.base_size
    );
    let glass_mode = if tokens.transparency.frosted_glass {
        "frosted"
    } else {
        "solid"
    };
    let opacity_pct = (tokens.transparency.surface_opacity * 100.0).round();
    let _ = writeln!(
        out,
        "Glass:       {glass_mode} (opacity {opacity_pct:.0}%, blur {:.1}px)",
        tokens.transparency.backdrop_blur
    );
    let motion_state = if tokens.motion.animations_enabled {
        "enabled"
    } else {
        "disabled"
    };
    let _ = write!(
        out,
        "Motion:      {motion_state} (stiffness {:.1}, damping {:.1})",
        tokens.motion.spring_stiffness, tokens.motion.spring_damping
    );

    out
}

fn render_theme_summary_object(obj: &serde_json::Map<String, Value>) -> Option<String> {
    let name = obj
        .get("name")
        .or_else(|| obj.get("theme_name"))
        .or_else(|| obj.get("active_preset"))
        .or_else(|| obj.get("preset"))
        .and_then(Value::as_str)?;

    let mut out = String::new();
    match obj.get("is_light").and_then(Value::as_bool) {
        Some(true) => {
            let _ = writeln!(out, "Theme:       {name} (light)");
        }
        Some(false) => {
            let _ = writeln!(out, "Theme:       {name} (dark)");
        }
        None => {
            let _ = writeln!(out, "Theme:       {name}");
        }
    }

    if let Some(rev) = obj.get("revision").and_then(Value::as_u64) {
        let _ = writeln!(out, "Revision:    {rev}");
    }

    if let Some(percent) = obj
        .get("roundness_percent")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
    {
        let mult = SemanticTokens::roundness_from_percent(percent);
        let _ = writeln!(out, "Roundness:   {percent}% ({mult:.2}x)");
    } else if let Some(mult) = obj.get("roundness").and_then(Value::as_f64) {
        let pct = (mult * 100.0).round();
        let _ = writeln!(out, "Roundness:   {pct:.0}% ({mult:.2}x)");
    }

    Some(out.trim_end().to_owned())
}
