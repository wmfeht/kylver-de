// SPDX-License-Identifier: MIT

use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    error::LuauError,
    ext_manifest::{SettingFieldKind, SettingFieldSchema, validate_settings_schema},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    Layout,
    Extension,
    Workflow,
    Decoration,
    Sync,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Capability {
    #[serde(rename = "window.manage")]
    WindowManage,
    #[serde(rename = "window.resize")]
    WindowResize,
    #[serde(rename = "process.spawn")]
    ProcessSpawn,
    #[serde(rename = "session.control")]
    SessionControl,
    #[serde(rename = "hardware.control")]
    HardwareControl,
    #[serde(rename = "shell.control")]
    ShellControl,
}

impl Capability {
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FocusPolicy {
    #[default]
    #[serde(alias = "sloppy", alias = "mouseover", alias = "focus-follows-mouse")]
    Hover,
    #[serde(alias = "click-to-focus")]
    Click,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DefaultValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayoutRuntime {
    Dock,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    pub kind: PluginKind,
    #[serde(default = "default_entry")]
    pub entry: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub focus_policy: FocusPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<LayoutRuntime>,
    #[serde(default)]
    pub capabilities: Vec<Capability>,
    #[serde(default)]
    pub defaults: BTreeMap<String, DefaultValue>,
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

    pub fn validate(&self) -> Result<(), LuauError> {
        if self.id.trim().is_empty() {
            return Err(LuauError::InvalidManifest {
                id: "<empty>".to_owned(),
                message: "manifest `id` must not be empty".to_owned(),
            });
        }
        if self.runtime.is_some() && self.kind != PluginKind::Layout {
            return Err(LuauError::InvalidManifest {
                id: self.id.clone(),
                message: "only layouts may require a runtime".to_owned(),
            });
        }
        self.validate_entry()?;
        validate_settings_schema(&self.id, &self.settings_schema)?;
        if self.kind == PluginKind::Layout {
            self.validate_layout_settings()?;
        }
        Ok(())
    }

    fn validate_entry(&self) -> Result<(), LuauError> {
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

    fn validate_layout_settings(&self) -> Result<(), LuauError> {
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
        Ok(())
    }

    #[must_use]
    pub fn has_capability(&self, cap: Capability) -> bool {
        self.capabilities.contains(&cap)
    }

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
    fn layout_runtime_is_optional_and_restricted_to_known_services() {
        assert_eq!(
            layout_manifest("")
                .expect("layout without a runtime")
                .runtime,
            None
        );
        assert_eq!(
            layout_manifest(r#"runtime = "dock""#)
                .expect("layout with dock")
                .runtime,
            Some(LayoutRuntime::Dock)
        );
        let raw = r#"id = "example"
name = "Example"
kind = "layout"
runtime = "/bin/sh""#;
        assert!(toml::from_str::<PluginManifest>(raw).is_err());
        let mut extension = layout_manifest(r#"runtime = "dock""#).expect("dock manifest");
        extension.kind = PluginKind::Extension;
        assert!(extension.validate().is_err());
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
