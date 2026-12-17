// SPDX-License-Identifier: MIT

//! Monitor configuration and capabilities.

use kylver_protocol::ipc::OutputSummary;
use serde_json::Value;

use super::{fallback_text, table::format_table};

pub(super) fn format_monitor_list(message: Option<&str>, data: Option<&Value>) -> String {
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
                tearing_label(out),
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

pub(super) fn format_monitor_get(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(out) = data.and_then(|v| serde_json::from_value::<OutputSummary>(v.clone()).ok())
    else {
        return fallback_text(message, data, "No monitor found.");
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
        tearing_label(&out),
        out.available_modes.len(),
    )
}

fn tearing_label(out: &OutputSummary) -> String {
    if out.async_flip_capable {
        out.tearing.as_str().to_owned()
    } else {
        format!("{} (unsupported)", out.tearing.as_str())
    }
}
