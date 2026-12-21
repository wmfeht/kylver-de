// SPDX-License-Identifier: MIT

use crate::ServiceError;
use kylver_protocol::ipc::{SyncRevertMode, SyncTargetRunOutcome, SyncTargetState};
use std::fs;
use std::path::{Path, PathBuf};

use super::{
    DEFAULT_SYNC_FILE_MODE, KeyRevertOutcome, OwnedFileRecord, SyncService, revert_ini_keys,
    revert_json_keys, revert_toml_keys, sanitize_target_dir_name, sha256_hex, strip_managed_block,
    verify_safe_write_target,
};

use super::backups::{discard_backup, restore_backup};
use super::files::{
    existing_file_mode, metadata, read_optional_bytes, read_optional_utf8,
    write_file_atomic_with_mode,
};

enum RevertAction {
    Noop,
    Keep,
    Delete,
    RestoreBackup,
    Write(String),
    Conflict,
}

struct PlannedRevert<'a> {
    path: &'a Path,
    record: &'a OwnedFileRecord,
    backup: Option<PathBuf>,
    action: RevertAction,
}

enum DriftState {
    Missing,
    Unchanged,
    Drifted,
}

impl SyncService {
    pub fn revert(&self, target_id: &str) -> Result<SyncTargetRunOutcome, ServiceError> {
        self.revert_with_mode(target_id, SyncRevertMode::Safe)
    }

    pub fn revert_with_mode(
        &self,
        target_id: &str,
        mode: SyncRevertMode,
    ) -> Result<SyncTargetRunOutcome, ServiceError> {
        let _exec_guard = self
            .inner
            .exec_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        self.reload_ledger_from_disk()?;
        let mut ledger = self
            .inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ledger
            .clone();

        let Some(entry) = ledger.targets.get(target_id).cloned() else {
            if ledger.pending_targets.remove(target_id) {
                self.save_ledger(ledger)?;
            }
            return Ok(SyncTargetRunOutcome {
                target_id: target_id.to_owned(),
                status: SyncTargetState::Skipped,
                ..SyncTargetRunOutcome::default()
            });
        };

        let (planned, conflicts) = self.plan_all_reverts(&entry.owned_files, mode)?;
        if !conflicts.is_empty() {
            return Ok(SyncTargetRunOutcome {
                target_id: target_id.to_owned(),
                status: SyncTargetState::Conflict,
                conflicts,
                ..SyncTargetRunOutcome::default()
            });
        }

        let (files_written, files_unchanged) = apply_all_reverts(planned)?;
        ledger.targets.remove(target_id);
        ledger.pending_targets.remove(target_id);
        self.remove_target_backup_dir(target_id);
        self.save_ledger(ledger)?;

        Ok(SyncTargetRunOutcome {
            target_id: target_id.to_owned(),
            status: SyncTargetState::Ok,
            files_written,
            files_unchanged,
            ..SyncTargetRunOutcome::default()
        })
    }

    fn plan_all_reverts<'a>(
        &self,
        owned_files: &'a std::collections::BTreeMap<String, OwnedFileRecord>,
        mode: SyncRevertMode,
    ) -> Result<(Vec<PlannedRevert<'a>>, Vec<String>), ServiceError> {
        let mut planned = Vec::with_capacity(owned_files.len());
        let mut conflicts = Vec::new();
        for (real_path_str, record) in owned_files {
            let item = self.plan_revert_file(Path::new(real_path_str), record, mode)?;
            if matches!(item.action, RevertAction::Conflict) {
                conflicts.push(real_path_str.clone());
            }
            planned.push(item);
        }
        Ok((planned, conflicts))
    }

    fn remove_target_backup_dir(&self, target_id: &str) {
        if let Some(backups_root) = self.inner.backups_dir.as_deref() {
            let target_backup_dir = backups_root.join(sanitize_target_dir_name(target_id));
            let _ = fs::remove_dir(&target_backup_dir);
        }
    }

    fn plan_revert_file<'a>(
        &self,
        path: &'a Path,
        record: &'a OwnedFileRecord,
        mode: SyncRevertMode,
    ) -> Result<PlannedRevert<'a>, ServiceError> {
        if mode != SyncRevertMode::Keep {
            verify_safe_write_target(path, &self.inner.xdg, record.op_kind == "symlink")?;
        }
        let backup = self.verified_backup(record)?;
        let action = match mode {
            SyncRevertMode::Keep => RevertAction::Keep,
            SyncRevertMode::Force => plan_force_revert(path, record, backup.is_some())?,
            SyncRevertMode::Safe => plan_safe_revert(path, record, backup.is_some())?,
        };
        Ok(PlannedRevert {
            path,
            record,
            backup,
            action,
        })
    }
}

fn plan_force_revert(
    path: &Path,
    record: &OwnedFileRecord,
    has_backup: bool,
) -> Result<RevertAction, ServiceError> {
    if !record.existed_before {
        return Ok(if metadata(path)?.is_some() {
            RevertAction::Delete
        } else {
            RevertAction::Noop
        });
    }
    if has_backup {
        return Ok(RevertAction::RestoreBackup);
    }
    if record.op_kind == "managed_block"
        && let (Some(marker), Some(comment)) = (&record.marker, &record.comment)
    {
        return plan_safe_block_revert(path, marker, comment, false);
    }
    Ok(RevertAction::Noop)
}

fn plan_safe_revert(
    path: &Path,
    record: &OwnedFileRecord,
    has_backup: bool,
) -> Result<RevertAction, ServiceError> {
    match file_drift_state(path, record)? {
        DriftState::Missing => Ok(
            if !record.existed_before || record.op_kind == "managed_block" {
                RevertAction::Noop
            } else {
                RevertAction::Conflict
            },
        ),
        DriftState::Unchanged => plan_unchanged_revert(path, record, has_backup),
        DriftState::Drifted => plan_drifted_revert(path, record),
    }
}

fn plan_unchanged_revert(
    path: &Path,
    record: &OwnedFileRecord,
    has_backup: bool,
) -> Result<RevertAction, ServiceError> {
    if !record.existed_before {
        return Ok(RevertAction::Delete);
    }
    if has_backup {
        return Ok(RevertAction::RestoreBackup);
    }
    if record.op_kind == "managed_block"
        && let (Some(marker), Some(comment)) = (&record.marker, &record.comment)
    {
        return plan_safe_block_revert(path, marker, comment, false);
    }
    if is_structured_merge(&record.op_kind) && !record.owned_keys.is_empty() {
        return plan_structured_revert(path, record);
    }
    Ok(RevertAction::Noop)
}

fn plan_drifted_revert(
    path: &Path,
    record: &OwnedFileRecord,
) -> Result<RevertAction, ServiceError> {
    if record.op_kind == "managed_block"
        && let (Some(marker), Some(comment)) = (&record.marker, &record.comment)
    {
        return plan_safe_block_revert(path, marker, comment, !record.existed_before);
    }
    if is_structured_merge(&record.op_kind) && !record.owned_keys.is_empty() {
        return plan_structured_revert(path, record);
    }
    Ok(RevertAction::Conflict)
}

fn plan_safe_block_revert(
    path: &Path,
    marker: &str,
    comment: &str,
    delete_if_blank: bool,
) -> Result<RevertAction, ServiceError> {
    match plan_block_revert(path, marker, comment, delete_if_blank) {
        Err(ServiceError::InvalidArgs(_)) => Ok(RevertAction::Conflict),
        other => other,
    }
}

fn plan_block_revert(
    path: &Path,
    marker: &str,
    comment: &str,
    delete_if_blank: bool,
) -> Result<RevertAction, ServiceError> {
    let Some(current) = read_optional_utf8(path)? else {
        return Ok(RevertAction::Noop);
    };
    let stripped = strip_managed_block(&current, marker, comment)?;
    if delete_if_blank && stripped.trim().is_empty() {
        return Ok(RevertAction::Delete);
    }
    if stripped == current {
        return Ok(RevertAction::Noop);
    }
    Ok(RevertAction::Write(stripped))
}

fn plan_structured_revert(
    path: &Path,
    record: &OwnedFileRecord,
) -> Result<RevertAction, ServiceError> {
    let current = match read_optional_utf8(path) {
        Ok(Some(text)) => text,
        Ok(None) => return Ok(RevertAction::Noop),
        Err(ServiceError::InvalidArgs(_)) => return Ok(RevertAction::Conflict),
        Err(err) => return Err(err),
    };
    let outcome = match record.op_kind.as_str() {
        "merge_json" => revert_json_keys(&current, &record.owned_keys),
        "merge_toml" => revert_toml_keys(&current, &record.owned_keys),
        "merge_ini" => revert_ini_keys(&current, &record.owned_keys),
        _ => return Ok(RevertAction::Conflict),
    };
    Ok(match outcome {
        KeyRevertOutcome::Patched(text) => RevertAction::Write(text),
        KeyRevertOutcome::Empty if !record.existed_before => RevertAction::Delete,
        KeyRevertOutcome::Empty => {
            let empty = if record.op_kind == "merge_json" {
                "{}\n".to_owned()
            } else {
                String::new()
            };
            RevertAction::Write(empty)
        }
        KeyRevertOutcome::Unchanged => RevertAction::Noop,
        KeyRevertOutcome::Conflict => RevertAction::Conflict,
    })
}

fn file_drift_state(path: &Path, record: &OwnedFileRecord) -> Result<DriftState, ServiceError> {
    let Some(meta) = metadata(path)? else {
        return Ok(DriftState::Missing);
    };
    if record.op_kind == "symlink" {
        if !meta.file_type().is_symlink() {
            return Ok(DriftState::Drifted);
        }
        let dest = fs::read_link(path)?;
        let matches = sha256_hex(dest.to_string_lossy().as_bytes()) == record.last_written_sha256;
        return Ok(if matches {
            DriftState::Unchanged
        } else {
            DriftState::Drifted
        });
    }
    if meta.file_type().is_symlink() {
        return Ok(DriftState::Drifted);
    }
    let Some(bytes) = read_optional_bytes(path)? else {
        return Ok(DriftState::Missing);
    };
    Ok(if sha256_hex(&bytes) == record.last_written_sha256 {
        DriftState::Unchanged
    } else {
        DriftState::Drifted
    })
}

fn is_structured_merge(op_kind: &str) -> bool {
    matches!(op_kind, "merge_json" | "merge_toml" | "merge_ini")
}

fn apply_all_reverts(planned: Vec<PlannedRevert<'_>>) -> Result<(usize, usize), ServiceError> {
    let mut written = 0usize;
    let mut unchanged = 0usize;
    for item in planned {
        if apply_planned_revert(item)? {
            written += 1;
        } else {
            unchanged += 1;
        }
    }
    Ok((written, unchanged))
}

fn apply_planned_revert(item: PlannedRevert<'_>) -> Result<bool, ServiceError> {
    let symlink = item.record.op_kind == "symlink";
    let changed = match item.action {
        RevertAction::Noop | RevertAction::Keep | RevertAction::Conflict => false,
        RevertAction::Delete => remove_created_file(item.path)?,
        RevertAction::RestoreBackup => {
            if let Some(original) = item.backup.as_deref() {
                restore_backup(item.path, original, || {
                    symlink
                        && fs::symlink_metadata(item.path).is_ok_and(|m| m.file_type().is_symlink())
                })?;
                true
            } else {
                false
            }
        }
        RevertAction::Write(text) => {
            let mode = existing_file_mode(item.path).unwrap_or(DEFAULT_SYNC_FILE_MODE);
            write_file_atomic_with_mode(item.path, text.as_bytes(), mode)?;
            true
        }
    };
    discard_backup(item.backup);
    Ok(changed)
}

fn remove_created_file(path: &Path) -> Result<bool, ServiceError> {
    if metadata(path)?.is_none() {
        return Ok(false);
    }
    fs::remove_file(path)?;
    Ok(true)
}
