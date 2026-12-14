//! Human-readable table/summary and structured JSON formatters for `kylverctl` responses.

use std::fmt::Write as _;

use anyhow::{Context, Result};
use kylver_protocol::ipc::{
    BarAction, CaptureAction, CaptureStatusSnapshot, CompositorSnapshot, ControlRequest,
    ControlResponse, DecorationCommand, DpmsAction, InputCommand, InputDeviceSummary,
    InputSnapshot, IpcError, KeyboardLayoutSnapshot, LauncherAction, LockAction, MonitorCommand,
    NightLightCommand, NightLightSnapshot, OutputSummary, OverviewAction, PanelSummary,
    SyncCommand, SyncPreviewReport, SyncRunReport, SyncStatusSnapshot, SyncTargetMode,
    SyncTargetRunOutcome, SyncTargetState, SyncTargetSummary, ThemeCommand, WallpaperCommand,
    WindowSummary, WorkspaceSnapshot,
};
use kylver_tokens::SemanticTokens;
use serde_json::Value;

use crate::doctor::{CheckStatus, DoctorReport};

/// Formats a [`ControlResponse`] for stdout according to the requested output mode.
///
/// When `json` is `true`, the full [`ControlResponse`] is pretty-printed as JSON. Otherwise a
/// concise human-readable table, summary, or single-line confirmation is produced.
///
/// # Errors
/// Returns an error if JSON serialization fails.
pub fn format_response(
    request: &ControlRequest,
    response: &ControlResponse,
    json: bool,
) -> Result<String> {
    if json {
        return serde_json::to_string_pretty(response)
            .context("failed to serialize control response as JSON");
    }

    let ControlResponse::Ok { message, data } = response else {
        return Ok(format_error_response(response, false));
    };

    let formatted = match request {
        ControlRequest::Status => format_status(message.as_deref(), data.as_ref()),
        ControlRequest::WindowList => format_window_list(message.as_deref(), data.as_ref()),
        ControlRequest::LayoutList => format_layout_list(message.as_deref(), data.as_ref()),
        ControlRequest::LayoutGet => format_layout_get(message.as_deref(), data.as_ref()),
        ControlRequest::ShellList => format_shell_list(message.as_deref(), data.as_ref()),
        ControlRequest::Theme {
            command: ThemeCommand::Get,
        } => format_theme_get(message.as_deref(), data.as_ref()),
        ControlRequest::Theme {
            command: ThemeCommand::List,
        } => format_theme_list(message.as_deref(), data.as_ref()),
        ControlRequest::Decoration {
            command: DecorationCommand::List,
        } => format_decoration_list(message.as_deref(), data.as_ref()),
        ControlRequest::Decoration {
            command: DecorationCommand::Get,
        } => format_decoration_get(message.as_deref(), data.as_ref()),
        ControlRequest::Wallpaper {
            command: WallpaperCommand::List { .. },
        } => format_wallpaper_list(message.as_deref(), data.as_ref()),
        ControlRequest::Wallpaper {
            command: WallpaperCommand::Get,
        } => format_wallpaper_get(message.as_deref(), data.as_ref()),
        ControlRequest::Monitor {
            command: MonitorCommand::List,
        } => format_monitor_list(message.as_deref(), data.as_ref()),
        ControlRequest::Monitor {
            command: MonitorCommand::Get { .. },
        } => format_monitor_get(message.as_deref(), data.as_ref()),
        ControlRequest::NightLight {
            command: NightLightCommand::Get,
        } => format_night_light_status(message.as_deref(), data.as_ref()),
        ControlRequest::Capture {
            action: CaptureAction::Status,
        } => format_capture_status(message.as_deref(), data.as_ref()),
        ControlRequest::Lock {
            action: LockAction::Status,
        } => format_lock_status(message.as_deref(), data.as_ref()),
        ControlRequest::Dpms {
            action: DpmsAction::Status,
            ..
        } => format_dpms_status(message.as_deref(), data.as_ref()),
        ControlRequest::Input {
            command: InputCommand::Status,
        } => format_input_status(message.as_deref(), data.as_ref()),
        ControlRequest::Input {
            command: InputCommand::Devices,
        } => format_input_devices(message.as_deref(), data.as_ref()),
        ControlRequest::Input {
            command: InputCommand::LayoutGet,
        } => format_input_layout_get(message.as_deref(), data.as_ref()),
        ControlRequest::Input {
            command:
                InputCommand::LayoutNext | InputCommand::LayoutPrev | InputCommand::LayoutSet { .. },
        } => format_input_layout_change(request, message.as_deref(), data.as_ref()),
        ControlRequest::Sync { command } => {
            format_sync_response(command, message.as_deref(), data.as_ref())
        }
        _ => format_action_confirmation(request, message.as_deref(), data.as_ref()),
    };

    Ok(formatted)
}

/// Formats an error [`ControlResponse`] for stderr.
#[must_use]
pub fn format_error_response(response: &ControlResponse, json: bool) -> String {
    if json {
        return serde_json::to_string_pretty(response).unwrap_or_else(|_| {
            r#"{"status":"err","message":"failed to encode error response"}"#.to_owned()
        });
    }

    match response {
        ControlResponse::Err { message } => format!("error: {message}"),
        ControlResponse::Ok { message, .. } => message
            .as_deref()
            .filter(|m| !m.trim().is_empty())
            .map_or_else(|| "ok".to_owned(), |m| m.trim().to_owned()),
    }
}

/// Formats a socket transport or framing [`IpcError`] for stderr.
#[must_use]
pub fn format_transport_error(err: &IpcError, json: bool) -> String {
    if json {
        let payload = ControlResponse::err(err.to_string());
        return format_error_response(&payload, true);
    }
    format!("error: {err}")
}

/// Formats a [`DoctorReport`] for stdout as either pretty-printed JSON or grouped human diagnostics.
///
/// # Errors
/// Returns an error if JSON serialization fails.
pub fn format_doctor_report(report: &DoctorReport, json: bool) -> Result<String> {
    if json {
        return report.to_json_pretty();
    }

    let mut pass_count = 0_usize;
    let mut warn_count = 0_usize;
    let mut fail_count = 0_usize;
    for check in &report.checks {
        match check.status {
            CheckStatus::Pass => pass_count += 1,
            CheckStatus::Warn => warn_count += 1,
            CheckStatus::Fail => fail_count += 1,
        }
    }

    let mut out = String::new();
    let _ = writeln!(
        out,
        "Kylver Doctor: {} ({pass_count} pass, {warn_count} warn, {fail_count} fail)",
        report.overall.label()
    );

    let mut current_category: Option<&str> = None;
    for check in &report.checks {
        if current_category != Some(check.category) {
            current_category = Some(check.category);
            let _ = writeln!(out);
            let _ = writeln!(out, "[{}]", check.category);
        }

        let _ = writeln!(
            out,
            "  {}  {:<32}  {}",
            check.status.label(),
            check.id,
            check.summary
        );

        if check.status != CheckStatus::Pass {
            if let Some(ref detail) = check.detail
                && !detail.trim().is_empty()
            {
                let _ = writeln!(out, "        detail: {}", detail.trim());
            }
            if let Some(ref remediation) = check.remediation
                && !remediation.trim().is_empty()
            {
                let _ = writeln!(out, "        fix:    {}", remediation.trim());
            }
        }
    }

    Ok(out.trim_end().to_owned())
}

fn format_status(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(snapshot) = data.and_then(|v| {
        let obj = v.as_object()?;
        let looks_like_snapshot = [
            "wayland_display",
            "active_workspace",
            "active_layout",
            "workspaces",
            "windows",
            "outputs",
            "panels",
        ]
        .iter()
        .any(|key| obj.contains_key(*key));
        if !looks_like_snapshot {
            return None;
        }
        serde_json::from_value::<CompositorSnapshot>(v.clone()).ok()
    }) else {
        return fallback_text(message, data, "ok");
    };

    let mut out = String::new();
    let display = non_empty_or(&snapshot.wayland_display, "none");
    let _ = writeln!(out, "Display:    {display}");
    if let Some(xdisp) = snapshot
        .xwayland_display
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        let _ = writeln!(out, "XWayland:   {xdisp}");
    }

    if snapshot.active_layout.trim().is_empty() {
        let _ = writeln!(out, "Workspace:  {}", snapshot.active_workspace);
    } else {
        let _ = writeln!(
            out,
            "Workspace:  {} (layout: {})",
            snapshot.active_workspace, snapshot.active_layout
        );
    }

    if !snapshot.available_layouts.is_empty() {
        let _ = writeln!(out, "Layouts:    {}", snapshot.available_layouts.join(", "));
    }

    let focused_str = format_focused_window(snapshot.focused_window_id, &snapshot.windows);
    let _ = writeln!(out, "Focused:    {focused_str}");

    if let Some(ref ov) = snapshot.overview
        && ov.active
    {
        let selected = match (ov.selected_window_id, ov.selected_ghost_app_id.as_deref()) {
            (Some(id), _) => id.to_string(),
            (None, Some(ghost_id)) => format!("ghost:{ghost_id}"),
            (None, None) => "none".to_owned(),
        };
        let mut details = vec![
            format!("workspace {}", ov.workspace),
            format!("{} windows", ov.window_ids.len()),
        ];
        if !ov.ghost_app_ids.is_empty() {
            details.push(format!("{} ghosts", ov.ghost_app_ids.len()));
        }
        if ov.stashed_window_count > 0 {
            details.push(format!("{} stashed", ov.stashed_window_count));
        }
        details.push(format!("selected: {selected}"));
        if !ov.filter_query.is_empty() {
            let total = ov.total_window_count.max(ov.window_ids.len());
            details.push(format!(
                "filter: {:?} ({}/{})",
                ov.filter_query,
                ov.window_ids.len(),
                total
            ));
        }
        let _ = writeln!(out, "Overview:   active ({})", details.join(", "));
    }

    let shell_state = if snapshot.shell_connected {
        "connected"
    } else {
        "disconnected"
    };
    if snapshot.panels.is_empty() {
        let _ = writeln!(out, "Shell:      {shell_state}");
    } else {
        let noun = if snapshot.panels.len() == 1 {
            "panel"
        } else {
            "panels"
        };
        let _ = writeln!(
            out,
            "Shell:      {shell_state} ({} {noun})",
            snapshot.panels.len()
        );
    }

    let theme_name = non_empty_or(&snapshot.theme_name, "default");
    let _ = writeln!(
        out,
        "Theme:      {theme_name} (roundness: {}%)",
        snapshot.roundness_percent
    );

    let lock_state = if snapshot.locked {
        "locked"
    } else {
        "unlocked"
    };
    let dpms_state = if snapshot.dpms_on { "on" } else { "off" };
    let _ = writeln!(out, "Session:    {lock_state} (DPMS: {dpms_state})");

    if let Some(ref nl) = snapshot.night_light {
        let nl_state = if !nl.enabled {
            "off"
        } else if nl.active {
            "on"
        } else {
            "standby"
        };
        let _ = writeln!(
            out,
            "NightLight: {nl_state} ({}K, mode: {})",
            nl.effective_kelvin,
            non_empty_or(&nl.mode, "off"),
        );
    }

    let _ = writeln!(out, "Outputs:    {}", snapshot.outputs.len());
    if !snapshot.outputs.is_empty() {
        append_indented(&mut out, &render_outputs_table(&snapshot.outputs));
    }

    let _ = writeln!(out, "Workspaces: {}", snapshot.workspaces.len());
    if !snapshot.workspaces.is_empty() {
        append_indented(&mut out, &render_workspaces_table(&snapshot.workspaces));
    }

    let _ = writeln!(out, "Windows:    {}", snapshot.windows.len());
    if !snapshot.windows.is_empty() {
        append_indented(&mut out, &render_windows_table(&snapshot.windows));
    }

    if !snapshot.panels.is_empty() {
        let _ = writeln!(out, "Panels:     {}", snapshot.panels.len());
        append_indented(&mut out, &render_panels_table(&snapshot.panels));
    }

    out.trim_end().to_owned()
}

fn format_window_list(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(windows) = extract_windows(data) else {
        return fallback_text(message, data, "No open windows.");
    };

    if windows.is_empty() {
        return "No open windows.".to_owned();
    }

    render_windows_table(&windows)
}

fn format_layout_list(message: Option<&str>, data: Option<&Value>) -> String {
    let Some((layouts, active)) = extract_layouts(data) else {
        return fallback_text(message, data, "No layouts registered.");
    };

    if layouts.is_empty() {
        return "No layouts registered.".to_owned();
    }

    if let Some(active_id) = active {
        let rows: Vec<Vec<String>> = layouts
            .into_iter()
            .map(|id| {
                let state = if id == active_id { "active" } else { "-" };
                vec![id, state.to_owned()]
            })
            .collect();
        format_table(&["LAYOUT", "STATE"], &rows)
    } else {
        let rows: Vec<Vec<String>> = layouts.into_iter().map(|id| vec![id]).collect();
        format_table(&["LAYOUT"], &rows)
    }
}

fn format_layout_get(message: Option<&str>, data: Option<&Value>) -> String {
    if let Some(value) = data {
        if let Some(id) = value.as_str().filter(|s| !s.trim().is_empty()) {
            return id.trim().to_owned();
        }
        if let Some(obj) = value.as_object() {
            for key in ["active_layout", "layout", "id"] {
                if let Some(id) = obj
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    return id.trim().to_owned();
                }
            }
        }
    }

    fallback_text(message, data, "unknown")
}

fn format_decoration_list(message: Option<&str>, data: Option<&Value>) -> String {
    let Some((decorations, active)) = extract_decorations(data) else {
        return fallback_text(message, data, "No decorations registered.");
    };

    if decorations.is_empty() {
        return "No decorations registered.".to_owned();
    }

    if let Some(active_id) = active {
        let rows: Vec<Vec<String>> = decorations
            .into_iter()
            .map(|id| {
                let state = if id == active_id { "active" } else { "-" };
                vec![id, state.to_owned()]
            })
            .collect();
        format_table(&["DECORATION", "STATE"], &rows)
    } else {
        let rows: Vec<Vec<String>> = decorations.into_iter().map(|id| vec![id]).collect();
        format_table(&["DECORATION"], &rows)
    }
}

fn format_decoration_get(message: Option<&str>, data: Option<&Value>) -> String {
    if let Some(value) = data {
        if let Some(id) = value.as_str().filter(|s| !s.trim().is_empty()) {
            return id.trim().to_owned();
        }
        if let Some(obj) = value.as_object() {
            for key in ["active_decoration", "decoration", "id"] {
                if let Some(id) = obj
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    return id.trim().to_owned();
                }
            }
        }
    }

    fallback_text(message, data, "unknown")
}

fn extract_decorations(data: Option<&Value>) -> Option<(Vec<String>, Option<String>)> {
    let value = data?;
    if let Some(arr) = value.as_array() {
        let ids: Vec<String> = arr
            .iter()
            .filter_map(|v| {
                v.as_str()
                    .map(ToOwned::to_owned)
                    .or_else(|| v.get("id").and_then(Value::as_str).map(ToOwned::to_owned))
            })
            .collect();
        return Some((ids, None));
    }
    let obj = value.as_object()?;
    let arr = obj.get("decorations")?.as_array()?;
    let ids: Vec<String> = arr
        .iter()
        .filter_map(|v| {
            v.as_str()
                .map(ToOwned::to_owned)
                .or_else(|| v.get("id").and_then(Value::as_str).map(ToOwned::to_owned))
        })
        .collect();
    let active = obj
        .get("active")
        .or_else(|| obj.get("active_decoration"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    Some((ids, active))
}

fn format_wallpaper_list(message: Option<&str>, data: Option<&Value>) -> String {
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

fn format_wallpaper_get(message: Option<&str>, data: Option<&Value>) -> String {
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

fn format_monitor_list(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(outputs) =
        data.and_then(|v| serde_json::from_value::<Vec<OutputSummary>>(v.clone()).ok())
    else {
        return fallback_text(message, data, "No monitors connected.");
    };
    if outputs.is_empty() {
        return "No monitors connected.".to_owned();
    }
    let rows: Vec<Vec<String>> = outputs
        .iter()
        .map(|out| {
            vec![
                if out.focused {
                    "*".to_owned()
                } else {
                    " ".to_owned()
                },
                out.name.clone(),
                format!("{}x{}", out.width, out.height),
                format!("{:.2} Hz", f64::from(out.refresh_mhz) / 1000.0),
                format!("{:.2}x", f64::from(out.scale_120) / 120.0),
                format!("{}°", u16::from(out.transform % 4) * 90),
                format!("{},{}", out.x, out.y),
                if out.async_flip_capable {
                    out.tearing.as_str().to_owned()
                } else {
                    format!("{} (unsupported)", out.tearing.as_str())
                },
            ]
        })
        .collect();
    format_table(
        &[
            "", "NAME", "MODE", "REFRESH", "SCALE", "ROT", "POS", "TEARING",
        ],
        &rows,
    )
}

fn format_monitor_get(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(out) = data.and_then(|v| serde_json::from_value::<OutputSummary>(v.clone()).ok())
    else {
        return fallback_text(message, data, "No monitor found.");
    };
    let tearing_desc = if out.async_flip_capable {
        out.tearing.as_str().to_owned()
    } else {
        format!("{} (unsupported)", out.tearing.as_str())
    };
    format!(
        "Monitor: {} ({}x{} @ {:.2} Hz, scale {:.2}x, rot {}°, pos {},{}, tearing {}, {} modes)",
        out.name,
        out.width,
        out.height,
        f64::from(out.refresh_mhz) / 1000.0,
        f64::from(out.scale_120) / 120.0,
        u16::from(out.transform % 4) * 90,
        out.x,
        out.y,
        tearing_desc,
        out.available_modes.len(),
    )
}

fn format_theme_list(message: Option<&str>, data: Option<&Value>) -> String {
    let Some((themes, active)) = extract_themes(data) else {
        return fallback_text(message, data, "No themes available.");
    };

    if themes.is_empty() {
        return "No themes available.".to_owned();
    }

    if let Some(active_name) = active {
        let rows: Vec<Vec<String>> = themes
            .into_iter()
            .map(|name| {
                let state = if name == active_name { "active" } else { "-" };
                vec![name, state.to_owned()]
            })
            .collect();
        format_table(&["THEME", "STATE"], &rows)
    } else {
        let rows: Vec<Vec<String>> = themes.into_iter().map(|name| vec![name]).collect();
        format_table(&["THEME"], &rows)
    }
}

fn extract_themes(data: Option<&Value>) -> Option<(Vec<String>, Option<String>)> {
    let value = data?;
    if let Some(arr) = value.as_array() {
        let names: Vec<String> = arr
            .iter()
            .filter_map(|v| v.as_str().map(ToOwned::to_owned))
            .collect();
        return Some((names, None));
    }
    let obj = value.as_object()?;
    let arr = obj.get("themes")?.as_array()?;
    let names: Vec<String> = arr
        .iter()
        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
        .collect();
    let active = obj
        .get("active")
        .or_else(|| obj.get("active_preset"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    Some((names, active))
}

fn format_shell_list(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(panels) = extract_panels(data) else {
        return fallback_text(message, data, "No shell panels registered.");
    };

    if panels.is_empty() {
        return "No shell panels registered.".to_owned();
    }

    render_panels_table(&panels)
}

fn format_theme_get(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(value) = data else {
        return fallback_text(message, None, "ok");
    };

    if let Some(obj) = value.as_object() {
        if let Some(tokens_val) = obj.get("tokens")
            && looks_like_semantic_tokens(tokens_val)
            && let Ok(tokens) = serde_json::from_value::<SemanticTokens>(tokens_val.clone())
        {
            let preset = obj
                .get("active_preset")
                .or_else(|| obj.get("preset"))
                .and_then(Value::as_str);
            let revision = obj.get("revision").and_then(Value::as_u64);
            return render_semantic_tokens(&tokens, preset, revision);
        }

        if looks_like_semantic_tokens(value)
            && let Ok(tokens) = serde_json::from_value::<SemanticTokens>(value.clone())
        {
            return render_semantic_tokens(&tokens, None, None);
        }

        if let Some(summary) = render_theme_summary_object(obj) {
            return summary;
        }
    }

    fallback_text(message, data, "ok")
}

fn looks_like_semantic_tokens(value: &Value) -> bool {
    value.as_object().is_some_and(|obj| {
        obj.contains_key("surface") && obj.contains_key("text") && obj.contains_key("border")
    })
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

fn format_action_confirmation(
    request: &ControlRequest,
    message: Option<&str>,
    data: Option<&Value>,
) -> String {
    if let Some(msg) = message.filter(|m| !m.trim().is_empty()) {
        return msg.trim().to_owned();
    }
    if let Some(s) = data
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return s.trim().to_owned();
    }

    default_action_confirmation(request)
}

fn default_action_confirmation(request: &ControlRequest) -> String {
    match request {
        ControlRequest::Ping => "pong".to_owned(),
        ControlRequest::Status => "status ok".to_owned(),
        ControlRequest::SwitchWorkspace { id } => format!("Switched to workspace {id}"),
        ControlRequest::LayoutList => "No layouts registered.".to_owned(),
        ControlRequest::LayoutGet => "unknown".to_owned(),
        ControlRequest::LayoutSet { id } => format!("Layout set to {id}"),
        ControlRequest::LayoutCycle => "Cycled active layout".to_owned(),
        ControlRequest::LayoutCommand { command, .. } => {
            format!("Dispatched layout command {command}")
        }
        ControlRequest::Overview { action } => match action {
            OverviewAction::Toggle => "Toggled overview".to_owned(),
            OverviewAction::Open => "Overview opened".to_owned(),
            OverviewAction::Close { confirm: true } => "Overview confirmed".to_owned(),
            OverviewAction::Close { confirm: false } => "Overview cancelled".to_owned(),
            OverviewAction::ConfirmPull => "Overview confirmed and pulled".to_owned(),
            OverviewAction::MoveSelection { direction } => {
                format!("Moved overview selection {}", direction.as_str())
            }
            OverviewAction::JumpSection { delta } => {
                format!("Jumped overview section by {delta}")
            }
            OverviewAction::Scroll { delta_y } => format!("Scrolled overview by {delta_y}"),
            OverviewAction::SetFilter { query } => {
                if query.is_empty() {
                    "Cleared overview filter".to_owned()
                } else {
                    format!("Overview filter set to {query:?}")
                }
            }
        },
        ControlRequest::WindowList => "No open windows.".to_owned(),
        ControlRequest::WindowFocus { id } => format!("Focused window {id}"),
        ControlRequest::WindowClose { id: Some(id) } => format!("Closed window {id}"),
        ControlRequest::WindowClose { id: None } => "Closed focused window".to_owned(),
        ControlRequest::WindowToggleFloat { id: Some(id) } => {
            format!("Toggled floating state for window {id}")
        }
        ControlRequest::WindowToggleFloat { id: None } => {
            "Toggled floating state for focused window".to_owned()
        }
        ControlRequest::StashWindow { id: Some(id) } => format!("Stashed window {id}"),
        ControlRequest::StashWindow { id: None } => "Stashed focused window".to_owned(),
        ControlRequest::UnstashWindow { id: Some(id) } => format!("Unstashed window {id}"),
        ControlRequest::UnstashWindow { id: None } => "Unstashed most recent window".to_owned(),
        ControlRequest::Launcher {
            action,
            route,
            item_id,
        } => match action {
            LauncherAction::Toggle => match route {
                Some(r) => format!("Toggled launcher ({r})"),
                None => "Toggled launcher".to_owned(),
            },
            LauncherAction::Show => match route {
                Some(r) => format!("Shown launcher ({r})"),
                None => "Shown launcher".to_owned(),
            },
            LauncherAction::Close => "Closed launcher".to_owned(),
            LauncherAction::Refresh => "Refreshed launcher".to_owned(),
            LauncherAction::Pin => format!("Pinned {}", item_id.as_deref().unwrap_or("item")),
            LauncherAction::Unpin => format!("Unpinned {}", item_id.as_deref().unwrap_or("item")),
        },
        ControlRequest::Bar { action } => match action {
            BarAction::Show => "Status bar shown".to_owned(),
            BarAction::Hide => "Status bar hidden".to_owned(),
            BarAction::Toggle => "Toggled status bar".to_owned(),
        },
        ControlRequest::Theme { command } => match command {
            ThemeCommand::Get => "ok".to_owned(),
            ThemeCommand::List => "No themes available.".to_owned(),
            ThemeCommand::Reload => "Theme reloaded".to_owned(),
            ThemeCommand::Set { name } => format!("Theme set to {name}"),
            ThemeCommand::Roundness { percent } => format!("Theme roundness set to {percent}%"),
        },
        ControlRequest::Decoration { command } => match command {
            DecorationCommand::Get => "unknown".to_owned(),
            DecorationCommand::List => "No decorations registered.".to_owned(),
            DecorationCommand::Set { id } => format!("Decoration set to {id}"),
            DecorationCommand::Reload => "Decorations reloaded".to_owned(),
        },
        ControlRequest::Wallpaper { command } => match command {
            WallpaperCommand::Get => "none".to_owned(),
            WallpaperCommand::List { .. } => "No wallpapers found.".to_owned(),
            WallpaperCommand::Set { path, .. } => format!("Wallpaper set to {path}"),
            WallpaperCommand::Next => "Switched to next wallpaper".to_owned(),
            WallpaperCommand::Prev => "Switched to previous wallpaper".to_owned(),
            WallpaperCommand::Clear => "Wallpaper cleared".to_owned(),
            WallpaperCommand::Picker => "Toggled wallpaper picker".to_owned(),
        },
        ControlRequest::Monitor { command } => match command {
            MonitorCommand::List => "No monitors connected.".to_owned(),
            MonitorCommand::Get { .. } => "No monitor found.".to_owned(),
            MonitorCommand::Set { name, .. } => format!("Updated monitor {name}"),
        },
        ControlRequest::NightLight { command } => match command {
            NightLightCommand::Get => "Night Light status ok".to_owned(),
            NightLightCommand::On => "Night Light enabled".to_owned(),
            NightLightCommand::Off => "Night Light disabled".to_owned(),
            NightLightCommand::Toggle => "Toggled Night Light".to_owned(),
            NightLightCommand::Set { .. } => "Night Light updated".to_owned(),
        },
        ControlRequest::ShellList => "No shell panels registered.".to_owned(),
        ControlRequest::ShellShow { id } => format!("Shown panel {id}"),
        ControlRequest::ShellHide { id } => format!("Hidden panel {id}"),
        ControlRequest::ShellToggle { id } => format!("Toggled panel {id}"),
        ControlRequest::ShellDispatch { target, action, .. } => {
            format!("Dispatched {target}.{action}")
        }
        ControlRequest::ShellReload => "Shell reloaded".to_owned(),
        ControlRequest::ShellRestart => "Shell restarted".to_owned(),
        ControlRequest::Settings { page: Some(page) } => format!("Opened settings ({page})"),
        ControlRequest::Settings { page: None } => "Opened settings".to_owned(),
        ControlRequest::WorkflowReload => "Workflows reloaded".to_owned(),
        ControlRequest::Capture { action } => match action {
            CaptureAction::Overlay { .. } => "Capture overlay opened".to_owned(),
            CaptureAction::Screenshot { .. } => "Screenshot queued".to_owned(),
            CaptureAction::RecordStart { .. } => "Recording started".to_owned(),
            CaptureAction::RecordStop => "Recording stopped".to_owned(),
            CaptureAction::RecordToggle { .. } => "Toggled screen recording".to_owned(),
            CaptureAction::Status => "Capture status ok".to_owned(),
        },
        ControlRequest::Lock { action } => match action {
            LockAction::Lock => "Session lock requested".to_owned(),
            LockAction::Status => "Session lock status ok".to_owned(),
            LockAction::Wake => "Displays woken".to_owned(),
        },
        ControlRequest::Dpms { action, .. } => match action {
            DpmsAction::On => "Displays powered on".to_owned(),
            DpmsAction::Off => "Displays powered off".to_owned(),
            DpmsAction::Toggle => "Display power toggled".to_owned(),
            DpmsAction::Status => "DPMS status ok".to_owned(),
        },
        ControlRequest::Input { command } => match command {
            InputCommand::Status => "Input status ok".to_owned(),
            InputCommand::Devices => "Input devices listed".to_owned(),
            InputCommand::Reload => "Input configuration reloaded".to_owned(),
            InputCommand::LayoutGet => "Keyboard layout ok".to_owned(),
            InputCommand::LayoutNext => "Switched to next keyboard layout".to_owned(),
            InputCommand::LayoutPrev => "Switched to previous keyboard layout".to_owned(),
            InputCommand::LayoutSet { target } => format!("Keyboard layout set to {target}"),
            InputCommand::KeyboardSet { .. } => "Keyboard settings updated".to_owned(),
            InputCommand::TouchpadSet { .. } => "Touchpad settings updated".to_owned(),
            InputCommand::PointerSet { .. } => "Pointer settings updated".to_owned(),
            InputCommand::CursorSet { .. } => "Cursor settings updated".to_owned(),
        },
        ControlRequest::Sync { command } => default_sync_confirmation(command),
        ControlRequest::Quit => "Compositor shutdown requested".to_owned(),
    }
}

fn default_sync_confirmation(command: &SyncCommand) -> String {
    match command {
        SyncCommand::List => "No sync targets discovered.".to_owned(),
        SyncCommand::Status => "Sync status ok".to_owned(),
        SyncCommand::Preview { .. } => "No active sync targets to preview.".to_owned(),
        SyncCommand::Run { .. } => "Sync completed.".to_owned(),
        SyncCommand::SetMode { target, mode } => format!("Set {target} mode to {mode}"),
        SyncCommand::SetTone {
            target: Some(id),
            tone,
        } => format!("Sync tone for {id} set to {tone}"),
        SyncCommand::SetTone { target: None, tone } => format!("Global sync tone set to {tone}"),
        SyncCommand::SetSetting { target, key, .. } => {
            format!("Updated setting {key} for {target}")
        }
        SyncCommand::ResetSettings { target } => {
            format!("Reset settings for {target} to defaults")
        }
        SyncCommand::Revert { target } => format!("Reverted {target}"),
        SyncCommand::Reload => "Sync plugins reloaded".to_owned(),
    }
}

fn format_sync_response(
    command: &SyncCommand,
    message: Option<&str>,
    data: Option<&Value>,
) -> String {
    match command {
        SyncCommand::List => format_sync_list(message, data),
        SyncCommand::Status => format_sync_status(message, data),
        SyncCommand::Preview { .. } => format_sync_preview(message, data),
        SyncCommand::Run { .. }
        | SyncCommand::SetTone { .. }
        | SyncCommand::SetSetting { .. }
        | SyncCommand::ResetSettings { .. } => format_sync_run_report(command, message, data),
        SyncCommand::SetMode { target, mode } => format_sync_set_mode(target, *mode, message, data),
        SyncCommand::Revert { target } => format_sync_revert(target, message, data),
        SyncCommand::Reload => format_sync_reload(message, data),
    }
}

fn extract_sync_status_snapshot(data: Option<&Value>) -> Option<SyncStatusSnapshot> {
    let value = data?;
    let obj = value.as_object()?;
    let looks_like_snapshot = ["enabled", "global_tone", "targets"]
        .iter()
        .any(|key| obj.contains_key(*key));
    if !looks_like_snapshot {
        return None;
    }
    serde_json::from_value::<SyncStatusSnapshot>(value.clone()).ok()
}

fn extract_sync_preview_report(data: Option<&Value>) -> Option<SyncPreviewReport> {
    let value = data?;
    let obj = value.as_object()?;
    if !obj.contains_key("targets") {
        return None;
    }
    serde_json::from_value::<SyncPreviewReport>(value.clone()).ok()
}

fn extract_sync_run_report(data: Option<&Value>) -> Option<SyncRunReport> {
    let value = data?;
    let obj = value.as_object()?;
    if !obj.contains_key("targets") {
        return None;
    }
    serde_json::from_value::<SyncRunReport>(value.clone()).ok()
}

fn extract_sync_target_outcome(data: Option<&Value>) -> Option<SyncTargetRunOutcome> {
    let value = data?;
    let obj = value.as_object()?;
    let looks_like_outcome = ["target_id", "files_written", "files_unchanged"]
        .iter()
        .any(|key| obj.contains_key(*key));
    if !looks_like_outcome {
        return None;
    }
    serde_json::from_value::<SyncTargetRunOutcome>(value.clone()).ok()
}

fn format_sync_list(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(snapshot) = extract_sync_status_snapshot(data) else {
        return fallback_text(message, data, "No sync targets discovered.");
    };
    if snapshot.targets.is_empty() {
        return "No sync targets discovered.".to_owned();
    }
    render_sync_targets_table(&snapshot.targets)
}

fn format_sync_status(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(snapshot) = extract_sync_status_snapshot(data) else {
        return fallback_text(message, data, "Sync status ok");
    };

    let mut out = String::new();
    let enabled_label = if snapshot.enabled {
        "enabled"
    } else {
        "disabled"
    };
    let auto_label = if snapshot.auto_sync_on_change {
        "on"
    } else {
        "off"
    };
    let _ = writeln!(out, "Sync:       {enabled_label} (auto-sync: {auto_label})");
    let _ = writeln!(out, "Tone:       {}", snapshot.global_tone.as_str());
    if let Some(hash) = snapshot
        .last_context_hash
        .as_deref()
        .filter(|h| !h.trim().is_empty())
    {
        let _ = writeln!(out, "Context:    {hash}");
    }

    let total = snapshot.targets.len();
    let active_count = snapshot.targets.iter().filter(|t| t.active).count();
    let conflict_count = snapshot
        .targets
        .iter()
        .filter(|t| t.status == SyncTargetState::Conflict || !t.conflict_paths.is_empty())
        .count();
    let error_count = snapshot
        .targets
        .iter()
        .filter(|t| t.status == SyncTargetState::Error || t.last_error.is_some())
        .count();

    let _ = writeln!(
        out,
        "Targets:    {total} ({active_count} active, {conflict_count} {}, {error_count} {})",
        pluralize(conflict_count, "conflict", "conflicts"),
        pluralize(error_count, "error", "errors"),
    );

    if snapshot.targets.is_empty() {
        let _ = writeln!(out, "  No sync targets discovered.");
    } else {
        append_indented(&mut out, &render_sync_targets_table(&snapshot.targets));
    }

    out.trim_end().to_owned()
}

fn format_sync_reload(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(snapshot) = extract_sync_status_snapshot(data) else {
        return fallback_text(message, data, "Sync plugins reloaded");
    };
    let total = snapshot.targets.len();
    let active_count = snapshot.targets.iter().filter(|t| t.active).count();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Reloaded sync plugins ({total} {}, {active_count} active, tone: {})",
        pluralize(total, "target", "targets"),
        snapshot.global_tone.as_str(),
    );
    if !snapshot.targets.is_empty() {
        append_indented(&mut out, &render_sync_targets_table(&snapshot.targets));
    }
    out.trim_end().to_owned()
}

fn format_sync_set_mode(
    target: &str,
    mode: SyncTargetMode,
    message: Option<&str>,
    data: Option<&Value>,
) -> String {
    let Some(snapshot) = extract_sync_status_snapshot(data) else {
        return fallback_text(message, data, &format!("Set {target} mode to {mode}"));
    };

    let Some(summary) = snapshot.targets.iter().find(|t| t.id == target) else {
        return format!("Set {target} mode to {mode}");
    };

    let detected_label = if summary.detected { "yes" } else { "no" };
    let active_label = if summary.active { "yes" } else { "no" };
    let mut out = format!(
        "Set {} mode to {} (detected: {detected_label}, active: {active_label}, status: {})",
        summary.id, summary.mode, summary.status
    );
    if !summary.conflict_paths.is_empty() {
        let _ = write!(out, "\nConflicts: {}", summary.conflict_paths.join(", "));
    }
    if let Some(err) = summary
        .last_error
        .as_deref()
        .filter(|e| !e.trim().is_empty())
    {
        let _ = write!(out, "\nError: {}", err.trim());
    }
    out
}

fn format_sync_preview(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(report) = extract_sync_preview_report(data) else {
        return fallback_text(message, data, "No active sync targets to preview.");
    };

    let mut out = String::new();
    let _ = writeln!(out, "Global Tone: {}", report.global_tone.as_str());
    if report.targets.is_empty() {
        let _ = writeln!(out, "No active sync targets to preview.");
        return out.trim_end().to_owned();
    }

    for target in &report.targets {
        let _ = writeln!(out);
        let detected_label = if target.detected { "yes" } else { "no" };
        let active_label = if target.active { "yes" } else { "no" };
        let _ = writeln!(
            out,
            "[{}] detected: {detected_label}, active: {active_label}, tone: {}",
            target.target_id,
            target.effective_tone.as_str(),
        );

        if let Some(err) = target.error.as_deref().filter(|e| !e.trim().is_empty()) {
            let _ = writeln!(out, "  error: {}", err.trim());
        }

        let changed_files: Vec<_> = target.files.iter().filter(|f| f.changed).collect();
        let unchanged_count = target.files.len().saturating_sub(changed_files.len());

        if changed_files.is_empty()
            && target.gsettings.is_empty()
            && target.reloads.is_empty()
            && target.error.is_none()
        {
            let _ = writeln!(out, "  (no changes)");
            continue;
        }

        if changed_files.is_empty() && target.error.is_none() {
            let _ = writeln!(out, "  (no file changes)");
        } else {
            for file in &changed_files {
                if file.conflict {
                    let _ = writeln!(
                        out,
                        "  ! {} ({}, CONFLICT - requires --force)",
                        file.path, file.op_kind
                    );
                } else {
                    let _ = writeln!(out, "  * {} ({})", file.path, file.op_kind);
                }
                if !file.unified_diff.trim().is_empty() {
                    for diff_line in file.unified_diff.lines() {
                        let _ = writeln!(out, "    {diff_line}");
                    }
                }
            }
            if unchanged_count > 0 {
                let _ = writeln!(
                    out,
                    "  ({unchanged_count} unchanged {})",
                    pluralize(unchanged_count, "file", "files")
                );
            }
        }

        if !target.gsettings.is_empty() {
            let _ = writeln!(out, "  GSettings:");
            for entry in &target.gsettings {
                let _ = writeln!(out, "    - {entry}");
            }
        }

        if !target.reloads.is_empty() {
            let _ = writeln!(out, "  Reloads:");
            for entry in &target.reloads {
                let _ = writeln!(out, "    - {entry}");
            }
        }
    }

    out.trim_end().to_owned()
}

fn format_sync_run_report(
    command: &SyncCommand,
    message: Option<&str>,
    data: Option<&Value>,
) -> String {
    let prefix = match command {
        SyncCommand::SetTone {
            target: Some(id),
            tone,
        } => Some(format!("Sync tone for {id} set to {tone}.")),
        SyncCommand::SetTone { target: None, tone } => {
            Some(format!("Global sync tone set to {tone}."))
        }
        SyncCommand::SetSetting { target, key, .. } => {
            Some(format!("Updated setting {key} for {target}."))
        }
        SyncCommand::ResetSettings { target } => {
            Some(format!("Reset settings for {target} to defaults."))
        }
        _ => None,
    };

    let Some(report) = extract_sync_run_report(data) else {
        if let Some(p) = prefix {
            return p;
        }
        return fallback_text(message, data, &default_sync_confirmation(command));
    };

    let mut out = String::new();
    if let Some(p) = prefix {
        let _ = writeln!(out, "{p}");
    }

    if report.targets.is_empty() {
        if out.is_empty() {
            return "No active sync targets to run.".to_owned();
        }
        let _ = writeln!(out, "No active targets reconciled.");
        return out.trim_end().to_owned();
    }

    let mut total_written = 0usize;
    let mut total_unchanged = 0usize;
    let mut total_gsettings = 0usize;
    let mut total_reloads = 0usize;
    let mut total_conflicts = 0usize;
    let mut total_errors = 0usize;

    let rows: Vec<Vec<String>> = report
        .targets
        .iter()
        .map(|outcome| {
            total_written += outcome.files_written;
            total_unchanged += outcome.files_unchanged;
            total_gsettings += outcome.gsettings_changed;
            total_reloads += outcome.reloads_fired;
            total_conflicts += outcome.conflicts.len();
            if outcome.error.is_some() || outcome.status == SyncTargetState::Error {
                total_errors += 1;
            }
            vec![
                non_empty_or(&outcome.target_id, "-").to_owned(),
                outcome.status.as_str().to_owned(),
                outcome.files_written.to_string(),
                outcome.files_unchanged.to_string(),
                outcome.gsettings_changed.to_string(),
                outcome.reloads_fired.to_string(),
                format_sync_details(&outcome.conflicts, outcome.error.as_deref()),
            ]
        })
        .collect();

    let count = report.targets.len();
    let _ = writeln!(
        out,
        "Synced {count} {}: {total_written} written, {total_unchanged} unchanged, {total_gsettings} gsettings, {total_reloads} {}, {total_conflicts} {}, {total_errors} {}",
        pluralize(count, "target", "targets"),
        pluralize(total_reloads, "reload", "reloads"),
        pluralize(total_conflicts, "conflict", "conflicts"),
        pluralize(total_errors, "error", "errors"),
    );
    let table = format_table(
        &[
            "TARGET",
            "STATUS",
            "WRITTEN",
            "UNCHANGED",
            "GSETTINGS",
            "RELOADS",
            "DETAILS",
        ],
        &rows,
    );
    let _ = write!(out, "{table}");
    out.trim_end().to_owned()
}

fn format_sync_revert(target: &str, message: Option<&str>, data: Option<&Value>) -> String {
    let Some(outcome) = extract_sync_target_outcome(data) else {
        return fallback_text(message, data, &format!("Reverted {target}"));
    };
    let id = non_empty_or(&outcome.target_id, target);
    let mut out = if outcome.status == SyncTargetState::Skipped && outcome.files_written == 0 {
        format!("Nothing to revert for {id} (status: skipped).")
    } else {
        format!(
            "Reverted {id}: status={}, {} restored/removed, {} unchanged",
            outcome.status, outcome.files_written, outcome.files_unchanged
        )
    };
    if !outcome.conflicts.is_empty() {
        let _ = write!(out, "\nConflicts: {}", outcome.conflicts.join(", "));
    }
    if let Some(err) = outcome.error.as_deref().filter(|e| !e.trim().is_empty()) {
        let _ = write!(out, "\nError: {}", err.trim());
    }
    out
}

fn render_sync_targets_table(targets: &[SyncTargetSummary]) -> String {
    let rows: Vec<Vec<String>> = targets
        .iter()
        .map(|target| {
            let tone = if target.tone_override.is_some() {
                format!("{} (override)", target.effective_tone.as_str())
            } else {
                target.effective_tone.as_str().to_owned()
            };
            let detected = if target.detected { "yes" } else { "no" };
            let state = if target.active { "active" } else { "inactive" };
            vec![
                non_empty_or(&target.id, "-").to_owned(),
                non_empty_or(&target.category, "-").to_owned(),
                non_empty_or(&target.source, "-").to_owned(),
                target.mode.as_str().to_owned(),
                tone,
                detected.to_owned(),
                state.to_owned(),
                target.status.as_str().to_owned(),
                format_sync_details(&target.conflict_paths, target.last_error.as_deref()),
            ]
        })
        .collect();

    format_table(
        &[
            "ID", "CATEGORY", "SOURCE", "MODE", "TONE", "DETECTED", "STATE", "STATUS", "DETAILS",
        ],
        &rows,
    )
}

fn format_sync_details(conflicts: &[String], error: Option<&str>) -> String {
    let mut parts = Vec::new();
    if !conflicts.is_empty() {
        parts.push(format!(
            "{} {}: {}",
            conflicts.len(),
            pluralize(conflicts.len(), "conflict", "conflicts"),
            conflicts.join(", ")
        ));
    }
    if let Some(err) = error.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("error: {err}"));
    }
    if parts.is_empty() {
        "-".to_owned()
    } else {
        parts.join("; ")
    }
}

const fn pluralize<'a>(count: usize, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 { singular } else { plural }
}

fn format_night_light_status(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(nl) = data.and_then(|v| serde_json::from_value::<NightLightSnapshot>(v.clone()).ok())
    else {
        return fallback_text(message, data, "Night Light: off");
    };

    let state_label = if !nl.enabled {
        "off"
    } else if nl.active {
        "on (active)"
    } else {
        "on (daytime)"
    };
    let backend_label = if nl.hardware_ctm_active {
        "hardware CTM"
    } else if nl.active {
        "shader CTM"
    } else {
        "idle"
    };

    let mut out = String::new();
    let _ = writeln!(out, "State:       {state_label}");
    let _ = writeln!(out, "Mode:        {}", non_empty_or(&nl.mode, "off"));
    let _ = writeln!(
        out,
        "Temperature: {}K (target: {}K)",
        nl.effective_kelvin, nl.target_night_kelvin
    );
    let _ = writeln!(out, "Backend:     {backend_label}");
    if !nl.yielded_outputs.is_empty() {
        let _ = writeln!(out, "Yielded:     {}", nl.yielded_outputs.join(", "));
    }
    if let Some(ts) = nl.next_transition_unix {
        let _ = writeln!(out, "Next Change: unix {ts}");
    }
    out.trim_end().to_owned()
}

fn format_capture_status(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(status) =
        data.and_then(|v| serde_json::from_value::<CaptureStatusSnapshot>(v.clone()).ok())
    else {
        return fallback_text(message, data, "idle");
    };

    let mut out = String::new();
    if status.recording {
        let secs = status.elapsed_ms / 1000;
        let _ = writeln!(
            out,
            "State:       recording ({:02}:{:02})",
            secs / 60,
            secs % 60
        );
        if let Some([x, y, w, h]) = status.region {
            let _ = writeln!(out, "Region:      {x},{y} {w}x{h}");
        }
        if let Some(ref enc) = status.encoder {
            let _ = writeln!(out, "Encoder:     {enc} ({} FPS)", status.fps);
        }
        let _ = writeln!(out, "Audio:       {}", status.audio.as_str());
        let _ = writeln!(out, "Frames:      {}", status.frames_written);
        if let Some(ref path) = status.output_path {
            let _ = writeln!(out, "Output:      {path}");
        }
    } else {
        let _ = writeln!(out, "State:       idle");
    }
    if let Some(ref shot) = status.last_screenshot_path {
        let _ = writeln!(out, "Last Shot:   {shot}");
    }
    if let Some(ref rec) = status.last_recording_path {
        let _ = writeln!(out, "Last Video:  {rec}");
    }
    out.trim_end().to_owned()
}

fn format_lock_status(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(obj) = data.and_then(Value::as_object) else {
        return fallback_text(message, data, "Session lock status ok");
    };
    let locked = obj.get("locked").and_then(Value::as_bool).unwrap_or(false);
    let phase = obj
        .get("phase")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(if locked { "locked" } else { "unlocked" });
    let secure = obj.get("secure").and_then(Value::as_bool);
    let dpms_on = obj.get("dpms_on").and_then(Value::as_bool).unwrap_or(true);

    let mut out = String::new();
    if locked {
        let secure_label = if secure.unwrap_or(false) { "yes" } else { "no" };
        let _ = writeln!(
            out,
            "Locked:     yes (phase: {phase}, secure: {secure_label})"
        );
    } else {
        let _ = writeln!(out, "Locked:     no (phase: {phase})");
    }
    let dpms_label = if dpms_on { "on" } else { "off" };
    let _ = writeln!(out, "DPMS:       {dpms_label}");
    out.trim_end().to_owned()
}

fn format_dpms_status(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(obj) = data.and_then(Value::as_object) else {
        return fallback_text(message, data, "DPMS status ok");
    };
    let dpms_on = obj.get("dpms_on").and_then(Value::as_bool).unwrap_or(true);
    let state_label = if dpms_on { "on" } else { "off" };
    if let Some(output) = obj
        .get("output")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        format!("DPMS:       {state_label} (output: {output})")
    } else {
        format!("DPMS:       {state_label}")
    }
}

fn format_input_status(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(snapshot) = data.and_then(|v| {
        let obj = v.as_object()?;
        if !["keyboard", "cursor", "devices"]
            .iter()
            .any(|key| obj.contains_key(*key))
        {
            return None;
        }
        serde_json::from_value::<InputSnapshot>(v.clone()).ok()
    }) else {
        return fallback_text(message, data, "Input status ok");
    };

    let mut out = String::new();
    let kb = &snapshot.keyboard;
    let active_label = format_keyboard_active_label(kb);
    if kb.layouts.is_empty() {
        let _ = writeln!(out, "Keyboard:   {active_label}");
    } else {
        let badges: Vec<&str> = kb
            .layouts
            .iter()
            .map(|entry| {
                let short = entry.short_code.trim();
                if !short.is_empty() {
                    short
                } else {
                    non_empty_or(&entry.code, "-")
                }
            })
            .collect();
        let _ = writeln!(
            out,
            "Keyboard:   {active_label} (index {}; layouts: {})",
            kb.active_index,
            badges.join(", ")
        );
    }

    let _ = writeln!(
        out,
        "Repeat:     {}",
        format_repeat_summary(kb.repeat_delay, kb.repeat_rate)
    );
    if !kb.model.trim().is_empty() {
        let _ = writeln!(out, "Model:      {}", kb.model.trim());
    }
    if !kb.options.trim().is_empty() {
        let _ = writeln!(out, "Options:    {}", kb.options.trim());
    }

    let cursor_theme = non_empty_or(&snapshot.cursor.theme, "default");
    let _ = writeln!(
        out,
        "Cursor:     {cursor_theme} ({}px)",
        snapshot.cursor.size
    );
    let _ = writeln!(out, "Devices:    {}", snapshot.devices.len());
    if !snapshot.devices.is_empty() {
        append_indented(&mut out, &render_input_devices_table(&snapshot.devices));
    }

    out.trim_end().to_owned()
}

fn format_input_devices(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(devices) = extract_input_devices(data) else {
        return fallback_text(message, data, "No input devices detected.");
    };
    if devices.is_empty() {
        return "No input devices detected.".to_owned();
    }
    render_input_devices_table(&devices)
}

fn format_input_layout_get(message: Option<&str>, data: Option<&Value>) -> String {
    if let Some(kb) = extract_keyboard_layout_snapshot(data) {
        let mut out = String::new();
        let active_label = format_keyboard_active_label(&kb);
        let _ = writeln!(
            out,
            "Active:     {active_label} (index {})",
            kb.active_index
        );
        let _ = writeln!(
            out,
            "Repeat:     {}",
            format_repeat_summary(kb.repeat_delay, kb.repeat_rate)
        );
        if !kb.model.trim().is_empty() {
            let _ = writeln!(out, "Model:      {}", kb.model.trim());
        }
        if !kb.options.trim().is_empty() {
            let _ = writeln!(out, "Options:    {}", kb.options.trim());
        }
        if !kb.layouts.is_empty() {
            let _ = writeln!(out, "Layouts:    {}", kb.layouts.len());
            let rows: Vec<Vec<String>> = kb
                .layouts
                .iter()
                .map(|entry| {
                    let state = if entry.index == kb.active_index {
                        "active"
                    } else {
                        "-"
                    };
                    vec![
                        entry.index.to_string(),
                        non_empty_or(&entry.code, "-").to_owned(),
                        non_empty_or(&entry.variant, "-").to_owned(),
                        non_empty_or(&entry.short_code, "-").to_owned(),
                        non_empty_or(&entry.name, "-").to_owned(),
                        state.to_owned(),
                    ]
                })
                .collect();
            append_indented(
                &mut out,
                &format_table(
                    &["INDEX", "CODE", "VARIANT", "SHORT", "NAME", "STATE"],
                    &rows,
                ),
            );
        }
        return out.trim_end().to_owned();
    }

    if let Some(s) = data
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return s.trim().to_owned();
    }

    fallback_text(message, data, "unknown")
}

fn format_input_layout_change(
    request: &ControlRequest,
    message: Option<&str>,
    data: Option<&Value>,
) -> String {
    if let Some(msg) = message.filter(|m| !m.trim().is_empty()) {
        return msg.trim().to_owned();
    }
    if let Some(kb) = extract_keyboard_layout_snapshot(data) {
        let active_label = format_keyboard_active_label(&kb);
        return format!("Active layout: {active_label} (index {})", kb.active_index);
    }
    format_action_confirmation(request, message, data)
}

fn format_keyboard_active_label(kb: &KeyboardLayoutSnapshot) -> String {
    let name = kb.active_name.trim();
    let short = kb.active_short_code.trim();
    match (name.is_empty(), short.is_empty()) {
        (false, false) => format!("{name} [{short}]"),
        (false, true) => name.to_owned(),
        (true, false) => short.to_owned(),
        (true, true) => "unknown".to_owned(),
    }
}

fn format_repeat_summary(delay_ms: i32, rate_cps: i32) -> String {
    if rate_cps <= 0 {
        format!("{delay_ms}ms delay, repeat disabled")
    } else {
        format!("{delay_ms}ms delay, {rate_cps} cps")
    }
}

fn render_input_devices_table(devices: &[InputDeviceSummary]) -> String {
    let rows: Vec<Vec<String>> = devices
        .iter()
        .map(|dev| {
            let vid_pid = if dev.vendor_id == 0 && dev.product_id == 0 {
                "-".to_owned()
            } else {
                format!("{:04x}:{:04x}", dev.vendor_id, dev.product_id)
            };
            let output = dev
                .mapped_output
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("-");
            vec![
                non_empty_or(&dev.sysname, "-").to_owned(),
                non_empty_or(&dev.kind, "-").to_owned(),
                non_empty_or(&dev.name, "-").to_owned(),
                vid_pid,
                output.to_owned(),
            ]
        })
        .collect();
    format_table(&["SYSNAME", "KIND", "NAME", "VID:PID", "OUTPUT"], &rows)
}

fn extract_input_devices(data: Option<&Value>) -> Option<Vec<InputDeviceSummary>> {
    let value = data?;
    if let Ok(list) = serde_json::from_value::<Vec<InputDeviceSummary>>(value.clone()) {
        return Some(list);
    }
    let nested = value.get("devices")?;
    serde_json::from_value::<Vec<InputDeviceSummary>>(nested.clone()).ok()
}

fn extract_keyboard_layout_snapshot(data: Option<&Value>) -> Option<KeyboardLayoutSnapshot> {
    let value = data?;
    let target = value.get("keyboard").unwrap_or(value);
    let obj = target.as_object()?;
    let looks_like_keyboard = [
        "active_index",
        "active_name",
        "active_short_code",
        "layouts",
        "repeat_delay",
        "repeat_rate",
    ]
    .iter()
    .any(|key| obj.contains_key(*key));
    if !looks_like_keyboard {
        return None;
    }
    serde_json::from_value::<KeyboardLayoutSnapshot>(target.clone()).ok()
}

fn format_focused_window(focused_id: Option<u64>, windows: &[WindowSummary]) -> String {
    let Some(id) = focused_id else {
        return "none".to_owned();
    };

    if let Some(win) = windows.iter().find(|w| w.id == id) {
        let app = win.app_id.trim();
        let title = win.title.trim();
        return match (app.is_empty(), title.is_empty()) {
            (false, false) => format!("{id} ({app} - {title})"),
            (false, true) => format!("{id} ({app})"),
            (true, false) => format!("{id} ({title})"),
            (true, true) => id.to_string(),
        };
    }

    id.to_string()
}

fn render_outputs_table(outputs: &[OutputSummary]) -> String {
    let rows: Vec<Vec<String>> = outputs
        .iter()
        .map(|o| {
            let mode = if o.refresh_mhz > 0 {
                format!(
                    "{}x{} @ {:.2}Hz",
                    o.width,
                    o.height,
                    f64::from(o.refresh_mhz) / 1000.0
                )
            } else {
                format!("{}x{}", o.width, o.height)
            };
            let scale = format!("{:.2}x", f64::from(o.scale_120) / 120.0);
            let focus = if o.focused { "*" } else { "-" };
            vec![o.name.clone(), mode, scale, focus.to_owned()]
        })
        .collect();
    format_table(&["NAME", "MODE", "SCALE", "FOCUS"], &rows)
}

fn render_workspaces_table(workspaces: &[WorkspaceSnapshot]) -> String {
    let rows: Vec<Vec<String>> = workspaces
        .iter()
        .map(|ws| {
            let mut flags = Vec::new();
            if ws.active {
                flags.push("active");
            }
            if ws.urgent {
                flags.push("urgent");
            }
            let state = if flags.is_empty() {
                "-".to_owned()
            } else {
                flags.join(",")
            };
            vec![
                ws.id.to_string(),
                non_empty_or(&ws.name, "-").to_owned(),
                non_empty_or(&ws.layout_id, "-").to_owned(),
                ws.window_count.to_string(),
                state,
            ]
        })
        .collect();
    format_table(&["ID", "NAME", "LAYOUT", "WINDOWS", "STATE"], &rows)
}

fn format_stash_indicator(suspend_state: &str) -> &'static str {
    match suspend_state {
        "process_frozen" => "[stashed: frozen]",
        "wayland_suspended" => "[stashed: suspended]",
        _ => "[stashed: active]",
    }
}

fn render_windows_table(windows: &[WindowSummary]) -> String {
    let rows: Vec<Vec<String>> = windows
        .iter()
        .map(|w| {
            let mut flags = Vec::new();
            if w.focused {
                flags.push("focused");
            }
            if w.floating {
                flags.push("floating");
            }
            if w.fullscreen {
                flags.push("fullscreen");
            }
            if w.stashed {
                flags.push(format_stash_indicator(&w.suspend_state));
            }
            let state = if flags.is_empty() {
                "-".to_owned()
            } else {
                flags.join(",")
            };
            vec![
                w.id.to_string(),
                w.workspace_id.to_string(),
                non_empty_or(&w.app_id, "-").to_owned(),
                state,
                non_empty_or(&w.title, "-").to_owned(),
            ]
        })
        .collect();
    format_table(&["ID", "WS", "APP_ID", "STATE", "TITLE"], &rows)
}

fn render_panels_table(panels: &[PanelSummary]) -> String {
    let rows: Vec<Vec<String>> = panels
        .iter()
        .map(|p| {
            let output = p
                .output_name
                .as_deref()
                .filter(|o| !o.trim().is_empty())
                .unwrap_or("-");
            let visible = if p.visible { "yes" } else { "no" };
            let size = format!("{}x{}", p.width, p.height);
            vec![
                p.panel_id.clone(),
                p.role.clone(),
                p.layer.clone(),
                output.to_owned(),
                visible.to_owned(),
                size,
            ]
        })
        .collect();
    format_table(&["ID", "ROLE", "LAYER", "OUTPUT", "VISIBLE", "SIZE"], &rows)
}

fn extract_windows(data: Option<&Value>) -> Option<Vec<WindowSummary>> {
    let value = data?;
    if let Ok(list) = serde_json::from_value::<Vec<WindowSummary>>(value.clone()) {
        return Some(list);
    }
    let nested = value.get("windows")?;
    serde_json::from_value::<Vec<WindowSummary>>(nested.clone()).ok()
}

fn extract_panels(data: Option<&Value>) -> Option<Vec<PanelSummary>> {
    let value = data?;
    if let Ok(list) = serde_json::from_value::<Vec<PanelSummary>>(value.clone()) {
        return Some(list);
    }
    let nested = value.get("panels")?;
    serde_json::from_value::<Vec<PanelSummary>>(nested.clone()).ok()
}

fn extract_layouts(data: Option<&Value>) -> Option<(Vec<String>, Option<String>)> {
    let value = data?;
    if let Ok(list) = serde_json::from_value::<Vec<String>>(value.clone()) {
        return Some((list, None));
    }
    let obj = value.as_object()?;
    let list_val = obj
        .get("layouts")
        .or_else(|| obj.get("available_layouts"))?;
    let list = serde_json::from_value::<Vec<String>>(list_val.clone()).ok()?;
    let active = obj
        .get("active")
        .or_else(|| obj.get("active_layout"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    Some((list, active))
}

fn fallback_text(message: Option<&str>, data: Option<&Value>, default_text: &str) -> String {
    if let Some(msg) = message.filter(|m| !m.trim().is_empty()) {
        return msg.trim().to_owned();
    }
    if let Some(val) = data
        && let Ok(pretty) = serde_json::to_string_pretty(val)
    {
        return pretty;
    }
    default_text.to_owned()
}

fn non_empty_or<'a>(raw: &'a str, fallback: &'a str) -> &'a str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        fallback
    } else {
        trimmed
    }
}

fn append_indented(out: &mut String, block: &str) {
    for line in block.lines() {
        let _ = writeln!(out, "  {line}");
    }
}

/// Renders an aligned plain-text table with 2-space column gutters and no trailing whitespace.
fn format_table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let cols = headers.len();
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (idx, cell) in row.iter().take(cols).enumerate() {
            widths[idx] = widths[idx].max(cell.chars().count());
        }
    }

    let mut out = String::new();
    append_table_row(&mut out, headers.iter().copied(), &widths);
    for row in rows {
        out.push('\n');
        append_table_row(&mut out, row.iter().map(String::as_str), &widths);
    }
    out
}

fn append_table_row<'a>(out: &mut String, cells: impl Iterator<Item = &'a str>, widths: &[usize]) {
    let last_idx = widths.len().saturating_sub(1);
    for (idx, cell) in cells.take(widths.len()).enumerate() {
        if idx > 0 {
            out.push_str("  ");
        }
        out.push_str(cell);
        if idx < last_idx {
            let pad = widths[idx].saturating_sub(cell.chars().count());
            for _ in 0..pad {
                out.push(' ');
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn sample_snapshot() -> CompositorSnapshot {
        CompositorSnapshot {
            wayland_display: "wayland-1".to_owned(),
            xwayland_display: None,
            active_workspace: 2,
            active_layout: "master".to_owned(),
            available_layouts: vec!["master".to_owned(), "dwindle".to_owned()],
            focused_window_id: Some(1001),
            shell_connected: true,
            theme_name: "kylver-dark".to_owned(),
            roundness_percent: 120,
            workspaces: vec![
                WorkspaceSnapshot {
                    id: 1,
                    name: "1".to_owned(),
                    layout_id: "master".to_owned(),
                    window_count: 0,
                    active: false,
                    urgent: false,
                },
                WorkspaceSnapshot {
                    id: 2,
                    name: "2".to_owned(),
                    layout_id: "master".to_owned(),
                    window_count: 1,
                    active: true,
                    urgent: false,
                },
            ],
            windows: vec![WindowSummary {
                id: 1001,
                app_id: "foot".to_owned(),
                title: "Terminal".to_owned(),
                workspace_id: 2,
                focused: true,
                floating: false,
                fullscreen: false,
                maximized: false,
                urgent: false,
                geometry: [12, 42, 1260, 1386],
                ..WindowSummary::default()
            }],
            outputs: vec![OutputSummary {
                name: "DP-1".to_owned(),
                width: 2560,
                height: 1440,
                refresh_mhz: 240_000,
                scale_120: 120,
                focused: true,
                ..OutputSummary::default()
            }],
            panels: vec![PanelSummary {
                panel_id: "bar:DP-1".to_owned(),
                role: "bar".to_owned(),
                layer: "bar".to_owned(),
                output_name: Some("DP-1".to_owned()),
                visible: true,
                width: 2560,
                height: 30,
            }],
            capture: CaptureStatusSnapshot::default(),
            overview: None,
            compositor_fps: 240,
            compositor_cpu_tenths: 45,
            ..CompositorSnapshot::default()
        }
    }

    #[test]
    fn formats_status_snapshot_for_humans_and_json() {
        let snapshot = sample_snapshot();
        let resp = ControlResponse::ok_data(
            "status",
            serde_json::to_value(&snapshot).expect("serialize snapshot"),
        );

        let human = format_response(&ControlRequest::Status, &resp, false).expect("human status");
        assert!(human.contains("Display:    wayland-1"));
        assert!(human.contains("Workspace:  2 (layout: master)"));
        assert!(human.contains("Layouts:    master, dwindle"));
        assert!(human.contains("Focused:    1001 (foot - Terminal)"));
        assert!(human.contains("Shell:      connected (1 panel)"));
        assert!(human.contains("Theme:      kylver-dark (roundness: 120%)"));
        assert!(human.contains("DP-1"));
        assert!(human.contains("2560x1440 @ 240.00Hz"));
        assert!(human.contains("bar:DP-1"));

        let json_out = format_response(&ControlRequest::Status, &resp, true).expect("json status");
        let decoded: ControlResponse =
            serde_json::from_str(&json_out).expect("round-trip JSON response");
        assert_eq!(decoded, resp);
    }

    #[test]
    fn formats_window_layout_and_shell_tables() {
        let windows = vec![
            WindowSummary {
                id: 10,
                app_id: "foot".to_owned(),
                title: "Shell".to_owned(),
                workspace_id: 1,
                focused: true,
                floating: false,
                fullscreen: false,
                maximized: false,
                urgent: false,
                geometry: [0, 0, 800, 600],
                ..WindowSummary::default()
            },
            WindowSummary {
                id: 22,
                app_id: "firefox".to_owned(),
                title: "Docs".to_owned(),
                workspace_id: 2,
                focused: false,
                floating: true,
                fullscreen: false,
                maximized: false,
                urgent: false,
                geometry: [100, 100, 900, 700],
                ..WindowSummary::default()
            },
        ];
        let win_resp = ControlResponse::ok_data(
            "windows",
            serde_json::to_value(&windows).expect("serialize windows"),
        );
        let win_table =
            format_response(&ControlRequest::WindowList, &win_resp, false).expect("window table");
        assert!(win_table.starts_with("ID  WS  APP_ID   STATE     TITLE\n"));
        assert!(win_table.contains("10  1   foot     focused   Shell"));
        assert!(win_table.contains("22  2   firefox  floating  Docs"));

        let empty_win = ControlResponse::ok_data("windows", json!([]));
        assert_eq!(
            format_response(&ControlRequest::WindowList, &empty_win, false).expect("empty windows"),
            "No open windows."
        );

        let layout_resp = ControlResponse::ok_data(
            "layouts",
            json!({ "layouts": ["master", "dwindle", "floating"], "active": "dwindle" }),
        );
        let layout_table =
            format_response(&ControlRequest::LayoutList, &layout_resp, false).expect("layout list");
        assert!(layout_table.contains("LAYOUT    STATE"));
        assert!(layout_table.contains("dwindle   active"));

        let panels = vec![PanelSummary {
            panel_id: "launcher".to_owned(),
            role: "launcher".to_owned(),
            layer: "overlay".to_owned(),
            output_name: None,
            visible: false,
            width: 640,
            height: 520,
        }];
        let shell_resp = ControlResponse::ok_data("panels", json!({ "panels": panels }));
        let shell_table =
            format_response(&ControlRequest::ShellList, &shell_resp, false).expect("shell list");
        assert!(shell_table.contains("ID        ROLE      LAYER    OUTPUT  VISIBLE  SIZE"));
        assert!(shell_table.contains("launcher  launcher  overlay  -       no       640x520"));
    }

    #[test]
    fn formats_theme_get_from_tokens_and_summary() {
        let tokens = kylver_tokens::tokyo_night();
        let req = ControlRequest::Theme {
            command: ThemeCommand::Get,
        };
        let resp = ControlResponse::ok_data(
            "theme",
            json!({
                "active_preset": "tokyo-night",
                "revision": 4,
                "tokens": tokens,
            }),
        );
        let rendered = format_response(&req, &resp, false).expect("theme get");
        assert!(rendered.contains("Theme:       tokyo-night (dark)"));
        assert!(rendered.contains("Revision:    4"));
        assert!(rendered.contains("Roundness:   100% (1.00x, base radius"));
        assert!(rendered.contains("Surfaces:"));
        assert!(rendered.contains("Typography:"));

        let direct_resp = ControlResponse::ok_data(
            "theme",
            serde_json::to_value(&tokens).expect("serialize tokens directly"),
        );
        let rendered_direct = format_response(&req, &direct_resp, false).expect("direct theme");
        assert!(rendered_direct.contains("Theme:       tokyo-night (dark)"));
        assert!(rendered_direct.contains("Glass:       frosted"));

        let summary_resp = ControlResponse::ok_data(
            "theme",
            json!({ "name": "nord", "is_light": false, "roundness_percent": 150 }),
        );
        let rendered_summary = format_response(&req, &summary_resp, false).expect("theme summary");
        assert!(rendered_summary.contains("Theme:       nord (dark)"));
        assert!(rendered_summary.contains("Roundness:   150% (1.50x)"));
    }

    #[test]
    fn formats_action_confirmations_and_errors() {
        let ping_resp = ControlResponse::ok("pong");
        assert_eq!(
            format_response(&ControlRequest::Ping, &ping_resp, false).expect("ping"),
            "pong"
        );

        let empty_msg = ControlResponse::Ok {
            message: None,
            data: None,
        };
        assert_eq!(
            format_response(
                &ControlRequest::SwitchWorkspace { id: 5 },
                &empty_msg,
                false
            )
            .expect("workspace confirmation"),
            "Switched to workspace 5"
        );

        let err_resp = ControlResponse::err("unknown layout `grid`");
        assert_eq!(
            format_error_response(&err_resp, false),
            "error: unknown layout `grid`"
        );
        let err_json = format_error_response(&err_resp, true);
        let parsed: ControlResponse =
            serde_json::from_str(&err_json).expect("valid error response JSON");
        assert_eq!(parsed, err_resp);
    }

    #[test]
    fn formats_overview_status_and_layout_command_confirmations() {
        let mut snapshot = sample_snapshot();
        snapshot.overview = Some(kylver_protocol::ipc::OverviewSnapshot {
            active: true,
            workspace: 2,
            selected_window_id: Some(1001),
            window_ids: vec![1001, 1002],
            filter_query: String::new(),
            total_window_count: 2,
            ..kylver_protocol::ipc::OverviewSnapshot::default()
        });
        let resp = ControlResponse::ok_data(
            "status",
            serde_json::to_value(&snapshot).expect("serialize snapshot"),
        );
        let human = format_response(&ControlRequest::Status, &resp, false).expect("human status");
        assert!(human.contains("Overview:   active (workspace 2, 2 windows, selected: 1001)"));
        assert!(!human.contains("filter:"));

        // Filtered overview status includes filter query and match/total counts.
        snapshot.overview = Some(kylver_protocol::ipc::OverviewSnapshot {
            active: true,
            workspace: 2,
            selected_window_id: Some(1001),
            window_ids: vec![1001, 1002],
            filter_query: "fire".to_owned(),
            total_window_count: 7,
            ..kylver_protocol::ipc::OverviewSnapshot::default()
        });
        let filtered_resp = ControlResponse::ok_data(
            "status",
            serde_json::to_value(&snapshot).expect("serialize filtered snapshot"),
        );
        let filtered_human = format_response(&ControlRequest::Status, &filtered_resp, false)
            .expect("filtered human status");
        assert!(filtered_human.contains(
            "Overview:   active (workspace 2, 2 windows, selected: 1001, filter: \"fire\" (2/7))"
        ));

        // Zero-match filtered overview status shows 0/N and selected: none.
        snapshot.overview = Some(kylver_protocol::ipc::OverviewSnapshot {
            active: true,
            workspace: 2,
            selected_window_id: None,
            window_ids: Vec::new(),
            filter_query: "zzz".to_owned(),
            total_window_count: 7,
            ..kylver_protocol::ipc::OverviewSnapshot::default()
        });
        let zero_match_resp = ControlResponse::ok_data(
            "status",
            serde_json::to_value(&snapshot).expect("serialize zero-match snapshot"),
        );
        let zero_match_human = format_response(&ControlRequest::Status, &zero_match_resp, false)
            .expect("zero-match human status");
        assert!(zero_match_human.contains(
            "Overview:   active (workspace 2, 0 windows, selected: none, filter: \"zzz\" (0/7))"
        ));

        // Legacy filtered snapshot with omitted/zero total_window_count clamps denominator to matched count.
        snapshot.overview = Some(kylver_protocol::ipc::OverviewSnapshot {
            active: true,
            workspace: 2,
            selected_window_id: Some(1001),
            window_ids: vec![1001, 1002],
            filter_query: "code oss".to_owned(),
            total_window_count: 0,
            ..kylver_protocol::ipc::OverviewSnapshot::default()
        });
        let legacy_total_resp = ControlResponse::ok_data(
            "status",
            serde_json::to_value(&snapshot).expect("serialize legacy-total snapshot"),
        );
        let legacy_total_human =
            format_response(&ControlRequest::Status, &legacy_total_resp, false)
                .expect("legacy-total human status");
        assert!(legacy_total_human.contains(
            "Overview:   active (workspace 2, 2 windows, selected: 1001, filter: \"code oss\" (2/2))"
        ));

        // Embedded quotes, spaces, and newlines in filter_query are safely escaped.
        snapshot.overview = Some(kylver_protocol::ipc::OverviewSnapshot {
            active: true,
            workspace: 2,
            selected_window_id: Some(1001),
            window_ids: vec![1001],
            filter_query: "my \"app\"\nline2".to_owned(),
            total_window_count: 4,
            ..kylver_protocol::ipc::OverviewSnapshot::default()
        });
        let escaped_resp = ControlResponse::ok_data(
            "status",
            serde_json::to_value(&snapshot).expect("serialize escaped filter snapshot"),
        );
        let escaped_human = format_response(&ControlRequest::Status, &escaped_resp, false)
            .expect("escaped filter human status");
        assert!(escaped_human.contains(
            "Overview:   active (workspace 2, 1 windows, selected: 1001, filter: \"my \\\"app\\\"\\nline2\" (1/4))"
        ));

        let empty_ok = ControlResponse::Ok {
            message: None,
            data: None,
        };
        assert_eq!(
            format_response(
                &ControlRequest::Overview {
                    action: OverviewAction::Toggle,
                },
                &empty_ok,
                false
            )
            .expect("overview toggle"),
            "Toggled overview"
        );
        assert_eq!(
            format_response(
                &ControlRequest::Overview {
                    action: OverviewAction::Close { confirm: false },
                },
                &empty_ok,
                false
            )
            .expect("overview cancel"),
            "Overview cancelled"
        );
        assert_eq!(
            format_response(
                &ControlRequest::Overview {
                    action: OverviewAction::SetFilter {
                        query: "firefox".to_owned(),
                    },
                },
                &empty_ok,
                false
            )
            .expect("overview set filter"),
            "Overview filter set to \"firefox\""
        );
        assert_eq!(
            format_response(
                &ControlRequest::Overview {
                    action: OverviewAction::SetFilter {
                        query: "my \"app\"\nline2".to_owned(),
                    },
                },
                &empty_ok,
                false
            )
            .expect("overview set filter escaped"),
            "Overview filter set to \"my \\\"app\\\"\\nline2\""
        );
        assert_eq!(
            format_response(
                &ControlRequest::Overview {
                    action: OverviewAction::SetFilter {
                        query: String::new(),
                    },
                },
                &empty_ok,
                false
            )
            .expect("overview clear filter"),
            "Cleared overview filter"
        );
        assert_eq!(
            format_response(
                &ControlRequest::LayoutCommand {
                    command: "center_column".to_owned(),
                    args: std::collections::BTreeMap::new(),
                },
                &empty_ok,
                false
            )
            .expect("layout command"),
            "Dispatched layout command center_column"
        );
        assert_eq!(
            format_response(&ControlRequest::Settings { page: None }, &empty_ok, false)
                .expect("settings bare"),
            "Opened settings"
        );
        assert_eq!(
            format_response(
                &ControlRequest::Settings {
                    page: Some("notifications".to_owned()),
                },
                &empty_ok,
                false
            )
            .expect("settings notifications"),
            "Opened settings (notifications)"
        );
        assert_eq!(
            format_response(&ControlRequest::WorkflowReload, &empty_ok, false)
                .expect("workflow reload"),
            "Workflows reloaded"
        );
        assert_eq!(
            format_response(&ControlRequest::ShellRestart, &empty_ok, false)
                .expect("shell restart default"),
            "Shell restarted"
        );
        assert_eq!(
            format_response(
                &ControlRequest::ShellRestart,
                &ControlResponse::ok("kylver-shell restarted"),
                false
            )
            .expect("shell restart server message"),
            "kylver-shell restarted"
        );
    }

    #[test]
    fn formats_doctor_report_human_and_json() {
        use crate::doctor::DoctorCheck;

        let report = DoctorReport::from_checks(vec![
            DoctorCheck {
                id: "binaries.required",
                category: "binaries",
                status: CheckStatus::Pass,
                summary: "All 4 required Kylver binaries found and executable".to_owned(),
                detail: Some("kylver=/usr/bin/kylver".to_owned()),
                remediation: None,
            },
            DoctorCheck {
                id: "systemd_dbus.compositor_service",
                category: "systemd_dbus",
                status: CheckStatus::Warn,
                summary: "kylver.service omits --external-shell".to_owned(),
                detail: Some("double-spawn risk".to_owned()),
                remediation: Some("Add --external-shell to ExecStart=".to_owned()),
            },
        ]);

        let human = format_doctor_report(&report, false).expect("human doctor report");
        assert!(human.contains("Kylver Doctor: WARN (1 pass, 1 warn, 0 fail)"));
        assert!(human.contains("[binaries]"));
        assert!(human.contains("PASS  binaries.required"));
        assert!(human.contains("[systemd_dbus]"));
        assert!(human.contains("WARN  systemd_dbus.compositor_service"));
        assert!(human.contains("detail: double-spawn risk"));
        assert!(human.contains("fix:    Add --external-shell to ExecStart="));

        let json_out = format_doctor_report(&report, true).expect("json doctor report");
        let parsed: Value = serde_json::from_str(&json_out).expect("valid doctor json");
        assert_eq!(parsed["overall"], "warn");
        assert_eq!(parsed["checks"][0]["status"], "pass");
        assert_eq!(parsed["checks"][1]["status"], "warn");
        assert_eq!(
            parsed["checks"][1]["remediation"],
            "Add --external-shell to ExecStart="
        );
    }

    #[test]
    fn formats_night_light_status_and_actions() {
        let snap = NightLightSnapshot {
            enabled: true,
            active: true,
            mode: "auto-solar".to_owned(),
            effective_kelvin: 3400,
            target_night_kelvin: 3400,
            hardware_ctm_active: true,
            yielded_outputs: vec!["DP-1".to_owned()],
            next_transition_unix: Some(1_742_500_000),
        };
        let resp = ControlResponse::ok_data(
            "night-light",
            serde_json::to_value(&snap).expect("serialize night light snapshot"),
        );
        let req = ControlRequest::NightLight {
            command: NightLightCommand::Get,
        };
        let human = format_response(&req, &resp, false).expect("human night-light status");
        assert!(human.contains("State:       on (active)"));
        assert!(human.contains("Mode:        auto-solar"));
        assert!(human.contains("Temperature: 3400K (target: 3400K)"));
        assert!(human.contains("Backend:     hardware CTM"));
        assert!(human.contains("Yielded:     DP-1"));
        assert!(human.contains("Next Change: unix 1742500000"));

        let json_out = format_response(&req, &resp, true).expect("json night-light status");
        let parsed: ControlResponse = serde_json::from_str(&json_out).expect("valid json");
        assert_eq!(parsed, resp);

        let empty_ok = ControlResponse::Ok {
            message: None,
            data: None,
        };
        assert_eq!(
            format_response(
                &ControlRequest::NightLight {
                    command: NightLightCommand::On,
                },
                &empty_ok,
                false
            )
            .expect("night-light on"),
            "Night Light enabled"
        );
        assert_eq!(
            format_response(
                &ControlRequest::NightLight {
                    command: NightLightCommand::Off,
                },
                &empty_ok,
                false
            )
            .expect("night-light off"),
            "Night Light disabled"
        );
        assert_eq!(
            format_response(
                &ControlRequest::NightLight {
                    command: NightLightCommand::Toggle,
                },
                &empty_ok,
                false
            )
            .expect("night-light toggle"),
            "Toggled Night Light"
        );
    }

    #[test]
    fn formats_lock_dpms_and_status_session_state() {
        let status_snap = CompositorSnapshot {
            wayland_display: "wayland-2".to_owned(),
            active_workspace: 1,
            active_layout: "master".to_owned(),
            theme_name: "kylver-dark".to_owned(),
            roundness_percent: 100,
            locked: true,
            dpms_on: false,
            ..CompositorSnapshot::default()
        };
        let status_resp = ControlResponse::ok_data(
            "status",
            serde_json::to_value(&status_snap).expect("serialize snapshot"),
        );
        let rendered_status =
            format_response(&ControlRequest::Status, &status_resp, false).expect("format status");
        assert!(rendered_status.contains("Session:    locked (DPMS: off)"));

        let lock_req = ControlRequest::Lock {
            action: LockAction::Status,
        };
        let lock_resp = ControlResponse::ok_data(
            "lock-status",
            json!({
                "locked": true,
                "phase": "locked",
                "secure": true,
                "dpms_on": true,
            }),
        );
        let rendered_lock =
            format_response(&lock_req, &lock_resp, false).expect("format lock status");
        assert!(rendered_lock.contains("Locked:     yes (phase: locked, secure: yes)"));
        assert!(rendered_lock.contains("DPMS:       on"));

        let unlocked_resp = ControlResponse::ok_data(
            "lock-status",
            json!({
                "locked": false,
                "phase": "unlocked",
                "secure": false,
                "dpms_on": true,
            }),
        );
        let rendered_unlocked =
            format_response(&lock_req, &unlocked_resp, false).expect("format unlocked status");
        assert!(rendered_unlocked.contains("Locked:     no (phase: unlocked)"));

        let dpms_req = ControlRequest::Dpms {
            action: DpmsAction::Status,
            output: Some("DP-2".to_owned()),
        };
        let dpms_resp = ControlResponse::ok_data(
            "dpms-status",
            json!({
                "dpms_on": false,
                "output": "DP-2",
            }),
        );
        let rendered_dpms =
            format_response(&dpms_req, &dpms_resp, false).expect("format dpms status");
        assert_eq!(rendered_dpms, "DPMS:       off (output: DP-2)");

        let dpms_global = ControlResponse::ok_data("dpms-status", json!({ "dpms_on": true }));
        let rendered_global = format_response(
            &ControlRequest::Dpms {
                action: DpmsAction::Status,
                output: None,
            },
            &dpms_global,
            false,
        )
        .expect("format global dpms status");
        assert_eq!(rendered_global, "DPMS:       on");
    }

    #[test]
    fn formats_input_status_devices_and_layout_responses() {
        use kylver_protocol::ipc::{CursorSnapshot, XkbLayoutEntry};

        let snapshot = InputSnapshot {
            keyboard: KeyboardLayoutSnapshot {
                active_index: 1,
                active_name: "German".to_owned(),
                active_short_code: "DE".to_owned(),
                layouts: vec![
                    XkbLayoutEntry {
                        index: 0,
                        code: "us".to_owned(),
                        variant: String::new(),
                        name: "English (US)".to_owned(),
                        short_code: "US".to_owned(),
                    },
                    XkbLayoutEntry {
                        index: 1,
                        code: "de".to_owned(),
                        variant: "nodeadkeys".to_owned(),
                        name: "German".to_owned(),
                        short_code: "DE".to_owned(),
                    },
                ],
                model: "pc105".to_owned(),
                options: "grp:win_space_toggle".to_owned(),
                repeat_delay: 250,
                repeat_rate: 35,
            },
            cursor: CursorSnapshot {
                theme: "Adwaita".to_owned(),
                size: 24,
            },
            devices: vec![
                InputDeviceSummary {
                    sysname: "event3".to_owned(),
                    name: "AT Translated Set 2".to_owned(),
                    kind: "keyboard".to_owned(),
                    vendor_id: 0x0001,
                    product_id: 0x0001,
                    tap_supported: false,
                    natural_scroll_supported: false,
                    mapped_output: None,
                },
                InputDeviceSummary {
                    sysname: "event7".to_owned(),
                    name: "ELAN Touchscreen".to_owned(),
                    kind: "touch".to_owned(),
                    vendor_id: 0x04f3,
                    product_id: 0x2a1c,
                    tap_supported: false,
                    natural_scroll_supported: false,
                    mapped_output: Some("eDP-1".to_owned()),
                },
                InputDeviceSummary {
                    sysname: "event9".to_owned(),
                    name: "Virtual Pointer".to_owned(),
                    kind: "pointer".to_owned(),
                    vendor_id: 0,
                    product_id: 0,
                    tap_supported: false,
                    natural_scroll_supported: true,
                    mapped_output: None,
                },
            ],
        };

        let status_req = ControlRequest::Input {
            command: InputCommand::Status,
        };
        let status_resp = ControlResponse::ok_data(
            "input-status",
            serde_json::to_value(&snapshot).expect("serialize input snapshot"),
        );
        let status_human =
            format_response(&status_req, &status_resp, false).expect("human input status");
        assert!(status_human.contains("Keyboard:   German [DE] (index 1; layouts: US, DE)"));
        assert!(status_human.contains("Repeat:     250ms delay, 35 cps"));
        assert!(status_human.contains("Model:      pc105"));
        assert!(status_human.contains("Options:    grp:win_space_toggle"));
        assert!(status_human.contains("Cursor:     Adwaita (24px)"));
        assert!(status_human.contains("Devices:    3"));
        assert!(status_human.contains("SYSNAME  KIND      NAME                 VID:PID    OUTPUT"));
        assert!(status_human.contains("event7   touch     ELAN Touchscreen     04f3:2a1c  eDP-1"));
        assert!(status_human.contains("event9   pointer   Virtual Pointer      -          -"));

        let status_json =
            format_response(&status_req, &status_resp, true).expect("json input status");
        let parsed: ControlResponse = serde_json::from_str(&status_json).expect("valid json");
        assert_eq!(parsed, status_resp);

        // Devices table (both top-level array and wrapped object, plus empty list)
        let devices_req = ControlRequest::Input {
            command: InputCommand::Devices,
        };
        let devices_resp = ControlResponse::ok_data(
            "devices",
            serde_json::to_value(&snapshot.devices).expect("serialize devices"),
        );
        let devices_table =
            format_response(&devices_req, &devices_resp, false).expect("devices table");
        assert!(
            devices_table
                .starts_with("SYSNAME  KIND      NAME                 VID:PID    OUTPUT\n")
        );
        assert!(devices_table.contains("event3   keyboard  AT Translated Set 2  0001:0001  -"));

        let wrapped_devices = ControlResponse::ok_data("devices", json!({ "devices": [] }));
        assert_eq!(
            format_response(&devices_req, &wrapped_devices, false).expect("empty devices"),
            "No input devices detected."
        );

        // Layout get
        let layout_get_req = ControlRequest::Input {
            command: InputCommand::LayoutGet,
        };
        let layout_get_resp = ControlResponse::ok_data(
            "layout",
            serde_json::to_value(&snapshot.keyboard).expect("serialize keyboard snapshot"),
        );
        let layout_human =
            format_response(&layout_get_req, &layout_get_resp, false).expect("layout get");
        assert!(layout_human.contains("Active:     German [DE] (index 1)"));
        assert!(layout_human.contains("Layouts:    2"));
        assert!(layout_human.contains("INDEX  CODE  VARIANT     SHORT  NAME          STATE"));
        assert!(layout_human.contains("1      de    nodeadkeys  DE     German        active"));

        // Layout next without explicit message uses KeyboardLayoutSnapshot data
        let layout_next_req = ControlRequest::Input {
            command: InputCommand::LayoutNext,
        };
        let layout_next_resp = ControlResponse::Ok {
            message: None,
            data: Some(serde_json::to_value(&snapshot.keyboard).expect("serialize keyboard")),
        };
        assert_eq!(
            format_response(&layout_next_req, &layout_next_resp, false).expect("layout next"),
            "Active layout: German [DE] (index 1)"
        );

        // Default confirmations when server omits message and data
        let empty_ok = ControlResponse::Ok {
            message: None,
            data: None,
        };
        assert_eq!(
            format_response(
                &ControlRequest::Input {
                    command: InputCommand::Reload,
                },
                &empty_ok,
                false
            )
            .expect("input reload"),
            "Input configuration reloaded"
        );
        assert_eq!(
            format_response(
                &ControlRequest::Input {
                    command: InputCommand::CursorSet {
                        theme: Some("breeze".to_owned()),
                        size: Some(32),
                    },
                },
                &empty_ok,
                false
            )
            .expect("cursor set"),
            "Cursor settings updated"
        );
    }

    #[test]
    fn formats_stashed_windows_overview_ghost_status_and_stash_confirmations() {
        let windows = vec![
            WindowSummary {
                id: 10,
                app_id: "firefox".to_owned(),
                title: "Docs".to_owned(),
                workspace_id: 1,
                focused: false,
                floating: false,
                fullscreen: false,
                maximized: false,
                urgent: false,
                geometry: [0, 0, 800, 600],
                stashed: true,
                suspend_state: "process_frozen".to_owned(),
            },
            WindowSummary {
                id: 11,
                app_id: "foot".to_owned(),
                title: "Build".to_owned(),
                workspace_id: 1,
                focused: false,
                floating: false,
                fullscreen: false,
                maximized: false,
                urgent: false,
                geometry: [0, 0, 800, 600],
                stashed: true,
                suspend_state: "wayland_suspended".to_owned(),
            },
            WindowSummary {
                id: 12,
                app_id: "spotify".to_owned(),
                title: "Music".to_owned(),
                workspace_id: 2,
                focused: false,
                floating: false,
                fullscreen: false,
                maximized: false,
                urgent: false,
                geometry: [0, 0, 800, 600],
                stashed: true,
                suspend_state: "stashed_exempt".to_owned(),
            },
        ];
        let win_resp = ControlResponse::ok_data(
            "windows",
            serde_json::to_value(&windows).expect("serialize stashed windows"),
        );
        let table =
            format_response(&ControlRequest::WindowList, &win_resp, false).expect("stashed table");
        assert!(table.contains("[stashed: frozen]"));
        assert!(table.contains("[stashed: suspended]"));
        assert!(table.contains("[stashed: active]"));

        // Status with active overview showing ghost apps and stashed count.
        let mut snapshot = sample_snapshot();
        snapshot.overview = Some(kylver_protocol::ipc::OverviewSnapshot {
            active: true,
            workspace: 2,
            selected_window_id: None,
            window_ids: Vec::new(),
            filter_query: "gimp".to_owned(),
            total_window_count: 3,
            ghost_app_ids: vec![
                "org.gimp.GIMP".to_owned(),
                "org.inkscape.Inkscape".to_owned(),
            ],
            selected_ghost_app_id: Some("org.gimp.GIMP".to_owned()),
            scroll_x: 0.0,
            scroll_y: 0.0,
            stashed_window_count: 2,
        });
        let status_resp = ControlResponse::ok_data(
            "status",
            serde_json::to_value(&snapshot).expect("serialize ghost overview snapshot"),
        );
        let status_human =
            format_response(&ControlRequest::Status, &status_resp, false).expect("ghost status");
        assert!(status_human.contains("2 ghosts"));
        assert!(status_human.contains("2 stashed"));
        assert!(status_human.contains("selected: ghost:org.gimp.GIMP"));

        // Default confirmations for StashWindow, UnstashWindow, and OverviewAction::ConfirmPull.
        let empty_ok = ControlResponse::Ok {
            message: None,
            data: None,
        };
        assert_eq!(
            format_response(&ControlRequest::StashWindow { id: None }, &empty_ok, false)
                .expect("stash focused"),
            "Stashed focused window"
        );
        assert_eq!(
            format_response(
                &ControlRequest::StashWindow { id: Some(42) },
                &empty_ok,
                false
            )
            .expect("stash id"),
            "Stashed window 42"
        );
        assert_eq!(
            format_response(
                &ControlRequest::UnstashWindow { id: None },
                &empty_ok,
                false
            )
            .expect("unstash recent"),
            "Unstashed most recent window"
        );
        assert_eq!(
            format_response(
                &ControlRequest::Overview {
                    action: OverviewAction::ConfirmPull,
                },
                &empty_ok,
                false
            )
            .expect("confirm pull"),
            "Overview confirmed and pulled"
        );
    }

    #[test]
    fn formats_sync_list_status_reload_and_set_mode_responses() {
        use kylver_tokens::ThemeTone;

        let snapshot = SyncStatusSnapshot {
            enabled: true,
            auto_sync_on_change: true,
            global_tone: ThemeTone::Darker,
            last_context_hash: Some("sha256:deadbeef".to_owned()),
            targets: vec![
                SyncTargetSummary {
                    id: "kylver.kitty".to_owned(),
                    name: "Kitty Terminal".to_owned(),
                    category: "terminal".to_owned(),
                    source: "bundled".to_owned(),
                    mode: SyncTargetMode::Auto,
                    tone_override: None,
                    effective_tone: ThemeTone::Darker,
                    detected: true,
                    active: true,
                    status: SyncTargetState::Ok,
                    last_run_unix: Some(1_797_200_000),
                    last_error: None,
                    conflict_paths: Vec::new(),
                    owned_file_count: 2,
                },
                SyncTargetSummary {
                    id: "kylver.ghostty".to_owned(),
                    name: "Ghostty".to_owned(),
                    category: "terminal".to_owned(),
                    source: "user".to_owned(),
                    mode: SyncTargetMode::Enabled,
                    tone_override: Some(ThemeTone::Contrast),
                    effective_tone: ThemeTone::Contrast,
                    detected: true,
                    active: true,
                    status: SyncTargetState::Conflict,
                    last_run_unix: Some(1_797_200_000),
                    last_error: None,
                    conflict_paths: vec!["/home/u/.config/ghostty/kylver-theme".to_owned()],
                    owned_file_count: 1,
                },
                SyncTargetSummary {
                    id: "kylver.zed".to_owned(),
                    name: "Zed".to_owned(),
                    category: "editor".to_owned(),
                    source: "bundled".to_owned(),
                    mode: SyncTargetMode::Auto,
                    tone_override: None,
                    effective_tone: ThemeTone::Darker,
                    detected: false,
                    active: false,
                    status: SyncTargetState::Error,
                    last_run_unix: None,
                    last_error: Some("bad json".to_owned()),
                    conflict_paths: Vec::new(),
                    owned_file_count: 0,
                },
            ],
        };
        let resp = ControlResponse::ok_data(
            "ok",
            serde_json::to_value(&snapshot).expect("serialize SyncStatusSnapshot"),
        );

        let list_human = format_response(
            &ControlRequest::Sync {
                command: SyncCommand::List,
            },
            &resp,
            false,
        )
        .expect("format sync list");
        assert!(list_human.contains("ID"));
        assert!(list_human.contains("kylver.kitty"));
        assert!(list_human.contains("contrast (override)"));
        assert!(list_human.contains("1 conflict: /home/u/.config/ghostty/kylver-theme"));
        assert!(list_human.contains("error: bad json"));

        let status_human = format_response(
            &ControlRequest::Sync {
                command: SyncCommand::Status,
            },
            &resp,
            false,
        )
        .expect("format sync status");
        assert!(status_human.contains("Sync:       enabled (auto-sync: on)"));
        assert!(status_human.contains("Tone:       darker"));
        assert!(status_human.contains("Context:    sha256:deadbeef"));
        assert!(status_human.contains("Targets:    3 (2 active, 1 conflict, 1 error)"));
        assert!(status_human.contains("kylver.kitty"));

        let status_json = format_response(
            &ControlRequest::Sync {
                command: SyncCommand::Status,
            },
            &resp,
            true,
        )
        .expect("format sync status json");
        let parsed: ControlResponse = serde_json::from_str(&status_json).expect("valid json");
        assert_eq!(parsed, resp);

        let set_mode_human = format_response(
            &ControlRequest::Sync {
                command: SyncCommand::SetMode {
                    target: "kylver.ghostty".to_owned(),
                    mode: SyncTargetMode::Enabled,
                },
            },
            &resp,
            false,
        )
        .expect("format set mode");
        assert!(set_mode_human.contains(
            "Set kylver.ghostty mode to enabled (detected: yes, active: yes, status: conflict)"
        ));
        assert!(set_mode_human.contains("Conflicts: /home/u/.config/ghostty/kylver-theme"));

        let reload_human = format_response(
            &ControlRequest::Sync {
                command: SyncCommand::Reload,
            },
            &resp,
            false,
        )
        .expect("format reload");
        assert!(reload_human.contains("Reloaded sync plugins (3 targets, 2 active, tone: darker)"));
    }

    #[test]
    fn formats_sync_preview_run_tone_setting_reset_and_revert_responses() {
        use kylver_protocol::ipc::{SyncFileDiff, SyncTargetPreview, SyncToneOverride};
        use kylver_tokens::ThemeTone;

        let preview_report = SyncPreviewReport {
            global_tone: ThemeTone::Contrast,
            targets: vec![
                SyncTargetPreview {
                    target_id: "kylver.kitty".to_owned(),
                    detected: true,
                    active: true,
                    effective_tone: ThemeTone::Contrast,
                    files: vec![
                        SyncFileDiff {
                            path: "/home/u/.config/kitty/kylver-theme.conf".to_owned(),
                            op_kind: "write".to_owned(),
                            changed: true,
                            conflict: true,
                            unified_diff: "--- a\n+++ b\n@@ -1 +1 @@\n-bg #000\n+bg #111\n"
                                .to_owned(),
                        },
                        SyncFileDiff {
                            path: "/home/u/.config/kitty/kitty.conf".to_owned(),
                            op_kind: "managed_block".to_owned(),
                            changed: false,
                            conflict: false,
                            unified_diff: String::new(),
                        },
                    ],
                    gsettings: vec![
                        "org.gnome.desktop.interface color-scheme = 'prefer-dark'".to_owned(),
                    ],
                    reloads: vec!["signal USR1 -> kitty".to_owned()],
                    error: None,
                },
                SyncTargetPreview {
                    target_id: "kylver.foot".to_owned(),
                    detected: true,
                    active: true,
                    effective_tone: ThemeTone::Contrast,
                    files: Vec::new(),
                    gsettings: Vec::new(),
                    reloads: Vec::new(),
                    error: None,
                },
            ],
        };
        let preview_resp = ControlResponse::ok_data(
            "ok",
            serde_json::to_value(&preview_report).expect("serialize preview"),
        );
        let preview_human = format_response(
            &ControlRequest::Sync {
                command: SyncCommand::Preview { target: None },
            },
            &preview_resp,
            false,
        )
        .expect("format preview");
        assert!(preview_human.contains("Global Tone: contrast"));
        assert!(
            preview_human.contains("[kylver.kitty] detected: yes, active: yes, tone: contrast")
        );
        assert!(preview_human.contains("CONFLICT - requires --force"));
        assert!(preview_human.contains("+bg #111"));
        assert!(preview_human.contains("(1 unchanged file)"));
        assert!(preview_human.contains("GSettings:"));
        assert!(preview_human.contains("Reloads:"));
        assert!(preview_human.contains("signal USR1 -> kitty"));
        assert!(preview_human.contains("[kylver.foot]"));
        assert!(preview_human.contains("(no changes)"));

        let run_report = SyncRunReport {
            targets: vec![SyncTargetRunOutcome {
                target_id: "kylver.kitty".to_owned(),
                status: SyncTargetState::Ok,
                files_written: 2,
                files_unchanged: 1,
                gsettings_changed: 0,
                reloads_fired: 1,
                conflicts: Vec::new(),
                error: None,
            }],
        };
        let run_resp = ControlResponse::ok_data(
            "ok",
            serde_json::to_value(&run_report).expect("serialize run report"),
        );
        let run_human = format_response(
            &ControlRequest::Sync {
                command: SyncCommand::Run {
                    target: None,
                    force: false,
                },
            },
            &run_resp,
            false,
        )
        .expect("format run");
        assert!(run_human.contains(
            "Synced 1 target: 2 written, 1 unchanged, 0 gsettings, 1 reload, 0 conflicts, 0 errors"
        ));
        assert!(run_human.contains("kylver.kitty"));

        let tone_human = format_response(
            &ControlRequest::Sync {
                command: SyncCommand::SetTone {
                    target: None,
                    tone: SyncToneOverride::Darker,
                },
            },
            &run_resp,
            false,
        )
        .expect("format set tone");
        assert!(tone_human.contains("Global sync tone set to darker."));
        assert!(tone_human.contains("Synced 1 target"));

        let setting_human = format_response(
            &ControlRequest::Sync {
                command: SyncCommand::SetSetting {
                    target: "kylver.kitty".to_owned(),
                    key: "sync_font".to_owned(),
                    value: json!(false),
                },
            },
            &ControlResponse::ok_data(
                "ok",
                serde_json::to_value(SyncRunReport::default()).expect("empty report"),
            ),
            false,
        )
        .expect("format set setting");
        assert!(setting_human.contains("Updated setting sync_font for kylver.kitty."));
        assert!(setting_human.contains("No active targets reconciled."));

        let reset_human = format_response(
            &ControlRequest::Sync {
                command: SyncCommand::ResetSettings {
                    target: "kylver.kitty".to_owned(),
                },
            },
            &run_resp,
            false,
        )
        .expect("format reset");
        assert!(reset_human.contains("Reset settings for kylver.kitty to defaults."));

        let revert_outcome = SyncTargetRunOutcome {
            target_id: "kylver.kitty".to_owned(),
            status: SyncTargetState::Ok,
            files_written: 2,
            files_unchanged: 0,
            ..SyncTargetRunOutcome::default()
        };
        let revert_human = format_response(
            &ControlRequest::Sync {
                command: SyncCommand::Revert {
                    target: "kylver.kitty".to_owned(),
                },
            },
            &ControlResponse::ok_data(
                "ok",
                serde_json::to_value(&revert_outcome).expect("serialize revert"),
            ),
            false,
        )
        .expect("format revert");
        assert_eq!(
            revert_human,
            "Reverted kylver.kitty: status=ok, 2 restored/removed, 0 unchanged"
        );

        let skipped_revert = SyncTargetRunOutcome {
            target_id: "kylver.zed".to_owned(),
            status: SyncTargetState::Skipped,
            ..SyncTargetRunOutcome::default()
        };
        let skipped_human = format_response(
            &ControlRequest::Sync {
                command: SyncCommand::Revert {
                    target: "kylver.zed".to_owned(),
                },
            },
            &ControlResponse::ok_data(
                "ok",
                serde_json::to_value(&skipped_revert).expect("serialize skipped revert"),
            ),
            false,
        )
        .expect("format skipped revert");
        assert_eq!(
            skipped_human,
            "Nothing to revert for kylver.zed (status: skipped)."
        );
    }

    #[test]
    fn monitor_list_and_get_format_tearing_policy_and_capability() {
        let capable = OutputSummary {
            name: "DP-1".to_owned(),
            width: 2560,
            height: 1440,
            refresh_mhz: 144_000,
            scale_120: 120,
            focused: true,
            tearing: kylver_protocol::ipc::TearingPolicy::Fullscreen,
            async_flip_capable: true,
            ..OutputSummary::default()
        };
        let unsupported = OutputSummary {
            name: "eDP-1".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            tearing: kylver_protocol::ipc::TearingPolicy::Off,
            async_flip_capable: false,
            ..OutputSummary::default()
        };

        let list_out = format_response(
            &ControlRequest::Monitor {
                command: MonitorCommand::List,
            },
            &ControlResponse::ok_data(
                "ok",
                serde_json::to_value(vec![capable.clone(), unsupported.clone()])
                    .expect("serialize outputs"),
            ),
            false,
        )
        .expect("format monitor list");
        assert!(list_out.contains("TEARING"));
        assert!(list_out.contains("fullscreen"));
        assert!(list_out.contains("off (unsupported)"));

        let get_capable = format_response(
            &ControlRequest::Monitor {
                command: MonitorCommand::Get {
                    name: Some("DP-1".to_owned()),
                },
            },
            &ControlResponse::ok_data("ok", serde_json::to_value(&capable).expect("ser")),
            false,
        )
        .expect("format monitor get capable");
        assert!(get_capable.contains("tearing fullscreen"));
        assert!(!get_capable.contains("(unsupported)"));

        let get_unsupported = format_response(
            &ControlRequest::Monitor {
                command: MonitorCommand::Get {
                    name: Some("eDP-1".to_owned()),
                },
            },
            &ControlResponse::ok_data("ok", serde_json::to_value(&unsupported).expect("ser")),
            false,
        )
        .expect("format monitor get unsupported");
        assert!(get_unsupported.contains("tearing off (unsupported)"));
    }
}
