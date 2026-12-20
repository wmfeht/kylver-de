// SPDX-License-Identifier: MIT

//! Per-target file diffs, settings and reloads for a sync preview.

use std::fmt::Write as _;

use kylver_protocol::ipc::{SyncFileDiff, SyncPreviewReport, SyncTargetPreview};
use serde_json::Value;

use super::{fallback_text, object_with_any, pluralize};

pub(super) fn format_sync_preview(message: Option<&str>, data: Option<&Value>) -> String {
    let Some(report) = object_with_any(data, &["targets"])
        .and_then(|v| serde_json::from_value::<SyncPreviewReport>(v.clone()).ok())
    else {
        return fallback_text(message, data, "No active sync targets to preview.");
    };

    let mut out = String::new();
    let _ = writeln!(out, "Global Tone: {}", report.global_tone.as_str());
    if report.targets.is_empty() {
        let _ = writeln!(out, "No active sync targets to preview.");
        return out.trim_end().to_owned();
    }

    for target in &report.targets {
        append_target(&mut out, target);
    }
    out.trim_end().to_owned()
}

fn append_target(out: &mut String, target: &SyncTargetPreview) {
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

    append_files(out, target);
    append_entries(out, "GSettings", &target.gsettings);
    append_entries(out, "Reloads", &target.reloads);
}

fn append_files(out: &mut String, target: &SyncTargetPreview) {
    let mut changed = target.files.iter().filter(|file| file.changed).peekable();
    if changed.peek().is_none() && target.error.is_none() {
        if target.gsettings.is_empty() && target.reloads.is_empty() {
            let _ = writeln!(out, "  (no changes)");
        } else {
            let _ = writeln!(out, "  (no file changes)");
        }
        return;
    }
    let mut unchanged_count = target.files.len();
    for file in changed {
        append_diff(out, file);
        unchanged_count -= 1;
    }

    if unchanged_count > 0 {
        let _ = writeln!(
            out,
            "  ({unchanged_count} unchanged {})",
            pluralize(unchanged_count, "file", "files")
        );
    }
}

fn append_diff(out: &mut String, file: &SyncFileDiff) {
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

fn append_entries(out: &mut String, heading: &str, entries: &[String]) {
    if entries.is_empty() {
        return;
    }
    let _ = writeln!(out, "  {heading}:");
    for entry in entries {
        let _ = writeln!(out, "    - {entry}");
    }
}
