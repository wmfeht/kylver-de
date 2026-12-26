// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use kylver_protocol::ipc::{SyncTargetMode, SyncToneOverride};
use kylver_tokens::{ThemeTone, XdgEnv};
use serde::{Deserialize, Deserializer, Serialize};

use crate::ServiceError;
use crate::config::write_file_atomic;

pub const DEFAULT_SYNC_DEBOUNCE_MS: u64 = 150;
pub const MIN_SYNC_DEBOUNCE_MS: u64 = 25;
pub const MAX_SYNC_DEBOUNCE_MS: u64 = 5_000;

const fn default_true() -> bool {
    true
}

const fn default_debounce_ms() -> u64 {
    DEFAULT_SYNC_DEBOUNCE_MS
}

fn deserialize_optional_tone<'de, D>(deserializer: D) -> Result<Option<ThemeTone>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<SyncToneOverride>::deserialize(deserializer)?;
    Ok(raw.and_then(SyncToneOverride::as_tone))
}

fn strip_json_nulls(map: &mut serde_json::Map<String, serde_json::Value>) {
    map.retain(|_, v| !v.is_null());
    for value in map.values_mut() {
        strip_nested_nulls(value);
    }
}

fn strip_nested_nulls(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(obj) => strip_json_nulls(obj),
        serde_json::Value::Array(items) => {
            items.retain(|v| !v.is_null());
            for item in items {
                strip_nested_nulls(item);
            }
        }
        _ => {}
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TargetUserConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SyncTargetMode>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_tone"
    )]
    pub tone: Option<ThemeTone>,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub settings: serde_json::Map<String, serde_json::Value>,
}

impl TargetUserConfig {
    #[must_use]
    pub fn normalized(mut self) -> Self {
        strip_json_nulls(&mut self.settings);
        self
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mode.is_none() && self.tone.is_none() && self.settings.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub auto_sync_on_change: bool,
    #[serde(default = "default_debounce_ms")]
    pub debounce_ms: u64,
    #[serde(default)]
    pub tone: ThemeTone,
    #[serde(default)]
    pub trusted_exec_targets: Vec<String>,
    #[serde(default)]
    pub targets: BTreeMap<String, TargetUserConfig>,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_sync_on_change: true,
            debounce_ms: DEFAULT_SYNC_DEBOUNCE_MS,
            tone: ThemeTone::Default,
            trusted_exec_targets: Vec::new(),
            targets: BTreeMap::new(),
        }
    }
}

impl SyncConfig {
    #[must_use]
    pub fn paused() -> Self {
        Self {
            enabled: false,
            auto_sync_on_change: false,
            ..Self::default()
        }
    }

    pub fn from_toml_str(raw: &str) -> Result<Self, ServiceError> {
        let parsed: Self = toml::from_str(raw)?;
        Ok(parsed.normalized())
    }

    pub fn to_toml_string_pretty(&self) -> Result<String, ServiceError> {
        let normalized = self.clone().normalized();
        let mut text = toml::to_string_pretty(&normalized)?;
        if !text.ends_with('\n') {
            text.push('\n');
        }
        Ok(text)
    }

    pub fn load_from_path(path: &Path) -> Result<Self, ServiceError> {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(ServiceError::Io(err)),
        };
        Self::from_toml_str(&raw)
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), ServiceError> {
        let text = self.to_toml_string_pretty()?;
        write_file_atomic(path, text.as_bytes())
    }

    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.debounce_ms = self
            .debounce_ms
            .clamp(MIN_SYNC_DEBOUNCE_MS, MAX_SYNC_DEBOUNCE_MS);

        let mut seen = HashSet::new();
        self.trusted_exec_targets = self
            .trusted_exec_targets
            .iter()
            .map(|raw| raw.trim())
            .filter(|id| !id.is_empty() && seen.insert(*id))
            .map(str::to_owned)
            .collect();

        let mut cleaned_targets = BTreeMap::new();
        for (raw_id, target_cfg) in self.targets {
            let id = raw_id.trim().to_owned();
            if id.is_empty() {
                continue;
            }
            let normalized_cfg = target_cfg.normalized();
            if !normalized_cfg.is_empty() {
                cleaned_targets.insert(id, normalized_cfg);
            }
        }
        self.targets = cleaned_targets;
        self
    }

    #[must_use]
    pub fn is_trusted_exec_target(&self, target_id: &str) -> bool {
        self.trusted_exec_targets.iter().any(|id| id == target_id)
    }
}

#[must_use]
pub fn sync_config_path_with_env(xdg: &XdgEnv) -> Option<PathBuf> {
    xdg.kylver_config_dir().map(|dir| dir.join("sync.toml"))
}

#[must_use]
pub fn default_sync_config_path() -> Option<PathBuf> {
    sync_config_path_with_env(&XdgEnv::from_env())
}
