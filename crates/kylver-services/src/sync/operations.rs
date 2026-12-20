// SPDX-License-Identifier: MIT

use crate::ServiceError;
use kylver_luau::SyncOp;
use kylver_tokens::XdgEnv;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use super::{
    OwnedFileRecord, apply_ini_merge, apply_json_merge, apply_managed_block, apply_toml_merge,
    expand_sync_path, resolve_safe_symlink_destination, sha256_hex, verify_safe_write_target,
};

use super::files::{metadata, read_optional_utf8, validate_sync_file_mode};

/// Only prepare the next operation. Later operations must see earlier writes
/// and ownership updates in the same plan.
pub(super) enum Prepared<'a> {
    Write(Write<'a>),
    Edit(Edit<'a>),
    Symlink(Link),
    Remove(Removal),
    GSettings {
        schema: &'a str,
        key: &'a str,
        value: &'a kylver_luau::SyncScalar,
    },
    Skip,
}

pub(super) struct Write<'a> {
    pub path: PathBuf,
    pub content: &'a str,
    pub mode: Option<u32>,
    pub file_mode: u32,
}

pub(super) struct Edit<'a> {
    pub path: PathBuf,
    pub existing: Option<String>,
    pub next: String,
    pub kind: &'static str,
    pub block: Option<(&'a str, &'a str)>,
}

pub(super) struct Link {
    pub path: PathBuf,
    pub destination: PathBuf,
    pub kind: Option<fs::FileType>,
    pub current: Option<PathBuf>,
}

pub(super) struct Removal {
    pub path: PathBuf,
    pub record: OwnedFileRecord,
    pub kind: Option<fs::FileType>,
}

pub(super) struct OperationPaths<'a> {
    pub xdg: &'a XdgEnv,
    pub owned: Option<&'a BTreeMap<String, OwnedFileRecord>>,
}

impl OperationPaths<'_> {
    pub(super) fn prepare<'a>(&self, op: &'a SyncOp) -> Result<Prepared<'a>, ServiceError> {
        match op {
            SyncOp::Write {
                path,
                content,
                mode,
            } => Ok(Prepared::Write(Write {
                path: self.regular(path)?,
                content,
                mode: *mode,
                file_mode: validate_sync_file_mode(*mode)?,
            })),
            SyncOp::ManagedBlock {
                path,
                marker,
                comment,
                content,
                create_if_missing,
                placement,
            } => self.edit(path, *create_if_missing, |old| {
                let text =
                    apply_managed_block(old.unwrap_or(""), marker, comment, content, *placement)?;
                Ok(("managed_block", text, Some((marker, comment))))
            }),
            SyncOp::MergeJson {
                path,
                patch,
                create_if_missing,
            } => self.edit(path, *create_if_missing, |old| {
                Ok(("merge_json", apply_json_merge(old, patch)?, None))
            }),
            SyncOp::MergeToml {
                path,
                patch,
                create_if_missing,
                append_arrays,
            } => self.edit(path, *create_if_missing, |old| {
                Ok((
                    "merge_toml",
                    apply_toml_merge(old, patch, append_arrays)?,
                    None,
                ))
            }),
            SyncOp::MergeIni {
                path,
                sections,
                create_if_missing,
            } => self.edit(path, *create_if_missing, |old| {
                Ok(("merge_ini", apply_ini_merge(old, sections), None))
            }),
            SyncOp::Symlink { path, target } => self.symlink(path, target),
            SyncOp::Remove { path } => self.removal(path),
            SyncOp::GSettings { schema, key, value } => {
                Ok(Prepared::GSettings { schema, key, value })
            }
        }
    }

    fn regular(&self, logical: &str) -> Result<PathBuf, ServiceError> {
        let path = expand_sync_path(logical, self.xdg)?;
        verify_safe_write_target(&path, self.xdg, false)?;
        Ok(path)
    }

    fn edit<'a>(
        &self,
        logical: &str,
        create: bool,
        patch: impl FnOnce(Option<&str>) -> Result<PatchedText<'a>, ServiceError>,
    ) -> Result<Prepared<'a>, ServiceError> {
        let path = self.regular(logical)?;
        let existing = read_optional_utf8(&path)?;
        if existing.is_none() && !create {
            return Ok(Prepared::Skip);
        }
        let (kind, next, block) = patch(existing.as_deref())?;
        Ok(Prepared::Edit(Edit {
            path,
            existing,
            next,
            kind,
            block,
        }))
    }

    fn symlink(&self, logical: &str, target: &str) -> Result<Prepared<'static>, ServiceError> {
        let path = expand_sync_path(logical, self.xdg)?;
        let owned = self
            .owned
            .and_then(|files| files.get(path.to_string_lossy().as_ref()));
        verify_safe_write_target(
            &path,
            self.xdg,
            owned.is_some_and(|rec| rec.op_kind == "symlink"),
        )?;
        let destination = resolve_safe_symlink_destination(&path, target, self.xdg)?;
        let kind = metadata(&path)?.map(|m| m.file_type());
        let current = kind
            .filter(|k| k.is_symlink())
            .and_then(|_| fs::read_link(&path).ok());
        Ok(Prepared::Symlink(Link {
            path,
            destination,
            kind,
            current,
        }))
    }

    fn removal(&self, logical: &str) -> Result<Prepared<'static>, ServiceError> {
        let path = expand_sync_path(logical, self.xdg)?;
        let Some(record) = self
            .owned
            .and_then(|files| files.get(path.to_string_lossy().as_ref()))
        else {
            return Ok(Prepared::Skip);
        };
        verify_safe_write_target(&path, self.xdg, record.op_kind == "symlink")?;
        let kind = metadata(&path)?.map(|m| m.file_type());
        Ok(Prepared::Remove(Removal {
            path,
            record: record.clone(),
            kind,
        }))
    }
}

type PatchedText<'a> = (&'static str, String, Option<(&'a str, &'a str)>);

pub(super) fn is_write_conflict(
    real_str: &str,
    disk_bytes: &[u8],
    owned_files: Option<&BTreeMap<String, OwnedFileRecord>>,
) -> bool {
    let Some(record) = owned_files.and_then(|m| m.get(real_str)) else {
        return false;
    };
    sha256_hex(disk_bytes) != record.last_written_sha256
}
