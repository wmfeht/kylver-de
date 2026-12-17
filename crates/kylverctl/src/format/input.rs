// SPDX-License-Identifier: MIT

//! Keyboard layout, cursor and input device summaries.

use std::fmt::Write as _;

use kylver_protocol::ipc::{
    ControlRequest, InputDeviceSummary, InputSnapshot, KeyboardLayoutSnapshot, XkbLayoutEntry,
};
use serde_json::Value;

use super::table::{append_section, format_table};
use super::{
    fallback_text, format_action_confirmation, format_list, list_value, non_empty_or,
    object_with_any,
};

pub(super) fn format_input_status(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(snapshot) = object_with_any(data, &["keyboard", "cursor", "devices"])
        .and_then(|v| serde_json::from_value::<InputSnapshot>(v.clone()).ok())
    else {
        return fallback_text(message, data, "Input status ok");
    };
    let mut out = String::new();
    append_keyboard(&mut out, &snapshot.keyboard);
    append_settings(&mut out, &snapshot.keyboard);

    let cursor_theme = non_empty_or(&snapshot.cursor.theme, "default");
    let _ = writeln!(
        out,
        "Cursor:     {cursor_theme} ({}px)",
        snapshot.cursor.size
    );

    append_section(
        &mut out,
        "Devices:",
        &snapshot.devices,
        render_input_devices_table,
    );
    out.trim_end().to_owned()
}

fn append_keyboard(out: &mut String, kb: &KeyboardLayoutSnapshot) {
    let active_label = format_keyboard_active_label(kb);
    if kb.layouts.is_empty() {
        let _ = writeln!(out, "Keyboard:   {active_label}");
    } else {
        let badges: Vec<&str> = kb
            .layouts
            .iter()
            .map(|entry| non_empty_or(&entry.short_code, non_empty_or(&entry.code, "-")))
            .collect();
        let _ = writeln!(
            out,
            "Keyboard:   {active_label} (index {}; layouts: {})",
            kb.active_index,
            badges.join(", ")
        );
    }
}

fn append_settings(out: &mut String, kb: &KeyboardLayoutSnapshot) {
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
}

pub(super) fn format_input_devices(message: Option<&str>, data: Option<&Value>) -> String {
    let items = list_value(data, "devices").and_then(|v| serde_json::from_value(v.clone()).ok());
    format_list(
        items,
        "No input devices detected.",
        render_input_devices_table,
        |empty| fallback_text(message, data, empty),
    )
}

pub(super) fn format_input_layout_get(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(kb) = extract_keyboard_layout_snapshot(data) else {
        return data
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| fallback_text(message, data, "unknown"), str::to_owned);
    };

    let mut out = String::new();
    let active_label = format_keyboard_active_label(&kb);
    let _ = writeln!(
        out,
        "Active:     {active_label} (index {})",
        kb.active_index
    );

    append_settings(&mut out, &kb);
    if !kb.layouts.is_empty() {
        append_section(&mut out, "Layouts:", &kb.layouts, |layouts| {
            render_layouts(layouts, kb.active_index)
        });
    }
    out.trim_end().to_owned()
}

fn render_layouts(layouts: &[XkbLayoutEntry], active_index: u32) -> String {
    let rows: Vec<Vec<String>> = layouts
        .iter()
        .map(|entry| {
            let state = if entry.index == active_index {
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

    format_table(
        &["INDEX", "CODE", "VARIANT", "SHORT", "NAME", "STATE"],
        &rows,
    )
}

pub(super) fn format_input_layout_change(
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

fn extract_keyboard_layout_snapshot(data: Option<&Value>) -> Option<KeyboardLayoutSnapshot> {
    let value = data?;
    let target = value.get("keyboard").unwrap_or(value);

    let keys = [
        "active_index",
        "active_name",
        "active_short_code",
        "layouts",
        "repeat_delay",
        "repeat_rate",
    ];
    let target = object_with_any(Some(target), &keys)?;
    serde_json::from_value(target.clone()).ok()
}
