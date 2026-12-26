// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use kylver_protocol::ipc::SyncTargetState;
use kylver_tokens::XdgEnv;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ServiceError;
use crate::config::write_file_atomic_private;

pub const SYNC_LEDGER_SCHEMA_VERSION: u32 = 1;

#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedKeyRecord {
    pub path: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub appended_items: Vec<serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedFileRecord {
    pub op_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    pub last_written_sha256: String,
    pub existed_before: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owned_keys: Vec<OwnedKeyRecord>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetLedgerEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_unix: Option<u64>,
    #[serde(default)]
    pub last_status: SyncTargetState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_plan_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflict_paths: Vec<String>,
    #[serde(default)]
    pub owned_files: BTreeMap<String, OwnedFileRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncLedger {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_context_hash: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_global: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pending_targets: BTreeSet<String>,
    #[serde(default)]
    pub targets: BTreeMap<String, TargetLedgerEntry>,
}

const fn default_schema_version() -> u32 {
    SYNC_LEDGER_SCHEMA_VERSION
}

impl Default for SyncLedger {
    fn default() -> Self {
        Self {
            schema_version: SYNC_LEDGER_SCHEMA_VERSION,
            last_context_hash: None,
            pending_global: false,
            pending_targets: BTreeSet::new(),
            targets: BTreeMap::new(),
        }
    }
}

impl SyncLedger {
    pub fn load_from_path(path: &Path) -> Result<Self, ServiceError> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        let mut parsed: Self = serde_json::from_str(&raw)?;
        if parsed.schema_version == 0 {
            parsed.schema_version = SYNC_LEDGER_SCHEMA_VERSION;
        }
        Ok(parsed)
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), ServiceError> {
        let mut json = serde_json::to_string_pretty(self)?;
        if !json.ends_with('\n') {
            json.push('\n');
        }
        write_file_atomic_private(path, json.as_bytes())
    }
}

#[must_use]
pub fn sync_ledger_path_with_env(xdg: &XdgEnv) -> Option<PathBuf> {
    xdg.kylver_state_dir()
        .map(|dir| dir.join("sync-state.json"))
}

#[must_use]
pub fn sync_backups_dir_with_env(xdg: &XdgEnv) -> Option<PathBuf> {
    xdg.kylver_state_dir().map(|dir| dir.join("sync-backups"))
}

#[must_use]
pub fn sanitize_target_dir_name(target_id: &str) -> String {
    let cleaned: String = target_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if matches!(cleaned.as_str(), "" | "." | "..") || cleaned.contains("..") {
        format!("target-{}", &sha256_hex(target_id.as_bytes())[..12])
    } else {
        cleaned
    }
}

pub fn create_first_touch_backup(
    backups_root: &Path,
    target_id: &str,
    real_path: &Path,
) -> Result<PathBuf, ServiceError> {
    let orig_bytes = crate::sync::sandbox::read_regular_file_bounded(
        real_path,
        crate::sync::sandbox::MAX_SYNC_TARGET_READ_BYTES,
    )?;
    let target_dir = backups_root.join(sanitize_target_dir_name(target_id));
    let base_name = real_path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| {
            n.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect::<String>()
        })
        .filter(|n| !n.is_empty() && n != "." && n != "..")
        .unwrap_or_else(|| "file".to_owned());
    let path_hash = &sha256_hex(real_path.to_string_lossy().as_bytes())[..12];
    let backup_path = target_dir.join(format!("{base_name}.{path_hash}.orig"));
    write_file_atomic_private(&backup_path, &orig_bytes)?;
    Ok(backup_path)
}
