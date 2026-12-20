// SPDX-License-Identifier: MIT

use crate::ServiceError;
use kylver_protocol::ipc::{SyncTargetRunOutcome, SyncTargetState};
use std::fs;
use std::path::Path;

use super::{
    DEFAULT_SYNC_FILE_MODE, OwnedFileRecord, SyncService, sanitize_target_dir_name,
    strip_managed_block, verify_safe_write_target,
};

use super::backups::{discard_backup, restore_backup};
use super::files::{existing_file_mode, metadata, read_optional_utf8, write_file_atomic_with_mode};

impl SyncService {
    /// Cleanly reverts all Kylver-managed changes recorded in the ledger for `target_id`:
    ///
    /// - Removes files that did not exist before Kylver's first sync.
    /// - Strips `managed_block` delimiters from pre-existing files while preserving subsequent
    ///   user edits outside the block.
    /// - Restores pre-existing `write` / `merge_*` / `symlink` files from their first-touch
    ///   backups.
    /// - Removes `target_id` from `sync-state.json` and persists the updated ledger atomically.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if any target path fails sandbox verification or a filesystem
    /// restoration/deletion fails.
    pub fn revert(&self, target_id: &str) -> Result<SyncTargetRunOutcome, ServiceError> {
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
            return Ok(SyncTargetRunOutcome {
                target_id: target_id.to_owned(),
                status: SyncTargetState::Skipped,
                ..SyncTargetRunOutcome::default()
            });
        };

        let mut files_written = 0usize;
        let mut files_unchanged = 0usize;

        for (real_path_str, record) in &entry.owned_files {
            if self.revert_file(Path::new(real_path_str), record)? {
                files_written += 1;
            } else {
                files_unchanged += 1;
            }
        }

        ledger.targets.remove(target_id);
        if let Some(backups_root) = self.inner.backups_dir.as_deref() {
            let target_backup_dir = backups_root.join(sanitize_target_dir_name(target_id));
            let _ = fs::remove_dir(&target_backup_dir);
        }

        self.save_ledger(ledger)?;

        Ok(SyncTargetRunOutcome {
            target_id: target_id.to_owned(),
            status: SyncTargetState::Ok,
            files_written,
            files_unchanged,
            ..SyncTargetRunOutcome::default()
        })
    }

    fn revert_file(&self, path: &Path, record: &OwnedFileRecord) -> Result<bool, ServiceError> {
        let symlink = record.op_kind == "symlink";
        verify_safe_write_target(path, &self.inner.xdg, symlink)?;
        let backup = self.verified_backup(record)?;
        let changed = if !record.existed_before {
            remove_created_file(path)?
        } else if record.op_kind == "managed_block"
            && let (Some(marker), Some(comment)) = (&record.marker, &record.comment)
        {
            revert_block(path, marker, comment)?
        } else if let Some(original) = backup.as_deref() {
            restore_backup(path, original, || {
                symlink && fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
            })?;
            true
        } else {
            false
        };
        discard_backup(backup);
        Ok(changed)
    }
}

fn remove_created_file(path: &Path) -> Result<bool, ServiceError> {
    if metadata(path)?.is_none() {
        return Ok(false);
    }
    fs::remove_file(path)?;
    Ok(true)
}

fn revert_block(path: &Path, marker: &str, comment: &str) -> Result<bool, ServiceError> {
    let Some(current) = read_optional_utf8(path)? else {
        return Ok(false);
    };
    let stripped = strip_managed_block(&current, marker, comment)?;
    if stripped == current {
        return Ok(false);
    }
    let mode = existing_file_mode(path).unwrap_or(DEFAULT_SYNC_FILE_MODE);
    write_file_atomic_with_mode(path, stripped.as_bytes(), mode)?;
    Ok(true)
}
