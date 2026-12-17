// SPDX-License-Identifier: MIT

use crate::ServiceError;
use std::fs;
use std::path::{Path, PathBuf};

use super::{
    DEFAULT_SYNC_FILE_MODE, MAX_SYNC_TARGET_READ_BYTES, OwnedFileRecord, SyncService,
    read_regular_file_bounded,
};

use super::files::{existing_file_mode, metadata, write_file_atomic_with_mode};

impl SyncService {
    pub(super) fn verified_backup(
        &self,
        record: &OwnedFileRecord,
    ) -> Result<Option<PathBuf>, ServiceError> {
        let Some(path) = record.backup_path.as_deref() else {
            return Ok(None);
        };
        verify_safe_backup_path(Path::new(path), self.inner.backups_dir.as_deref())
    }
}

pub(super) fn discard_backup(backup: Option<PathBuf>) {
    if let Some(path) = backup {
        let _ = fs::remove_file(path);
    }
}

/// Revert rechecks symlink status after reading the backup; remove uses the metadata
/// it already inspected when checking ownership.
pub(super) fn restore_backup(
    path: &Path,
    backup: &Path,
    unlink: impl FnOnce() -> bool,
) -> Result<(), ServiceError> {
    let bytes = read_regular_file_bounded(backup, MAX_SYNC_TARGET_READ_BYTES)?;
    let mode = existing_file_mode(path)
        .or_else(|| existing_file_mode(backup))
        .unwrap_or(DEFAULT_SYNC_FILE_MODE);
    if unlink() {
        fs::remove_file(path)?;
    }
    write_file_atomic_with_mode(path, &bytes, mode)
}

fn missing_backup(
    path: &Path,
    root: &Path,
    canonical: &Path,
) -> Result<Option<PathBuf>, ServiceError> {
    if !path.starts_with(root) && !path.starts_with(canonical) {
        return Err(escaped_backup(path, canonical));
    }
    Ok(None)
}

fn escaped_backup(path: &Path, root: &Path) -> ServiceError {
    ServiceError::PermissionDenied(format!(
        "backup path `{}` escapes backups directory `{}`",
        path.display(),
        root.display()
    ))
}

fn verify_safe_backup_path(
    backup_path: &Path,
    backups_dir: Option<&Path>,
) -> Result<Option<PathBuf>, ServiceError> {
    let Some(backups_root) = backups_dir else {
        return Err(ServiceError::PermissionDenied(format!(
            "refusing backup access `{}` without configured backups directory",
            backup_path.display()
        )));
    };
    let canon_root = match fs::canonicalize(backups_root) {
        Ok(p) => p,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return missing_backup(backup_path, backups_root, backups_root);
        }
        Err(err) => return Err(ServiceError::Io(err)),
    };

    let Some(meta) = metadata(backup_path)? else {
        return missing_backup(backup_path, backups_root, &canon_root);
    };

    if !meta.file_type().is_file() {
        return Err(ServiceError::PermissionDenied(format!(
            "backup path `{}` must be a regular non-symlink file",
            backup_path.display()
        )));
    }

    let canon_backup = fs::canonicalize(backup_path)?;
    if !canon_backup.starts_with(&canon_root) || canon_backup == canon_root {
        return Err(escaped_backup(backup_path, &canon_root));
    }
    Ok(Some(canon_backup))
}
