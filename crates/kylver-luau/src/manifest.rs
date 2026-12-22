// SPDX-License-Identifier: MIT

//! Plugin manifest schema (`manifest.toml`) shared by layouts, shell extensions, and workflows.

use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    error::LuauError,
    ext_manifest::{SettingFieldKind, SettingFieldSchema, validate_settings_schema},
};

/// Category of `.luau` plugin loaded by `kylver-de`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    /// Compositor layout engine returning transform-rich `WindowPose` maps.
    Layout,
    /// Out-of-process shell bar/panel/HUD extension.
    Extension,
    /// Capability-gated user workflow / keybind script.
    Workflow,
    /// Declarative in-compositor window decoration pack (borders, shadows, glow).
    Decoration,
    /// Sandboxed external application theme and settings sync reducer.
    Sync,
}

/// Fine-grained capability declared in `manifest.toml` and enforced at runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Capability {
    /// Manage window lifecycle, focus, ordering, and floating state.
    #[serde(rename = "window.manage")]
    WindowManage,
    /// Resize focused windows and adjust tiled master/stack split ratios.
    #[serde(rename = "window.resize")]
    WindowResize,
    /// Spawn child processes inside the Wayland session.
    #[serde(rename = "process.spawn")]
    ProcessSpawn,
    /// Control compositor session lifecycle (e.g. quit/reload/lock).
    #[serde(rename = "session.control")]
    SessionControl,
    /// Control desktop audio volume, mute, MPRIS2 media transport, and backlight brightness.
    #[serde(rename = "hardware.control")]
    HardwareControl,
    /// Toggle shell surfaces, modals, and notification controls.
    #[serde(rename = "shell.control")]
    ShellControl,
}

impl Capability {
    /// Returns the canonical string identifier used in `manifest.toml`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WindowManage => "window.manage",
            Self::WindowResize => "window.resize",
            Self::ProcessSpawn => "process.spawn",
            Self::SessionControl => "session.control",
            Self::HardwareControl => "hardware.control",
            Self::ShellControl => "shell.control",
        }
    }
}

/// Pointer focus policy declared by a layout plugin in `manifest.toml`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FocusPolicy {
    /// Focus follows mouseover (default for tiling layouts such as `master`, `dwindle`, `scroll`).
    #[default]
    #[serde(alias = "sloppy", alias = "mouseover", alias = "focus-follows-mouse")]
    Hover,
    /// Focus changes only on pointer click (used by floating layouts such as `kylver.floating`).
    #[serde(alias = "click-to-focus")]
    Click,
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
    /// Optional icon identifier or glyph shown in the top bar workspace switcher when this layout
    /// is active (e.g. `"layout-master"`, `"layout-dwindle"`, `"layout-scroll"`, or a custom glyph).
    #[serde(default)]
    pub icon: Option<String>,
    /// Pointer focus policy for layout plugins (`"hover"` for tiling, `"click"` for floating).
    #[serde(default)]
    pub focus_policy: FocusPolicy,
    /// Capabilities granted to this plugin (checked before executing emitted actions).
    #[serde(default)]
    pub capabilities: Vec<Capability>,
    /// Optional default parameters passed to the plugin as `ctx.defaults`.
    #[serde(default)]
    pub defaults: BTreeMap<String, DefaultValue>,
    /// Optional declarative settings schema for Settings UI forms.
    #[serde(default)]
    pub settings_schema: Vec<SettingFieldSchema>,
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
        validate_settings_schema(&self.id, &self.settings_schema)?;
        if self.kind == PluginKind::Layout {
            for field in &self.settings_schema {
                if matches!(
                    field.kind,
                    SettingFieldKind::StringList | SettingFieldKind::ObjectList { .. }
                ) {
                    return Err(LuauError::InvalidManifest {
                        id: self.id.clone(),
                        message: format!(
                            "layout settings_schema field `{}` does not support list kinds",
                            field.key
                        ),
                    });
                }
            }
        }
        Ok(())
    }

    /// Returns `true` if `cap` is declared in this plugin's `capabilities` list.
    #[must_use]
    pub fn has_capability(&self, cap: Capability) -> bool {
        self.capabilities.contains(&cap)
    }

    /// Resolves the full path to the plugin's entry `.luau` file inside `plugin_dir`.
    #[must_use]
    pub fn entry_path(&self, plugin_dir: &Path) -> PathBuf {
        plugin_dir.join(&self.entry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout_manifest(schema_toml: &str) -> Result<PluginManifest, LuauError> {
        let raw = format!(
            "id = \"test.layout\"\nname = \"Test Layout\"\nkind = \"layout\"\n\n{schema_toml}"
        );
        let manifest: PluginManifest = toml::from_str(&raw).expect("parse manifest");
        manifest.validate()?;
        Ok(manifest)
    }

    #[test]
    fn layout_manifest_rejects_list_settings_schema_kinds() {
        let string_list = layout_manifest(
            "[[settings_schema]]\nkey = \"tags\"\nlabel = \"Tags\"\ntype = \"string_list\"\n",
        );
        assert!(string_list.is_err());

        let object_list = layout_manifest(
            "[[settings_schema]]\nkey = \"rules\"\nlabel = \"Rules\"\ntype = \"object_list\"\n[[settings_schema.item_fields]]\nkey = \"name\"\nlabel = \"Name\"\ntype = \"string\"\n",
        );
        assert!(object_list.is_err());
    }

    #[test]
    fn layout_manifest_accepts_scalar_settings_schema_kinds() {
        let scalar = layout_manifest(
            "[[settings_schema]]\nkey = \"ratio\"\nlabel = \"Ratio\"\ntype = \"float\"\nmin = 0.1\nmax = 0.9\n\n[[settings_schema]]\nkey = \"enabled\"\nlabel = \"Enabled\"\ntype = \"bool\"\n",
        );
        assert!(scalar.is_ok());
    }
}
