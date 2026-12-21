// SPDX-License-Identifier: MIT

//! Sync targets, configuration changes and run reports.

mod preview;

use std::fmt::Write as _;

use kylver_protocol::ipc::{
    SyncCommand, SyncRunReport, SyncStatusSnapshot, SyncTargetMode, SyncTargetRunOutcome,
    SyncTargetState, SyncTargetSummary,
};
use serde_json::Value;

use super::table::{append_indented, format_table};
use super::{fallback_text, non_empty_or, object_with_any, pluralize};

pub(super) fn default_sync_confirmation(command: &SyncCommand) -> String {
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
        SyncCommand::Revert { target, .. } => format!("Reverted {target}"),
        SyncCommand::Reload => "Sync plugins reloaded".to_owned(),
    }
}

pub(super) fn format_sync_response(
    command: &SyncCommand,
    message: Option<&str>,
    data: Option<&Value>,
) -> String {
    match command {
        SyncCommand::List => format_sync_list(message, data),
        SyncCommand::Status => format_sync_status(message, data),
        SyncCommand::Preview { .. } => preview::format_sync_preview(message, data),
        SyncCommand::Run { .. }
        | SyncCommand::SetTone { .. }
        | SyncCommand::SetSetting { .. }
        | SyncCommand::ResetSettings { .. } => format_sync_run_report(command, message, data),
        SyncCommand::SetMode { target, mode } => format_sync_set_mode(target, *mode, message, data),
        SyncCommand::Revert { target, mode } => format_sync_revert(target, *mode, message, data),
        SyncCommand::Reload => format_sync_reload(message, data),
    }
}

fn extract_sync_status_snapshot(data: Option<&Value>) -> Option<SyncStatusSnapshot> {
    let value = object_with_any(data, &["enabled", "global_tone", "targets"])?;
    serde_json::from_value(value.clone()).ok()
}

fn extract_sync_target_outcome(data: Option<&Value>) -> Option<SyncTargetRunOutcome> {
    let value = object_with_any(data, &["target_id", "files_written", "files_unchanged"])?;
    serde_json::from_value(value.clone()).ok()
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

    append_issues(
        &mut out,
        &summary.conflict_paths,
        summary.last_error.as_deref(),
    );
    out
}

fn append_issues(out: &mut String, conflicts: &[String], error: Option<&str>) {
    if !conflicts.is_empty() {
        let _ = write!(out, "\nConflicts: {}", conflicts.join(", "));
    }
    if let Some(err) = error.map(str::trim).filter(|e| !e.is_empty()) {
        let _ = write!(out, "\nError: {err}");
    }
}

fn format_sync_run_report(
    command: &SyncCommand,
    message: Option<&str>,
    data: Option<&Value>,
) -> String {
    let prefix = match command {
        SyncCommand::SetTone { .. }
        | SyncCommand::SetSetting { .. }
        | SyncCommand::ResetSettings { .. } => {
            Some(format!("{}.", default_sync_confirmation(command)))
        }
        _ => None,
    };
    let Some(report) = object_with_any(data, &["targets"])
        .and_then(|v| serde_json::from_value::<SyncRunReport>(v.clone()).ok())
    else {
        return prefix
            .unwrap_or_else(|| fallback_text(message, data, &default_sync_confirmation(command)));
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

    append_run_results(&mut out, &report.targets);
    out.trim_end().to_owned()
}

fn append_run_results(out: &mut String, targets: &[SyncTargetRunOutcome]) {
    let mut total_written = 0usize;
    let mut total_unchanged = 0usize;
    let mut total_gsettings = 0usize;
    let mut total_reloads = 0usize;
    let mut total_conflicts = 0usize;
    let mut total_errors = 0usize;

    let rows: Vec<Vec<String>> = targets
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
            outcome_row(outcome)
        })
        .collect();

    let count = targets.len();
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
}

fn outcome_row(outcome: &SyncTargetRunOutcome) -> Vec<String> {
    vec![
        non_empty_or(&outcome.target_id, "-").to_owned(),
        outcome.status.as_str().to_owned(),
        outcome.files_written.to_string(),
        outcome.files_unchanged.to_string(),
        outcome.gsettings_changed.to_string(),
        outcome.reloads_fired.to_string(),
        format_sync_details(&outcome.conflicts, outcome.error.as_deref()),
    ]
}

fn format_sync_revert(
    target: &str,
    mode: kylver_protocol::ipc::SyncRevertMode,
    message: Option<&str>,
    data: Option<&Value>,
) -> String {
    let Some(outcome) = extract_sync_target_outcome(data) else {
        return fallback_text(message, data, &format!("Reverted {target}"));
    };
    let id = non_empty_or(&outcome.target_id, target);
    let mut out = if outcome.status == SyncTargetState::Conflict {
        format!(
            "Revert paused for {id} due to post-sync edits (status: conflict). Use --force to discard edits or --keep to untrack."
        )
    } else if outcome.status == SyncTargetState::Skipped && outcome.files_written == 0 {
        format!("Nothing to revert for {id} (status: skipped).")
    } else if mode == kylver_protocol::ipc::SyncRevertMode::Keep {
        format!(
            "Untracked {id} without modifying files: status={}",
            outcome.status
        )
    } else {
        format!(
            "Reverted {id}: status={}, {} restored/removed, {} unchanged",
            outcome.status, outcome.files_written, outcome.files_unchanged
        )
    };

    append_issues(&mut out, &outcome.conflicts, outcome.error.as_deref());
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
