// SPDX-License-Identifier: MIT

//! Atomic sync state ledger (`$XDG_STATE_HOME/kylver/sync-state.json`), SHA-256 content hashing,
//! and pre-first-touch backup management (`$XDG_STATE_HOME/kylver/sync-backups/<target_id>/`).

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

/// Current on-disk schema version for [`SyncLedger`].
pub const SYNC_LEDGER_SCHEMA_VERSION: u32 = 1;

/// Computes the lowercase 64-character SHA-256 hexadecimal digest of `bytes`.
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

/// Tracks Kylver's ownership, last written content hash, and first-touch backup for a single
/// target file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedFileRecord {
    /// Operation kind that last wrote or patched this file (`"write"`, `"managed_block"`,
    /// `"merge_json"`, `"merge_toml"`, `"merge_ini"`, `"symlink"`).
    pub op_kind: String,
    /// Managed-block marker name (populated for `"managed_block"` operations).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marker: Option<String>,
    /// Managed-block comment prefix (populated for `"managed_block"` operations).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// Lowercase SHA-256 hex digest of the bytes Kylver last wrote (or symlink target path bytes).
    pub last_written_sha256: String,
    /// `true` if the file already existed on disk before Kylver's first touch.
    pub existed_before: bool,
    /// Path to the pre-first-touch backup copy under `sync-backups/<target_id>/`, if created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owned_keys: Vec<OwnedKeyRecord>,
}

/// Persisted reconciliation status and owned-file records for a single sync target.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetLedgerEntry {
    /// Unix epoch timestamp in seconds when this target was last evaluated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_unix: Option<u64>,
    /// Most recent reconciliation state.
    #[serde(default)]
    pub last_status: SyncTargetState,
    /// SHA-256 hash of the last evaluated [`kylver_luau::SyncPlan`], if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_plan_hash: Option<String>,
    /// Most recent error message if the target failed to evaluate or execute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Filesystem paths currently paused due to manual user edits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflict_paths: Vec<String>,
    /// Owned files keyed by expanded absolute filesystem path string.
    #[serde(default)]
    pub owned_files: BTreeMap<String, OwnedFileRecord>,
}

/// Persistent sync state ledger stored atomically at `$XDG_STATE_HOME/kylver/sync-state.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncLedger {
    /// Ledger format schema version ([`SYNC_LEDGER_SCHEMA_VERSION`]).
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Content hash of the most recently reconciled sync inputs, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_context_hash: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_global: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pending_targets: BTreeSet<String>,
    /// Per-target ledger state keyed by reverse-DNS plugin ID.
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
    /// Loads the sync ledger from `path`, returning `Ok(SyncLedger::default())` if missing.
    ///
    /// # Errors
    /// Returns [`ServiceError::Io`] or [`ServiceError::Json`] if an existing file cannot be read
    /// or parsed.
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

    /// Persists the ledger atomically to `path` with owner-only permissions (`0600`).
    ///
    /// # Errors
    /// Returns [`ServiceError::Json`] or [`ServiceError::Io`] if serialization or atomic save
    /// fails.
    pub fn save_to_path(&self, path: &Path) -> Result<(), ServiceError> {
        let mut json = serde_json::to_string_pretty(self)?;
        if !json.ends_with('\n') {
            json.push('\n');
        }
        write_file_atomic_private(path, json.as_bytes())
    }
}

/// Resolves `$XDG_STATE_HOME/kylver/sync-state.json` for `xdg`.
#[must_use]
pub fn sync_ledger_path_with_env(xdg: &XdgEnv) -> Option<PathBuf> {
    xdg.kylver_state_dir()
        .map(|dir| dir.join("sync-state.json"))
}

/// Resolves `$XDG_STATE_HOME/kylver/sync-backups` for `xdg`.
#[must_use]
pub fn sync_backups_dir_with_env(xdg: &XdgEnv) -> Option<PathBuf> {
    xdg.kylver_state_dir().map(|dir| dir.join("sync-backups"))
}

/// Sanitizes a sync target plugin ID into a safe single-segment directory name under
/// `sync-backups/`.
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

/// Creates a pre-first-touch backup of `real_path` inside `backups_root/<sanitized_target_id>/`
/// with a collision-free filename derived from the basename and path digest.
///
/// # Errors
/// Returns [`ServiceError::Io`] if reading the original file or writing the backup atomically
/// fails.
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
