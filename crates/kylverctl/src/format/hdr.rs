// SPDX-License-Identifier: MIT

//! Human-readable formatting and default confirmations for `kylverctl hdr`.

use std::fmt::Write as _;

use kylver_protocol::ipc::{HdrCommand, HdrPresetTarget};
use kylver_tokens::hdr::{
    CaptureHdrConfig, ClearableF32, HdrPreset, OutputHdrConfig, RecordingColorMode,
    ResolvedWindowHdr, ScreenshotColorMode, WindowHdrRule,
};
use serde_json::Value;

use super::table::format_table;
use super::{fallback_text, list_value, non_empty_or};

pub(super) fn default_hdr_confirmation(command: &HdrCommand) -> String {
    match command {
        HdrCommand::Status => "HDR status ok".to_owned(),
        HdrCommand::Reload => "HDR configuration reloaded".to_owned(),
        HdrCommand::Popover { action, .. } => {
            format!("HDR popover action '{}' dispatched", action.as_str())
        }
        HdrCommand::OutputGet { output } => format!("No HDR config found for output {output}"),
        HdrCommand::OutputSet { output, .. } => format!("Updated HDR settings for output {output}"),
        HdrCommand::DefaultsSet { .. } => "Updated global HDR defaults".to_owned(),
        HdrCommand::CaptureGet => "HDR capture config ok".to_owned(),
        HdrCommand::CaptureSet { .. } => "Updated HDR capture settings".to_owned(),
        HdrCommand::WindowGet {
            window_id: Some(id),
        } => format!("HDR profile ok for window {id}"),
        HdrCommand::WindowGet { window_id: None } => "HDR profile ok for focused window".to_owned(),
        HdrCommand::WindowSet {
            window_id: Some(id),
            ..
        } => format!("Updated live HDR override for window {id}"),
        HdrCommand::WindowSet {
            window_id: None, ..
        } => "Updated live HDR override for focused window".to_owned(),
        HdrCommand::WindowSave {
            window_id: Some(id),
            scope,
            ..
        } => format!("Saved HDR {} rule for window {id}", scope.as_str()),
        HdrCommand::WindowSave {
            window_id: None,
            scope,
            ..
        } => format!("Saved HDR {} rule for focused window", scope.as_str()),
        HdrCommand::WindowReset {
            window_id: Some(id),
            delete_saved: true,
        } => format!("Reset HDR override and deleted saved rule for window {id}"),
        HdrCommand::WindowReset {
            window_id: Some(id),
            delete_saved: false,
        } => format!("Reset live HDR override for window {id}"),
        HdrCommand::WindowReset {
            window_id: None,
            delete_saved: true,
        } => "Reset HDR override and deleted saved rule for focused window".to_owned(),
        HdrCommand::WindowReset {
            window_id: None,
            delete_saved: false,
        } => "Reset live HDR override for focused window".to_owned(),
        HdrCommand::RuleList => "No HDR window rules configured.".to_owned(),
        HdrCommand::RuleUpsert { rule } => format!("Saved HDR rule {}", rule.id),
        HdrCommand::RuleDelete { id } => format!("Deleted HDR rule {id}"),
        HdrCommand::PresetList => "No HDR presets available.".to_owned(),
        HdrCommand::PresetApply { target, slug } => match target {
            HdrPresetTarget::Defaults => format!("Applied HDR preset {slug} to defaults"),
            HdrPresetTarget::Output { name } => {
                format!("Applied HDR preset {slug} to output {name}")
            }
            HdrPresetTarget::Window { window_id } => {
                format!("Applied HDR preset {slug} to window {window_id}")
            }
        },
        HdrCommand::SimulateNested { enabled: true } => {
            "Nested simulated HDR preview enabled".to_owned()
        }
        other => calibration_confirmation(other),
    }
}

fn calibration_confirmation(command: &HdrCommand) -> String {
    match command {
        HdrCommand::SimulateNested { enabled: false } => {
            "Nested simulated HDR preview disabled".to_owned()
        }
        HdrCommand::CalibrationStatus { .. } => "HDR calibration status ok".to_owned(),
        HdrCommand::CalibrationReload { .. } => "HDR calibration reloaded".to_owned(),
        HdrCommand::CalibrationPatchSet { output, .. } => {
            format!("Calibration patch set on output {output}")
        }
        HdrCommand::CalibrationPatchClear { output, .. } => {
            format!("Calibration patch cleared on output {output}")
        }
        _ => "HDR command ok".to_owned(),
    }
}

pub(super) fn format_hdr_response(
    command: &HdrCommand,
    message: Option<&str>,
    data: Option<&Value>,
) -> String {
    match command {
        HdrCommand::Status => format_hdr_status(message, data),
        HdrCommand::OutputGet { output } => format_output_get(output, message, data),
        HdrCommand::CaptureGet => format_capture_get(message, data),
        HdrCommand::WindowGet { .. } => format_window_get(message, data),
        HdrCommand::RuleList => format_rule_list(message, data),
        HdrCommand::PresetList => format_preset_list(message, data),
        HdrCommand::CalibrationStatus { .. } => format_calibration_status(message, data),
        HdrCommand::CalibrationReload { .. } => format_calibration_reload(message, data),
        HdrCommand::CalibrationPatchSet { .. } => format_calibration_patch_set(message, data),
        HdrCommand::CalibrationPatchClear { .. } => format_calibration_patch_clear(message, data),
        _ => fallback_text(message, data, &default_hdr_confirmation(command)),
    }
}

fn format_calibration_status(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(data) = data else {
        return fallback_text(message, None, "HDR calibration status ok");
    };
    if let Some(outputs) = data.get("outputs").and_then(Value::as_array) {
        if outputs.is_empty() {
            return "No outputs available for calibration.".to_owned();
        }
        let rows: Vec<Vec<String>> = outputs.iter().map(calibration_status_row).collect();
        return format_table(
            &[
                "OUTPUT", "MODE", "ENABLED", "LUT", "SHAPER", "PATCH", "ERROR",
            ],
            &rows,
        );
    }
    if data.get("output").is_some() {
        return format_single_calibration_status(data);
    }
    fallback_text(message, Some(data), "HDR calibration status ok")
}

fn format_calibration_reload(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(data) = data else {
        return fallback_text(message, None, "HDR calibration reloaded");
    };
    if data.get("outputs").is_some() {
        let mut out = format_calibration_status(message, Some(data));
        if let Some(errors) = data.get("errors").and_then(Value::as_array)
            && !errors.is_empty()
        {
            let _ = write!(out, "\nErrors:");
            for err in errors {
                let text = err.as_str().unwrap_or("unknown error");
                let _ = write!(out, "\n  - {text}");
            }
        }
        return out;
    }
    if data.get("output").is_some() {
        return format_single_calibration_status(data);
    }
    fallback_text(message, Some(data), "HDR calibration reloaded")
}

fn format_single_calibration_status(value: &Value) -> String {
    let output = value.get("output").and_then(Value::as_str).unwrap_or("-");
    let mode = value
        .get("hdr_enabled")
        .and_then(Value::as_bool)
        .map_or("-", |hdr| if hdr { "hdr" } else { "sdr" });
    let enabled = value
        .get("calibration_enabled")
        .and_then(Value::as_bool)
        .map_or("-", |on| if on { "yes" } else { "no" });
    let lut = format_active_lut_cell(value.get("active_lut"));
    let shaper = format_lut_shaper_cell(value.get("active_lut"));
    let patch = format_active_patch_cell(value.get("active_patch"));
    let mut out = format!(
        "Output: {output} (mode {mode}, calibration {enabled}, lut {lut}, shaper {shaper}, patch {patch})"
    );
    if let Some(err) = value
        .get("last_error")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let _ = write!(out, "\nError:  {err}");
    }
    out
}

fn calibration_status_row(value: &Value) -> Vec<String> {
    let output = value
        .get("output")
        .and_then(Value::as_str)
        .unwrap_or("-")
        .to_owned();
    let mode = value
        .get("hdr_enabled")
        .and_then(Value::as_bool)
        .map_or("-", |hdr| if hdr { "hdr" } else { "sdr" })
        .to_owned();
    let enabled = value
        .get("calibration_enabled")
        .and_then(Value::as_bool)
        .map_or("-", |on| if on { "yes" } else { "no" })
        .to_owned();
    let lut = format_active_lut_cell(value.get("active_lut"));
    let shaper = format_lut_shaper_cell(value.get("active_lut"));
    let patch = format_active_patch_cell(value.get("active_patch"));
    let err = value
        .get("last_error")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("-")
        .to_owned();
    vec![output, mode, enabled, lut, shaper, patch, err]
}

fn format_active_lut_cell(lut: Option<&Value>) -> String {
    let Some(lut) = lut.filter(|v| !v.is_null()) else {
        return "none".to_owned();
    };
    let profile = lut
        .get("profile")
        .and_then(Value::as_str)
        .unwrap_or("active");
    let size = lut
        .get("lut_3d_size")
        .and_then(Value::as_u64)
        .map_or_else(String::new, |n| format!(" ({n}^3)"));
    format!("{profile}{size}")
}

fn format_lut_shaper_cell(lut: Option<&Value>) -> String {
    let Some(lut) = lut.filter(|v| !v.is_null()) else {
        return "-".to_owned();
    };
    let mode = lut
        .get("shaper_mode")
        .and_then(Value::as_str)
        .unwrap_or("-");
    let tetra = lut
        .get("tetrahedral")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if tetra {
        format!("{mode} (tetra)")
    } else {
        mode.to_owned()
    }
}

fn format_active_patch_cell(patch: Option<&Value>) -> String {
    let Some(patch) = patch.filter(|v| !v.is_null()) else {
        return "none".to_owned();
    };
    let encoding = patch
        .get("encoding")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let session = patch.get("session_id").and_then(Value::as_u64).unwrap_or(0);
    let rem = patch
        .get("remaining_ms")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    format!("{encoding} s={session} ({rem}ms)")
}

fn format_calibration_patch_set(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(data) = data.filter(|v| v.get("output").is_some()) else {
        return fallback_text(message, data, "Calibration patch set");
    };
    let output = data.get("output").and_then(Value::as_str).unwrap_or("-");
    let encoding = data
        .get("encoding")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let session = data.get("session_id").and_then(Value::as_u64).unwrap_or(0);
    let rev = data.get("revision").and_then(Value::as_u64).unwrap_or(0);
    let rem = data
        .get("remaining_ms")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let lut = data
        .get("apply_calibration_lut")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let rgb = format_rgb_value(data.get("rgb"));
    format!(
        "Patch set on {output}: encoding={encoding}, rgb=[{rgb}], session={session}, rev={rev}, lut={}, remaining={rem}ms",
        if lut { "on" } else { "off" }
    )
}

fn format_calibration_patch_clear(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(data) = data.filter(|v| v.get("output").is_some()) else {
        return fallback_text(message, data, "Calibration patch cleared");
    };
    let output = data.get("output").and_then(Value::as_str).unwrap_or("-");
    let session = data.get("session_id").and_then(Value::as_u64).unwrap_or(0);
    let cleared = data
        .get("cleared")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if cleared {
        format!("Calibration patch cleared on {output} (session {session})")
    } else {
        format!("No active calibration patch cleared on {output} (session {session})")
    }
}

fn format_rgb_value(value: Option<&Value>) -> String {
    let Some(arr) = value.and_then(Value::as_array) else {
        return "-".to_owned();
    };
    let parts: Vec<String> = arr
        .iter()
        .take(3)
        .map(|v| {
            v.as_f64()
                .map_or_else(|| "-".to_owned(), |n| format!("{n:.4}"))
        })
        .collect();
    parts.join(", ")
}

fn format_hdr_status(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(obj) = data.and_then(Value::as_object) else {
        return fallback_text(message, data, "HDR status ok");
    };
    let mut out = String::new();
    append_status_header(&mut out, obj);
    append_status_outputs(&mut out, obj);
    if out.is_empty() {
        return fallback_text(message, data, "HDR status ok");
    }
    out.trim_end().to_owned()
}

fn append_status_header(out: &mut String, obj: &serde_json::Map<String, Value>) {
    if let Some(enabled) = obj.get("simulate_nested").and_then(Value::as_bool) {
        let _ = writeln!(out, "Simulate:   {}", if enabled { "on" } else { "off" });
    }
    if let Some(capture) = obj
        .get("capture")
        .and_then(|v| serde_json::from_value::<CaptureHdrConfig>(v.clone()).ok())
    {
        append_capture_summary(out, &capture);
    }
    if let Some(rules_len) = obj
        .get("window_rules")
        .or_else(|| obj.get("rules"))
        .and_then(Value::as_array)
        .map(Vec::len)
    {
        let _ = writeln!(out, "Rules:      {rules_len}");
    }
}

fn append_status_outputs(out: &mut String, obj: &serde_json::Map<String, Value>) {
    let Some(outputs) = obj.get("outputs").and_then(Value::as_array) else {
        return;
    };
    if outputs.is_empty() {
        return;
    }
    let rows: Vec<Vec<String>> = outputs.iter().map(status_output_row).collect();
    let _ = writeln!(out, "Outputs:");
    let _ = writeln!(
        out,
        "{}",
        format_table(
            &[
                "NAME", "CAPABLE", "ENABLED", "ACTIVE", "PEAK", "BPC", "REVERT"
            ],
            &rows
        )
    );
}

fn status_output_row(value: &Value) -> Vec<String> {
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("-")
        .to_owned();
    let flag = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_bool)
            .map_or("-", |b| if b { "yes" } else { "no" })
            .to_owned()
    };
    let peak = value
        .get("effective_peak_nits")
        .and_then(Value::as_u64)
        .map_or_else(|| "-".to_owned(), |n| format!("{n} nits"));
    let bpc = match value.get("output_bpc") {
        Some(Value::Number(n)) => n
            .as_u64()
            .filter(|&v| v > 0)
            .map_or_else(|| "auto".to_owned(), |v| format!("{v}bpc")),
        Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
        _ => "auto".to_owned(),
    };
    let revert = value
        .get("hdr_revert_remaining_secs")
        .and_then(Value::as_u64)
        .map_or_else(|| "-".to_owned(), |s| format!("{s}s"));
    vec![
        name,
        flag("hdr_capable"),
        flag("hdr_enabled"),
        flag("hdr_active"),
        peak,
        bpc,
        revert,
    ]
}

fn format_output_get(output: &str, message: Option<&str>, data: Option<&Value>) -> String {
    let cfg_val = data.and_then(|v| v.get("config").or(Some(v)));
    let Some(cfg) = cfg_val.and_then(|v| serde_json::from_value::<OutputHdrConfig>(v.clone()).ok())
    else {
        return fallback_text(
            message,
            data,
            &format!("No HDR config found for output {output}"),
        );
    };
    let name = non_empty_or(&cfg.name, output);
    format!(
        "Output: {name} (peak {}, max-fall {}, min {}, cap {}, brightness {:.0}%, desktop-white {:.0} nits, bpc {}, force-capable {})",
        format_clearable(cfg.peak_luminance_nits, " nits"),
        format_clearable(cfg.max_frame_avg_luminance_nits, " nits"),
        format_clearable(cfg.min_luminance_nits, " nits"),
        format_clearable(cfg.output_max_nits_clamp, " nits"),
        cfg.global_hdr_luminance_scale * 100.0,
        cfg.desktop_sdr_white_nits,
        cfg.output_bpc.as_str(),
        if cfg.force_hdr_capable { "yes" } else { "no" },
    )
}

fn format_capture_get(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(cfg) = data.and_then(|v| serde_json::from_value::<CaptureHdrConfig>(v.clone()).ok())
    else {
        return fallback_text(message, data, "HDR capture config ok");
    };
    let mut out = String::new();
    append_capture_summary(&mut out, &cfg);
    out.trim_end().to_owned()
}

fn append_capture_summary(out: &mut String, cfg: &CaptureHdrConfig) {
    let screenshot = match cfg.screenshot_mode {
        ScreenshotColorMode::Both => "both",
        ScreenshotColorMode::SdrOnly => "sdr-only",
        ScreenshotColorMode::HdrOnly => "hdr-only",
    };
    let recording = match cfg.recording_color_mode {
        RecordingColorMode::Sdr => "sdr",
        RecordingColorMode::Hdr10 => "hdr10",
        RecordingColorMode::Auto => "auto",
    };
    let _ = writeln!(
        out,
        "Capture:    screenshots={screenshot}, recording={recording}, tonemap-white={}, bypass-sdr-window={}",
        format_clearable(cfg.sdr_tonemap_white_nits, " nits"),
        cfg.bypass_sdr_to_hdr_on_window_capture,
    );
}

fn format_window_get(message: Option<&str>, data: Option<&Value>) -> String {
    let resolved_val = data.and_then(|v| {
        if let Some(inner) = v.get("resolved_window") {
            Some(inner)
        } else if let Some(inner) = v.get("resolved") {
            Some(inner)
        } else if v.get("output_config").is_some() || v.get("output_name").is_some() {
            None
        } else {
            Some(v)
        }
    });
    let Some(resolved) =
        resolved_val.and_then(|v| serde_json::from_value::<ResolvedWindowHdr>(v.clone()).ok())
    else {
        return fallback_text(message, data, "HDR window profile ok");
    };
    let rule = resolved.matched_rule_id.as_deref().unwrap_or("-");
    format!(
        "Source: {} (rule: {rule}, sdr-white: {:.0} nits, exposure: {:+.2} EV, peak: {:.0} nits, ab-bypass: {})",
        resolved.source.as_str(),
        resolved.sdr.sdr_white_nits,
        resolved.hdr.exposure_ev,
        resolved.effective_peak_nits,
        if resolved.ab_compare_bypass {
            "yes"
        } else {
            "no"
        },
    )
}

fn format_rule_list(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(rules) = list_value(data, "rules")
        .or_else(|| data.and_then(|v| v.get("window_rules")))
        .and_then(|v| serde_json::from_value::<Vec<WindowHdrRule>>(v.clone()).ok())
    else {
        return fallback_text(message, data, "No HDR window rules configured.");
    };
    if rules.is_empty() {
        return "No HDR window rules configured.".to_owned();
    }
    let rows: Vec<Vec<String>> = rules
        .iter()
        .map(|rule| {
            vec![
                rule.id.clone(),
                if rule.enabled { "yes" } else { "no" }.to_owned(),
                rule.matcher.app_id.as_str().to_owned(),
                rule.matcher
                    .title
                    .as_ref()
                    .map_or("-", |t| t.as_str())
                    .to_owned(),
                non_empty_or(&rule.label, "-").to_owned(),
            ]
        })
        .collect();
    format_table(&["ID", "ENABLED", "APP_ID", "TITLE", "LABEL"], &rows)
}

fn format_preset_list(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(presets) = list_value(data, "presets")
        .and_then(|v| serde_json::from_value::<Vec<HdrPreset>>(v.clone()).ok())
    else {
        return fallback_text(message, data, "No HDR presets available.");
    };
    if presets.is_empty() {
        return "No HDR presets available.".to_owned();
    }
    let rows: Vec<Vec<String>> = presets
        .iter()
        .map(|preset| {
            vec![
                preset.slug.clone(),
                preset.label.clone(),
                preset.description.clone(),
            ]
        })
        .collect();
    format_table(&["SLUG", "LABEL", "DESCRIPTION"], &rows)
}

fn format_clearable(value: ClearableF32, unit: &str) -> String {
    match value {
        ClearableF32::Auto => "auto".to_owned(),
        ClearableF32::Value(v) => format!("{v}{unit}"),
    }
}
