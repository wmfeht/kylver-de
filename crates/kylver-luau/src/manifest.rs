//! Plugin manifest schema (`manifest.toml`) shared by layouts, shell extensions, and workflows.

use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::error::LuauError;

/// Category of `.luau` plugin loaded by `kylver-de`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    /// Compositor layout engine returning transform-rich `WindowPose` maps.
    Layout,
    /// Out-of-process shell bar/panel/HUD extension.
    Extension,
    /// Capability-gated user workflow script.
    Workflow,
}

/// Optional numeric/boolean defaults declared in `[defaults]` inside `manifest.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DefaultValue {
    /// Boolean default.
    Bool(bool),
    /// Signed integer default.
    Int(i64),
    /// Floating-point default.
    Float(f64),
    /// String default.
    String(String),
}

/// Parsed `manifest.toml` describing a `.luau` plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginManifest {
    /// Reverse-DNS style unique identifier (e.g. `"kylver.master"`).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Semantic version string.
    #[serde(default = "default_version")]
    pub version: String,
    /// Plugin category.
    pub kind: PluginKind,
    /// Relative path to the entry `.luau` module inside the plugin directory.
    #[serde(default = "default_entry")]
    pub entry: String,
    /// Optional description shown in tooling and settings.
    #[serde(default)]
    pub description: String,
    /// Optional default parameters passed to the plugin as `ctx.defaults`.
    #[serde(default)]
    pub defaults: BTreeMap<String, DefaultValue>,
}

fn default_version() -> String {
    "0.1.0".to_owned()
}

fn default_entry() -> String {
    "layout.luau".to_owned()
}

impl PluginManifest {
    /// Loads and validates a `manifest.toml` from disk.
    ///
    /// # Errors
    /// Returns [`LuauError::Io`], [`LuauError::ManifestParse`], or [`LuauError::InvalidManifest`].
    pub fn from_file(path: &Path) -> Result<Self, LuauError> {
        let raw = std::fs::read_to_string(path).map_err(|source| LuauError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let manifest: Self = toml::from_str(&raw).map_err(|source| LuauError::ManifestParse {
            path: path.to_path_buf(),
            source,
        })?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Validates manifest fields and ensures `entry` cannot escape the plugin directory.
    ///
    /// # Errors
    /// Returns [`LuauError::InvalidManifest`] if `id` is empty or `entry` is unsafe.
    pub fn validate(&self) -> Result<(), LuauError> {
        if self.id.trim().is_empty() {
            return Err(LuauError::InvalidManifest {
                id: "<empty>".to_owned(),
                message: "manifest `id` must not be empty".to_owned(),
            });
        }
        let entry_path = Path::new(&self.entry);
        if entry_path.is_absolute()
            || entry_path.components().any(|c| {
                matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            return Err(LuauError::InvalidManifest {
                id: self.id.clone(),
                message: format!(
                    "entry `{}` must stay inside the plugin directory",
                    self.entry
                ),
            });
        }
        Ok(())
    }

    /// Resolves the full path to the plugin's entry `.luau` file inside `plugin_dir`.
    #[must_use]
    pub fn entry_path(&self, plugin_dir: &Path) -> PathBuf {
        plugin_dir.join(&self.entry)
    }
}
