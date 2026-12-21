// SPDX-License-Identifier: MIT

//! Persistent external theme & settings sync configuration (`~/.config/kylver/sync.toml`).

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use kylver_protocol::ipc::{SyncTargetMode, SyncToneOverride};
use kylver_tokens::{ThemeTone, XdgEnv};
use serde::{Deserialize, Deserializer, Serialize};

use crate::ServiceError;
use crate::config::write_file_atomic;

/// Default quiet-window debounce applied to automatic external sync triggers (milliseconds).
pub const DEFAULT_SYNC_DEBOUNCE_MS: u64 = 150;
/// Minimum allowed debounce delay in milliseconds.
pub const MIN_SYNC_DEBOUNCE_MS: u64 = 25;
/// Maximum allowed debounce delay in milliseconds.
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

/// Per-target user configuration stored under `[targets."<id>"]` in `sync.toml`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TargetUserConfig {
    /// Optional explicit activation mode (`auto`, `enabled`, or `disabled`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SyncTargetMode>,
    /// Optional per-target [`ThemeTone`] override (`None` inherits the global tone).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_tone"
    )]
    pub tone: Option<ThemeTone>,
    /// RuneShell-compatible inline setting overrides merged over manifest `[defaults]`.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub settings: serde_json::Map<String, serde_json::Value>,
}

impl TargetUserConfig {
    /// Returns a normalized copy with null JSON entries stripped so TOML serialization always
    /// succeeds cleanly.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        strip_json_nulls(&mut self.settings);
        self
    }

    /// Returns `true` when no mode, tone override, or setting overrides are configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mode.is_none() && self.tone.is_none() && self.settings.is_empty()
    }
}

/// User configuration for external theme & settings sync (`~/.config/kylver/sync.toml`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncConfig {
    /// Master toggle controlling whether external theme/settings sync is enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Whether changes to theme, wallpaper, input, or sync config automatically trigger sync.
    #[serde(default = "default_true")]
    pub auto_sync_on_change: bool,
    /// Debounce quiet window in milliseconds (`25..=5000`, default `150`).
    #[serde(default = "default_debounce_ms")]
    pub debounce_ms: u64,
    /// Global Strata-style [`ThemeTone`] applied to targets without a per-target override.
    #[serde(default)]
    pub tone: ThemeTone,
    /// User-installed (non-bundled) plugin IDs explicitly approved for `commands` reload hooks.
    #[serde(default)]
    pub trusted_exec_targets: Vec<String>,
    /// Per-target mode, tone override, and RuneShell-style inline setting overrides.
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

    /// Parses a [`SyncConfig`] from TOML text and normalizes bounds and collections.
    ///
    /// # Errors
    /// Returns [`ServiceError::Toml`] if the TOML syntax or field types are invalid.
    pub fn from_toml_str(raw: &str) -> Result<Self, ServiceError> {
        let parsed: Self = toml::from_str(raw)?;
        Ok(parsed.normalized())
    }

    /// Serializes this configuration to pretty-printed TOML with a trailing newline.
    ///
    /// # Errors
    /// Returns [`ServiceError::TomlSerialize`] if TOML serialization fails.
    pub fn to_toml_string_pretty(&self) -> Result<String, ServiceError> {
        let normalized = self.clone().normalized();
        let mut text = toml::to_string_pretty(&normalized)?;
        if !text.ends_with('\n') {
            text.push('\n');
        }
        Ok(text)
    }

    /// Loads `sync.toml` from `path`, returning `Ok(SyncConfig::default())` when the file does not
    /// exist yet.
    ///
    /// # Errors
    /// Returns [`ServiceError::Io`] or [`ServiceError::Toml`] if reading or parsing an existing
    /// file fails.
    pub fn load_from_path(path: &Path) -> Result<Self, ServiceError> {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(ServiceError::Io(err)),
        };
        Self::from_toml_str(&raw)
    }

    /// Persists this configuration atomically to `path` via `write_file_atomic`.
    ///
    /// # Errors
    /// Returns [`ServiceError::TomlSerialize`] or [`ServiceError::Io`] if serialization or atomic
    /// persistence fails.
    pub fn save_to_path(&self, path: &Path) -> Result<(), ServiceError> {
        let text = self.to_toml_string_pretty()?;
        write_file_atomic(path, text.as_bytes())
    }

    /// Returns a normalized copy with `debounce_ms` clamped to `25..=5000`, trusted target IDs
    /// trimmed and deduplicated, and per-target configs cleaned.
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

    /// Returns `true` if `target_id` is listed in [`Self::trusted_exec_targets`].
    #[must_use]
    pub fn is_trusted_exec_target(&self, target_id: &str) -> bool {
        self.trusted_exec_targets.iter().any(|id| id == target_id)
    }
}

/// Resolves the per-user `sync.toml` path for `xdg` (`$XDG_CONFIG_HOME/kylver/sync.toml` or
/// `~/.config/kylver/sync.toml`).
#[must_use]
pub fn sync_config_path_with_env(xdg: &XdgEnv) -> Option<PathBuf> {
    xdg.kylver_config_dir().map(|dir| dir.join("sync.toml"))
}

/// Resolves the default live `sync.toml` path (`~/.config/kylver/sync.toml`).
#[must_use]
pub fn default_sync_config_path() -> Option<PathBuf> {
    sync_config_path_with_env(&XdgEnv::from_env())
}
