// SPDX-License-Identifier: MIT

use crate::ServiceError;
use kylver_luau::{ReloadAction, SyncOp, SyncPlan};
use kylver_protocol::ipc::{SyncFileDiff, SyncPreviewReport, SyncTargetPreview};
use std::fs;

use super::{DEFAULT_SYNC_FILE_MODE, SyncRuntimeInputs, SyncService, sha256_hex, unified_diff};

use super::files::{existing_file_mode, read_optional_bytes, read_optional_utf8};
use super::operations::{Edit, Link, OperationPaths, Prepared, Removal, Write, is_write_conflict};
use super::plan::{Request, Target};

impl SyncService {
    /// Evaluates active sync targets (or a single explicit `target_filter`) in pure dry-run mode
    /// with **zero** filesystem writes, GSettings mutations, or reload hooks, returning unified
    /// diffs and conflict flags.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if an explicit `target_filter` does not match any
    /// discovered sync plugin.
    pub fn preview(
        &self,
        target_filter: Option<&str>,
        inputs: &SyncRuntimeInputs,
    ) -> Result<SyncPreviewReport, ServiceError> {
        self.reload_ledger()?;
        let (config, ledger, selected_plugins) = self.select_plugins(target_filter)?;
        let mut previews = Vec::new();

        let request = Request {
            inputs,
            explicit: target_filter.is_some(),
        };
        for plugin in selected_plugins {
            let Some(target) = self.prepare_target(&plugin, &config, &request) else {
                continue;
            };
            let Target {
                id,
                detected,
                active,
                effective_tone,
                ..
            } = target;
            let plan = match plugin.reduce(&target.context) {
                Ok(plan) => plan,
                Err(err) => {
                    previews.push(SyncTargetPreview {
                        target_id: id.to_owned(),
                        detected,
                        active,
                        effective_tone,
                        files: Vec::new(),
                        gsettings: Vec::new(),
                        reloads: Vec::new(),
                        error: Some(err.to_string()),
                    });
                    continue;
                }
            };

            let owned_files = ledger.targets.get(id).map(|e| &e.owned_files);

            let paths = OperationPaths {
                xdg: &self.inner.xdg,
                owned: owned_files,
            };
            previews.push(paths.preview(&target, &plan));
        }

        Ok(SyncPreviewReport {
            global_tone: config.tone,
            targets: previews,
        })
    }
}

impl OperationPaths<'_> {
    fn preview(&self, target: &Target<'_>, plan: &SyncPlan) -> SyncTargetPreview {
        let Target {
            id: target_id,
            detected,
            active,
            effective_tone,
            ..
        } = *target;
        let mut files = Vec::new();
        let mut gsettings = Vec::new();
        let mut error = None;

        for op in &plan.ops {
            match self.preview_single_op(op) {
                Ok(PreviewOpResult::File(diff)) => files.push(diff),
                Ok(PreviewOpResult::GSetting(desc)) => gsettings.push(desc),
                Ok(PreviewOpResult::Skipped) => {}
                Err(err) => {
                    error = Some(err.to_string());
                    break;
                }
            }
        }

        let reloads = plan.reload.iter().map(format_reload_action).collect();

        SyncTargetPreview {
            target_id: target_id.to_owned(),
            detected,
            active,
            effective_tone,
            files,
            gsettings,
            reloads,
            error,
        }
    }

    fn preview_single_op(&self, op: &SyncOp) -> Result<PreviewOpResult, ServiceError> {
        match self.prepare(op)? {
            Prepared::Write(write) => self.preview_write(write),
            Prepared::Edit(edit) => Ok(preview_edit(edit)),
            Prepared::Symlink(link) => Ok(self.preview_link(link)),
            Prepared::Remove(removal) => preview_removal(removal),
            Prepared::Skip => Ok(PreviewOpResult::Skipped),
            Prepared::GSettings { schema, key, value } => Ok(PreviewOpResult::GSetting(format!(
                "{schema} {key} = {}",
                value.to_plain_string()
            ))),
        }
    }

    fn preview_write(&self, write: Write<'_>) -> Result<PreviewOpResult, ServiceError> {
        let Write {
            path: real_path,
            content,
            mode,
            ..
        } = write;
        let owned_files = self.owned;
        let real_str = real_path.to_string_lossy().into_owned();
        let existing = read_optional_utf8(&real_path)?;
        let old_str = existing.as_deref().unwrap_or("");
        let content_changed = old_str != content;
        let current_mode = existing_file_mode(&real_path);
        let mode_needs_tighten =
            mode.is_some_and(|req| current_mode.is_some_and(|cur| (cur & !req) != 0));
        let changed = content_changed || mode_needs_tighten;
        let conflict = content_changed
            && existing
                .as_deref()
                .is_some_and(|disk| is_write_conflict(&real_str, disk.as_bytes(), owned_files));
        let diff = if content_changed {
            unified_diff(&real_str, old_str, content)
        } else if mode_needs_tighten {
            format!(
                "--- {real_str}\n+++ {real_str}\n@@ mode @@\n-0o{:o}\n+0o{:o}\n",
                current_mode.unwrap_or(DEFAULT_SYNC_FILE_MODE),
                mode.unwrap_or(DEFAULT_SYNC_FILE_MODE),
            )
        } else {
            String::new()
        };
        Ok(PreviewOpResult::File(SyncFileDiff {
            path: real_str,
            op_kind: "write".to_owned(),
            changed,
            conflict,
            unified_diff: diff,
        }))
    }

    fn preview_link(&self, link: Link) -> PreviewOpResult {
        let Link {
            path,
            destination: dest,
            kind,
            current: current_dest,
        } = link;
        let real_str = path.to_string_lossy().into_owned();
        let owned_record = self.owned.and_then(|files| files.get(&real_str));
        let changed = current_dest.as_deref() != Some(dest.as_path());
        let conflict = changed
            && owned_record
                .filter(|rec| rec.op_kind == "symlink")
                .is_some_and(|rec| match kind.as_ref() {
                    Some(m) if !m.is_symlink() => true,
                    Some(_) => current_dest.as_deref().is_some_and(|cur| {
                        sha256_hex(cur.to_string_lossy().as_bytes()) != rec.last_written_sha256
                    }),
                    None => false,
                });
        let old_desc = if let Some(cur) = current_dest {
            format!("symlink -> {}\n", cur.display())
        } else if kind.is_some() {
            "(regular file)\n".to_owned()
        } else {
            String::new()
        };
        let new_desc = format!("symlink -> {}\n", dest.display());
        let diff = if changed {
            unified_diff(&real_str, &old_desc, &new_desc)
        } else {
            String::new()
        };
        PreviewOpResult::File(SyncFileDiff {
            path: real_str,
            op_kind: "symlink".to_owned(),
            changed,
            conflict,
            unified_diff: diff,
        })
    }
}

fn preview_edit(edit: Edit<'_>) -> PreviewOpResult {
    let real_str = edit.path.to_string_lossy().into_owned();
    let old_str = edit.existing.as_deref().unwrap_or("");
    let next_str = edit.next;
    let changed = old_str != next_str;
    let diff = if changed {
        unified_diff(&real_str, old_str, &next_str)
    } else {
        String::new()
    };
    PreviewOpResult::File(SyncFileDiff {
        path: real_str,
        op_kind: edit.kind.to_owned(),
        changed,
        conflict: false,
        unified_diff: diff,
    })
}

fn preview_removal(removal: Removal) -> Result<PreviewOpResult, ServiceError> {
    let real_str = removal.path.to_string_lossy().into_owned();
    let Some(kind) = removal.kind else {
        return Ok(PreviewOpResult::File(SyncFileDiff {
            path: real_str,
            op_kind: "remove".to_owned(),
            changed: false,
            conflict: false,
            unified_diff: String::new(),
        }));
    };

    let (old_desc, conflict) = removed_content(&removal, kind)?;
    let diff = unified_diff(&real_str, &old_desc, "");
    Ok(PreviewOpResult::File(SyncFileDiff {
        path: real_str,
        op_kind: "remove".to_owned(),
        changed: true,
        conflict,
        unified_diff: diff,
    }))
}

fn removed_content(removal: &Removal, kind: fs::FileType) -> Result<(String, bool), ServiceError> {
    let real_path = &removal.path;
    let record = &removal.record;
    let is_symlink_op = record.op_kind == "symlink";
    if kind.is_symlink() {
        let cur_dest = fs::read_link(real_path)?;
        let cur_str = cur_dest.to_string_lossy();
        let is_conflict =
            !is_symlink_op || sha256_hex(cur_str.as_bytes()) != record.last_written_sha256;
        return Ok((format!("symlink -> {cur_str}\n"), is_conflict));
    }
    if is_symlink_op {
        return Ok((read_optional_utf8(real_path)?.unwrap_or_default(), true));
    }
    let existing_bytes = read_optional_bytes(real_path)?;
    let is_conflict = existing_bytes
        .as_deref()
        .is_some_and(|b| sha256_hex(b) != record.last_written_sha256);
    let text = existing_bytes
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default();
    Ok((text, is_conflict))
}

enum PreviewOpResult {
    File(SyncFileDiff),
    GSetting(String),
    Skipped,
}

fn format_reload_action(action: &ReloadAction) -> String {
    match action {
        ReloadAction::Signal { process, signal } => format!("signal {process} {signal}"),
        ReloadAction::Command { program, args } => {
            if args.is_empty() {
                format!("command {program}")
            } else {
                format!("command {program} {}", args.join(" "))
            }
        }
        ReloadAction::Dbus {
            destination,
            path,
            interface,
            method,
            ..
        } => format!("dbus {destination} {path} {interface}.{method}"),
    }
}
