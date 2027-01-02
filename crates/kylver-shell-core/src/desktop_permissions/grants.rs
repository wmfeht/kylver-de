// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kylver_luau::ManifestSource;
use kylver_services::{
    format_toml_pretty, kylver_config_dir, kylver_state_dir, parse_toml, write_file_atomic_private,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const GRANTS_FILE_NAME: &str = "desktop-widget-grants.toml";
pub const GRANTS_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantDecision {
    Granted,
    Denied,
    #[default]
    Pending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectivePermission {
    Granted,
    Denied,
    Pending,
    Unavailable,
}

impl EffectivePermission {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Denied => "denied",
            Self::Pending => "pending",
            Self::Unavailable => "unavailable",
        }
    }
}

impl From<GrantDecision> for EffectivePermission {
    fn from(value: GrantDecision) -> Self {
        match value {
            GrantDecision::Granted => Self::Granted,
            GrantDecision::Denied => Self::Denied,
            GrantDecision::Pending => Self::Pending,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StoredOrigin {
    Bundled,
    User,
}

impl From<ManifestSource> for StoredOrigin {
    fn from(value: ManifestSource) -> Self {
        match value {
            ManifestSource::Bundled => Self::Bundled,
            ManifestSource::User => Self::User,
        }
    }
}

impl From<StoredOrigin> for ManifestSource {
    fn from(value: StoredOrigin) -> Self {
        match value {
            StoredOrigin::Bundled => Self::Bundled,
            StoredOrigin::User => Self::User,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantBinding {
    pub origin: ManifestSource,
    pub package_digest: String,
    pub normalized_rule_fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantRecord {
    pub placement_id: String,
    pub rule_id: String,
    origin: StoredOrigin,
    pub package_digest: String,
    pub normalized_rule_fingerprint: String,
    pub grant_revision: u64,
    pub decision: GrantDecision,
}

impl GrantRecord {
    #[must_use]
    pub fn origin(&self) -> ManifestSource {
        self.origin.into()
    }

    #[must_use]
    pub fn matches_binding(&self, binding: &GrantBinding) -> bool {
        self.origin() == binding.origin
            && self.package_digest == binding.package_digest
            && self.normalized_rule_fingerprint == binding.normalized_rule_fingerprint
    }
}

#[derive(Debug, Error)]
pub enum GrantStoreError {
    #[error("grant store I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("grant store error: {0}")]
    Service(#[from] kylver_services::ServiceError),
    #[error("unsupported grant store version: {0}")]
    UnsupportedVersion(u32),
    #[error("invalid grant store key: {0}")]
    InvalidKey(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GrantStoreFile {
    version: u32,
    next_revision: u64,
    #[serde(default)]
    grants: Vec<GrantRecord>,
}

#[derive(Debug, Clone, Default)]
pub struct GrantStore {
    next_revision: u64,
    entries: BTreeMap<(String, String), GrantRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrantKey<'a> {
    pub placement_id: &'a str,
    pub rule_id: &'a str,
}

impl GrantStore {
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_revision: 1,
            entries: BTreeMap::new(),
        }
    }

    pub fn load_from_path(path: &Path) -> Result<Self, GrantStoreError> {
        if !path.exists() {
            return Ok(Self::new());
        }
        let raw = std::fs::read_to_string(path)?;
        let file: GrantStoreFile = parse_toml(&raw)?;
        if file.version != GRANTS_SCHEMA_VERSION {
            return Err(GrantStoreError::UnsupportedVersion(file.version));
        }
        let mut store = Self::new();
        store.next_revision = file.next_revision.max(1);
        for record in file.grants {
            store.next_revision = store
                .next_revision
                .max(record.grant_revision.saturating_add(1));
            store.entries.insert(
                (record.placement_id.clone(), record.rule_id.clone()),
                record,
            );
        }
        Ok(store)
    }

    pub fn save_atomic(&self, path: &Path) -> Result<(), GrantStoreError> {
        let file = GrantStoreFile {
            version: GRANTS_SCHEMA_VERSION,
            next_revision: self.next_revision,
            grants: self.entries.values().cloned().collect(),
        };
        let encoded = format_toml_pretty(&file)?;
        write_file_atomic_private(path, encoded.as_bytes())?;
        Ok(())
    }

    fn bump_revision(&mut self) -> u64 {
        let rev = self.next_revision.max(1);
        self.next_revision = rev.saturating_add(1);
        rev
    }

    pub fn set_decision(
        &mut self,
        target: GrantKey<'_>,
        binding: GrantBinding,
        decision: GrantDecision,
    ) -> Result<u64, GrantStoreError> {
        if target.placement_id.trim().is_empty() || target.rule_id.trim().is_empty() {
            return Err(GrantStoreError::InvalidKey(
                "placement_id and rule_id must be non-empty".to_owned(),
            ));
        }
        let rev = self.bump_revision();
        let record = GrantRecord {
            placement_id: target.placement_id.to_owned(),
            rule_id: target.rule_id.to_owned(),
            origin: binding.origin.into(),
            package_digest: binding.package_digest,
            normalized_rule_fingerprint: binding.normalized_rule_fingerprint,
            grant_revision: rev,
            decision,
        };
        self.entries.insert(
            (target.placement_id.to_owned(), target.rule_id.to_owned()),
            record,
        );
        Ok(rev)
    }

    #[must_use]
    pub fn record(&self, placement_id: &str, rule_id: &str) -> Option<&GrantRecord> {
        self.entries
            .get(&(placement_id.to_owned(), rule_id.to_owned()))
    }

    #[must_use]
    pub fn effective_decision(
        &self,
        placement_id: &str,
        rule_id: &str,
        binding: &GrantBinding,
    ) -> (GrantDecision, u64) {
        let Some(rec) = self.record(placement_id, rule_id) else {
            return (GrantDecision::Pending, 0);
        };
        if !rec.matches_binding(binding) {
            return (GrantDecision::Pending, rec.grant_revision);
        }
        (rec.decision, rec.grant_revision)
    }

    pub fn reconcile_binding(
        &mut self,
        placement_id: &str,
        rule_id: &str,
        binding: &GrantBinding,
    ) -> bool {
        let key = (placement_id.to_owned(), rule_id.to_owned());
        let Some(rec) = self.entries.get(&key) else {
            return false;
        };
        if rec.matches_binding(binding) {
            return false;
        }
        let rev = self.bump_revision();
        self.entries.insert(
            key,
            GrantRecord {
                placement_id: placement_id.to_owned(),
                rule_id: rule_id.to_owned(),
                origin: binding.origin.into(),
                package_digest: binding.package_digest.clone(),
                normalized_rule_fingerprint: binding.normalized_rule_fingerprint.clone(),
                grant_revision: rev,
                decision: GrantDecision::Pending,
            },
        );
        true
    }

    pub fn revoke_rule(&mut self, placement_id: &str, rule_id: &str) -> u64 {
        let rev = self.bump_revision();
        let key = (placement_id.to_owned(), rule_id.to_owned());
        if let Some(rec) = self.entries.get_mut(&key) {
            rec.decision = GrantDecision::Denied;
            rec.grant_revision = rev;
        }
        rev
    }

    pub fn revoke_placement(&mut self, placement_id: &str) -> u64 {
        let rev = self.bump_revision();
        for ((pid, _), rec) in &mut self.entries {
            if pid == placement_id {
                rec.decision = GrantDecision::Denied;
                rec.grant_revision = rev;
            }
        }
        rev
    }

    pub fn remove_placement(&mut self, placement_id: &str) {
        self.entries.retain(|(pid, _), _| pid != placement_id);
        let _ = self.bump_revision();
    }

    #[must_use]
    pub fn duplicate_placement_grants(&self, _source_id: &str, _new_id: &str) -> usize {
        0
    }

    #[must_use]
    pub fn import_settings_grants(&self, _placement_id: &str) -> usize {
        0
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[must_use]
pub fn resolve_grants_store_path(
    state_home: Option<&Path>,
    config_home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = state_home.filter(|p| !p.as_os_str().is_empty()) {
        return Some(dir.join("kylver").join(GRANTS_FILE_NAME));
    }
    if let Some(dir) = config_home.filter(|p| !p.as_os_str().is_empty()) {
        return Some(dir.join("kylver").join(GRANTS_FILE_NAME));
    }
    None
}

#[must_use]
pub fn default_grants_store_path() -> Option<PathBuf> {
    let state_home = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from);
    let config_home = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    if let Some(path) = resolve_grants_store_path(state_home.as_deref(), config_home.as_deref()) {
        return Some(path);
    }
    kylver_state_dir()
        .or_else(kylver_config_dir)
        .map(|dir| dir.join(GRANTS_FILE_NAME))
}
