// SPDX-License-Identifier: MIT

//! Extension descriptors and shell wire format compatibility.

use kylver_luau::SettingFieldSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Runtime health status of a Luau shell extension.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "message", rename_all = "kebab-case")]
pub enum ExtensionHealth {
    /// Extension loaded and running cleanly.
    #[default]
    Active,
    /// Widget derived from bar configuration because `kylver-shell` IPC is unreachable.
    Configured,
    /// Extension explicitly disabled by configuration.
    Disabled,
    /// Extension encountered a load or runtime Luau error.
    Error(String),
}

/// Descriptor for a discovered shell extension and its current settings values.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExtensionSettingsDescriptor {
    /// Stable extension identifier (e.g. `"kylver.clock"`).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Semver version string.
    #[serde(default)]
    pub version: String,
    /// Short summary of what the extension provides.
    #[serde(default)]
    pub description: String,
    /// Whether the extension is currently enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// `true` when this extension renders a bar widget that can be placed in 5-zone bar layout.
    #[serde(default)]
    pub is_bar_widget: bool,
    /// Current runtime health status.
    #[serde(default)]
    pub health: ExtensionHealth,
    /// Manifest-declared settings schema fields.
    #[serde(default)]
    pub settings_schema: Vec<SettingFieldSchema>,
    /// Current merged setting values as a JSON object.
    #[serde(default)]
    pub values: Value,
    /// Immutable bundled source directory when shipped with Kylver.
    #[serde(default)]
    pub bundled_dir: Option<PathBuf>,
    /// Per-user override directory under `~/.config/kylver/extensions/<id>`.
    #[serde(default)]
    pub user_dir: Option<PathBuf>,
    /// Entry script filename (typically `"init.luau"`).
    #[serde(default = "default_ext_entry")]
    pub entry_file: String,
}

const fn default_true() -> bool {
    true
}

fn default_ext_entry() -> String {
    "init.luau".to_owned()
}

/// Wire payload emitted by `kylver-shell-core`'s `"settings"` `"list-extensions"` command.
#[derive(Debug, Deserialize)]
struct ShellExtensionWire {
    id: String,
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    is_bar_widget: bool,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    error_message: Option<String>,
    #[serde(default)]
    error_traceback: Option<String>,
    #[serde(default)]
    health: Option<ExtensionHealth>,
    #[serde(default, alias = "settings_schema")]
    schema: Vec<SettingFieldSchema>,
    #[serde(default)]
    values: Value,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    dir_path: Option<PathBuf>,
    #[serde(default)]
    bundled_dir: Option<PathBuf>,
    #[serde(default)]
    user_dir: Option<PathBuf>,
    #[serde(default = "default_ext_entry")]
    entry_file: String,
}

/// Parses the JSON payload returned by `kylver-shell-core`'s `"settings"` `"list-extensions"`
/// command into typed [`ExtensionSettingsDescriptor`] entries.
#[must_use]
pub fn parse_shell_extensions_payload(
    data: &Value,
    config_root: &Path,
) -> Option<Vec<ExtensionSettingsDescriptor>> {
    let array = data
        .as_array()
        .or_else(|| data.get("extensions").and_then(Value::as_array))?;
    let mut out = Vec::with_capacity(array.len());
    for item in array {
        let wire: ShellExtensionWire = serde_json::from_value(item.clone()).ok()?;

        out.push(wire.into_descriptor(config_root));
    }
    Some(out)
}

impl ShellExtensionWire {
    fn into_descriptor(self, config_root: &Path) -> ExtensionSettingsDescriptor {
        let health = self.health.unwrap_or_else(|| match self.status.as_deref() {
            Some("error") => {
                ExtensionHealth::Error(extension_error(self.error_message, self.error_traceback))
            }
            Some("disabled") => ExtensionHealth::Disabled,
            Some("configured") => ExtensionHealth::Configured,
            Some("active") => ExtensionHealth::Active,
            _ if !self.enabled => ExtensionHealth::Disabled,
            _ => ExtensionHealth::Active,
        });
        let (bundled_dir, user_dir) = if self.source.as_deref() == Some("bundled") {
            (self.bundled_dir.or(self.dir_path), self.user_dir)
        } else {
            (self.bundled_dir, self.user_dir.or(self.dir_path))
        };
        let user_dir = user_dir.or_else(|| Some(config_root.join("extensions").join(&self.id)));
        let values = if self.values.is_object() {
            self.values
        } else {
            Value::Object(serde_json::Map::new())
        };

        ExtensionSettingsDescriptor {
            id: self.id,
            name: self.name,
            version: self.version,
            description: self.description,
            enabled: self.enabled,
            is_bar_widget: self.is_bar_widget,
            health,
            settings_schema: self.schema,
            values,
            bundled_dir,
            user_dir,
            entry_file: self.entry_file,
        }
    }
}

fn extension_error(message: Option<String>, traceback: Option<String>) -> String {
    match (message, traceback) {
        (Some(m), Some(tb)) if !tb.trim().is_empty() => format!("{m}\n\n{tb}"),
        (Some(m), _) => m,
        (None, Some(tb)) if !tb.trim().is_empty() => tb,
        _ => "Extension failed to load".to_owned(),
    }
}
