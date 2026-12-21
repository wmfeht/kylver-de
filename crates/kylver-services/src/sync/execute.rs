// SPDX-License-Identifier: MIT

use crate::ServiceError;
use kylver_luau::{SyncOp, SyncPlan};
use kylver_protocol::ipc::{SyncTargetRunOutcome, SyncTargetState};
use std::fs;
use std::path::Path;

use super::{
    DEFAULT_SYNC_FILE_MODE, OwnedFileRecord, SyncService, TargetLedgerEntry,
    create_first_touch_backup, merge_owned_keys, sha256_hex,
};

use super::backups::{discard_backup, restore_backup};
use super::files::{
    existing_file_mode, read_optional_bytes, replace_symlink_atomic, write_file_atomic_with_mode,
};
use super::operations::{Edit, Link, OperationPaths, Prepared, Removal, Write, is_write_conflict};

pub(super) struct Execution<'a> {
    pub service: &'a SyncService,
    pub target_id: &'a str,
    pub force: bool,
    pub trusted_exec: bool,
    pub entry: &'a mut TargetLedgerEntry,
}

impl Execution<'_> {
    pub(super) fn execute(mut self, plan: &SyncPlan) -> SyncTargetRunOutcome {
        let target_id = self.target_id;
        let mut files_written = 0usize;
        let mut files_unchanged = 0usize;
        let mut gsettings_changed = 0usize;
        let mut conflicts = Vec::new();
        let mut error = None;

        for op in &plan.ops {
            match self.execute_single_op(op) {
                Ok(ExecOpOutcome::Written) => files_written += 1,
                Ok(ExecOpOutcome::Unchanged) => files_unchanged += 1,
                Ok(ExecOpOutcome::GSettingChanged) => gsettings_changed += 1,
                Ok(ExecOpOutcome::GSettingUnchanged) => {}
                Ok(ExecOpOutcome::Conflict(path)) => conflicts.push(path),
                Err(err) => {
                    error = Some(err.to_string());
                    break;
                }
            }
        }

        let changed = files_written > 0 || gsettings_changed > 0;
        let reloads_fired = if error.is_none() && changed {
            self.fire_hooks(&plan.reload)
        } else {
            0
        };
        let status = if error.is_some() {
            SyncTargetState::Error
        } else if !conflicts.is_empty() {
            SyncTargetState::Conflict
        } else if changed {
            SyncTargetState::Ok
        } else {
            SyncTargetState::Skipped
        };

        SyncTargetRunOutcome {
            target_id: target_id.to_owned(),
            status,
            files_written,
            files_unchanged,
            gsettings_changed,
            reloads_fired,
            conflicts,
            error,
        }
    }

    fn execute_single_op(&mut self, op: &SyncOp) -> Result<ExecOpOutcome, ServiceError> {
        let paths = OperationPaths {
            xdg: &self.service.inner.xdg,
            owned: Some(&self.entry.owned_files),
        };
        match paths.prepare(op)? {
            Prepared::Write(write) => self.write(write),
            Prepared::Edit(edit) => self.edit(edit),
            Prepared::Symlink(link) => self.symlink(link),
            Prepared::Remove(removal) => self.remove(removal),
            Prepared::Skip => Ok(ExecOpOutcome::Unchanged),
            Prepared::GSettings { schema, key, value } => {
                let changed = self
                    .service
                    .inner
                    .reloader
                    .apply_gsettings(schema, key, value)?;
                if changed {
                    Ok(ExecOpOutcome::GSettingChanged)
                } else {
                    Ok(ExecOpOutcome::GSettingUnchanged)
                }
            }
        }
    }

    fn write(&mut self, write: Write<'_>) -> Result<ExecOpOutcome, ServiceError> {
        let Write {
            path: real_path,
            content,
            mode,
            file_mode,
        } = write;
        let real_str = real_path.to_string_lossy().into_owned();
        let new_bytes = content.as_bytes();
        let existing_bytes = read_optional_bytes(&real_path)?;

        if existing_bytes.as_deref() == Some(new_bytes) {
            let mode_needs_tighten = mode.is_some_and(|req| {
                existing_file_mode(&real_path).is_some_and(|cur| (cur & !req) != 0)
            });
            if !mode_needs_tighten {
                return Ok(ExecOpOutcome::Unchanged);
            }
        } else if !self.force
            && existing_bytes.as_deref().is_some_and(|disk| {
                is_write_conflict(&real_str, disk, Some(&self.entry.owned_files))
            })
        {
            return Ok(ExecOpOutcome::Conflict(real_str));
        }
        let (existed_before, backup_path) =
            self.first_touch(&real_path, existing_bytes.is_some())?;
        write_file_atomic_with_mode(&real_path, new_bytes, file_mode)?;

        self.entry.owned_files.insert(
            real_str,
            OwnedFileRecord {
                op_kind: "write".to_owned(),
                marker: None,
                comment: None,
                last_written_sha256: sha256_hex(new_bytes),
                existed_before,
                backup_path,
                owned_keys: Vec::new(),
            },
        );
        Ok(ExecOpOutcome::Written)
    }

    fn edit(&mut self, edit: Edit<'_>) -> Result<ExecOpOutcome, ServiceError> {
        // Managed blocks compare an absent file as empty. Structured merges
        // distinguish an absent file from an existing empty one.
        let unchanged = if edit.block.is_some() {
            edit.existing.as_deref().unwrap_or("") == edit.next
        } else {
            edit.existing.as_deref() == Some(edit.next.as_str())
        };
        if unchanged {
            return Ok(ExecOpOutcome::Unchanged);
        }
        let (existed_before, backup_path) =
            self.first_touch(&edit.path, edit.existing.is_some())?;
        let file_mode = existing_file_mode(&edit.path).unwrap_or(DEFAULT_SYNC_FILE_MODE);
        write_file_atomic_with_mode(&edit.path, edit.next.as_bytes(), file_mode)?;
        let real_str = edit.path.to_string_lossy().into_owned();
        let owned_keys = merge_edit_keys(
            self.entry.owned_files.get(&real_str),
            edit.kind,
            edit.owned_keys,
        );
        self.entry.owned_files.insert(
            real_str,
            OwnedFileRecord {
                op_kind: edit.kind.to_owned(),
                marker: edit.block.map(|(marker, _)| marker.to_owned()),
                comment: edit.block.map(|(_, comment)| comment.to_owned()),
                last_written_sha256: sha256_hex(edit.next.as_bytes()),
                existed_before,
                backup_path,
                owned_keys,
            },
        );
        Ok(ExecOpOutcome::Written)
    }

    fn symlink(&mut self, link: Link) -> Result<ExecOpOutcome, ServiceError> {
        if link.current.as_ref() == Some(&link.destination) {
            return Ok(ExecOpOutcome::Unchanged);
        }
        let real_str = link.path.to_string_lossy().into_owned();
        let owned = self
            .entry
            .owned_files
            .get(&real_str)
            .filter(|rec| rec.op_kind == "symlink");
        if !self.force && link_conflict(&link, owned)? {
            return Ok(ExecOpOutcome::Conflict(real_str));
        }
        let existed_regular = link.kind.is_some_and(|kind| kind.is_file());
        let (existed_before, backup_path) = self.first_touch(&link.path, existed_regular)?;
        replace_symlink_atomic(&link.path, &link.destination)?;
        self.entry.owned_files.insert(
            real_str,
            OwnedFileRecord {
                op_kind: "symlink".to_owned(),
                marker: None,
                comment: None,
                last_written_sha256: sha256_hex(link.destination.to_string_lossy().as_bytes()),
                existed_before,
                backup_path,
                owned_keys: Vec::new(),
            },
        );
        Ok(ExecOpOutcome::Written)
    }

    fn remove(&mut self, removal: Removal) -> Result<ExecOpOutcome, ServiceError> {
        let key = removal.path.to_string_lossy().into_owned();
        let Some(kind) = removal.kind else {
            discard_backup(self.service.verified_backup(&removal.record)?);
            self.entry.owned_files.remove(&key);
            return Ok(ExecOpOutcome::Unchanged);
        };
        if !self.force && removal_conflict(&removal, kind)? {
            return Ok(ExecOpOutcome::Conflict(key));
        }
        let backup = self.service.verified_backup(&removal.record)?;
        match (removal.record.existed_before, backup.as_deref()) {
            (true, Some(original)) => {
                restore_backup(&removal.path, original, || kind.is_symlink())?
            }
            (true, None) if !self.force => return Ok(ExecOpOutcome::Conflict(key)),
            _ => fs::remove_file(&removal.path)?,
        }
        discard_backup(backup);
        self.entry.owned_files.remove(&key);
        Ok(ExecOpOutcome::Written)
    }

    fn first_touch(
        &self,
        real_path: &Path,
        exists_now: bool,
    ) -> Result<(bool, Option<String>), ServiceError> {
        let existing_record = self
            .entry
            .owned_files
            .get(real_path.to_string_lossy().as_ref());
        if let Some(rec) = existing_record {
            return Ok((rec.existed_before, rec.backup_path.clone()));
        }
        if !exists_now {
            return Ok((false, None));
        }
        let backup_path = if let Some(backups_root) = self.service.inner.backups_dir.as_deref() {
            let saved = create_first_touch_backup(backups_root, self.target_id, real_path)?;
            Some(saved.to_string_lossy().into_owned())
        } else {
            None
        };
        Ok((true, backup_path))
    }
}

fn merge_edit_keys(
    prev: Option<&OwnedFileRecord>,
    kind: &str,
    incoming: Option<Vec<super::OwnedKeyRecord>>,
) -> Vec<super::OwnedKeyRecord> {
    match (incoming, prev) {
        (Some(incoming), None) => incoming,
        (Some(incoming), Some(prev)) => prev
            .op_kind
            .eq(kind)
            .then_some(prev.owned_keys.as_slice())
            .filter(|keys| !keys.is_empty())
            .map_or_else(Vec::new, |keys| merge_owned_keys(keys, incoming)),
        (None, _) => Vec::new(),
    }
}

fn link_conflict(link: &Link, owned: Option<&OwnedFileRecord>) -> Result<bool, ServiceError> {
    let (Some(record), Some(kind)) = (owned, link.kind) else {
        return Ok(false);
    };
    symlink_changed(&link.path, kind, record)
}

fn symlink_changed(
    path: &Path,
    kind: fs::FileType,
    record: &OwnedFileRecord,
) -> Result<bool, ServiceError> {
    if !kind.is_symlink() {
        return Ok(true);
    }
    let destination = fs::read_link(path)?;
    Ok(sha256_hex(destination.to_string_lossy().as_bytes()) != record.last_written_sha256)
}

fn removal_conflict(removal: &Removal, kind: fs::FileType) -> Result<bool, ServiceError> {
    if removal.record.op_kind == "symlink" {
        return symlink_changed(&removal.path, kind, &removal.record);
    }
    if kind.is_symlink() {
        return Ok(true);
    }
    Ok(read_optional_bytes(&removal.path)?
        .is_some_and(|bytes| sha256_hex(&bytes) != removal.record.last_written_sha256))
}

enum ExecOpOutcome {
    Written,
    Unchanged,
    GSettingChanged,
    GSettingUnchanged,
    Conflict(String),
}
