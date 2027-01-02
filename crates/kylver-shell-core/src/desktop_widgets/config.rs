// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use kylver_core::desktop_widgets::placement::WidgetAnchor;
use kylver_services::io_host::read_regular_file_utf8;
use kylver_services::{
    format_toml_pretty, kylver_config_dir, parse_toml, write_file_atomic_private,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub const DESKTOP_WIDGETS_CONFIG_FILE: &str = "desktop-widgets.toml";
pub const DESKTOP_WIDGETS_CONFIG_VERSION: u32 = 1;
pub const NO_DESKTOP_WIDGETS_ENV_VAR: &str = "KYLVER_NO_DESKTOP_WIDGETS";
pub const MAX_CONFIG_FILE_BYTES: u64 = 1024 * 1024;
pub const MAX_WIDGETS_PER_OUTPUT: usize = 16;
pub const MAX_WIDGETS_SESSION_WIDE: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConfigAnchor {
    #[default]
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl From<ConfigAnchor> for WidgetAnchor {
    fn from(value: ConfigAnchor) -> Self {
        match value {
            ConfigAnchor::TopLeft => Self::TopLeft,
            ConfigAnchor::TopCenter => Self::TopCenter,
            ConfigAnchor::TopRight => Self::TopRight,
            ConfigAnchor::CenterLeft => Self::CenterLeft,
            ConfigAnchor::Center => Self::Center,
            ConfigAnchor::CenterRight => Self::CenterRight,
            ConfigAnchor::BottomLeft => Self::BottomLeft,
            ConfigAnchor::BottomCenter => Self::BottomCenter,
            ConfigAnchor::BottomRight => Self::BottomRight,
        }
    }
}

impl From<WidgetAnchor> for ConfigAnchor {
    fn from(value: WidgetAnchor) -> Self {
        match value {
            WidgetAnchor::TopLeft => Self::TopLeft,
            WidgetAnchor::TopCenter => Self::TopCenter,
            WidgetAnchor::TopRight => Self::TopRight,
            WidgetAnchor::CenterLeft => Self::CenterLeft,
            WidgetAnchor::Center => Self::Center,
            WidgetAnchor::CenterRight => Self::CenterRight,
            WidgetAnchor::BottomLeft => Self::BottomLeft,
            WidgetAnchor::BottomCenter => Self::BottomCenter,
            WidgetAnchor::BottomRight => Self::BottomRight,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopWidgetPlacement {
    pub id: String,
    pub plugin: String,
    #[serde(default = "default_output")]
    pub output: String,
    #[serde(default = "default_workspace")]
    pub workspace: String,
    #[serde(default)]
    pub anchor: ConfigAnchor,
    #[serde(default)]
    pub offset: [f32; 2],
    #[serde(default = "default_size")]
    pub size: [f32; 2],
    #[serde(default = "default_z")]
    pub z: i32,
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    #[serde(default)]
    pub interactive: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub private: bool,
    #[serde(default)]
    pub settings: BTreeMap<String, toml::Value>,
}

fn default_output() -> String {
    "primary".to_owned()
}

fn default_workspace() -> String {
    "all".to_owned()
}

const fn default_size() -> [f32; 2] {
    [320.0, 200.0]
}

const fn default_z() -> i32 {
    10
}

const fn default_opacity() -> f32 {
    1.0
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopWidgetsConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub pause_animations: bool,
    #[serde(default)]
    pub widgets: Vec<DesktopWidgetPlacement>,
}

const fn default_version() -> u32 {
    DESKTOP_WIDGETS_CONFIG_VERSION
}

impl Default for DesktopWidgetsConfig {
    fn default() -> Self {
        Self {
            version: DESKTOP_WIDGETS_CONFIG_VERSION,
            enabled: false,
            pause_animations: false,
            widgets: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoadedConfig {
    pub config: DesktopWidgetsConfig,
    pub digest: String,
    pub exists: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalChangeStatus {
    Unchanged,
    Modified {
        disk_digest: String,
        conflicting_ids: Vec<String>,
    },
    Removed,
}

#[derive(Debug, Error)]
pub enum DesktopWidgetConfigError {
    #[error("desktop widgets config I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("desktop widgets config service error: {0}")]
    Service(#[from] kylver_services::ServiceError),
    #[error("unsupported desktop widgets config version: {0}")]
    UnsupportedVersion(u32),
    #[error("duplicate desktop widget id '{0}'")]
    DuplicateId(String),
    #[error("invalid desktop widget placement '{id}': {reason}")]
    InvalidPlacement { id: String, reason: String },
}

#[must_use]
pub fn is_desktop_widgets_disabled(cli_flag: bool, env_value: Option<&str>) -> bool {
    if cli_flag {
        return true;
    }
    env_value.is_some_and(|raw| {
        let normalized = raw.trim().to_ascii_lowercase();
        !normalized.is_empty() && !matches!(normalized.as_str(), "0" | "false" | "no" | "off")
    })
}

#[must_use]
pub fn is_desktop_widgets_disabled_from_env(cli_flag: bool) -> bool {
    let env_val = std::env::var(NO_DESKTOP_WIDGETS_ENV_VAR).ok();
    is_desktop_widgets_disabled(cli_flag, env_val.as_deref())
}

#[must_use]
pub fn default_config_path() -> Option<PathBuf> {
    kylver_config_dir().map(|dir| dir.join(DESKTOP_WIDGETS_CONFIG_FILE))
}

#[must_use]
pub fn resolve_config_path(xdg_config_home: Option<&Path>) -> Option<PathBuf> {
    xdg_config_home
        .filter(|p| !p.as_os_str().is_empty())
        .map(|dir| dir.join("kylver").join(DESKTOP_WIDGETS_CONFIG_FILE))
}

#[must_use]
pub fn content_digest(bytes: &[u8]) -> String {
    let hash = Sha256::digest(bytes);
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn load_config(path: &Path) -> Result<LoadedConfig, DesktopWidgetConfigError> {
    match std::fs::symlink_metadata(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LoadedConfig {
                config: DesktopWidgetsConfig::default(),
                digest: String::new(),
                exists: false,
            });
        }
        Err(err) => return Err(DesktopWidgetConfigError::Io(err)),
        Ok(meta) if !meta.is_file() => {
            return Err(DesktopWidgetConfigError::InvalidPlacement {
                id: String::new(),
                reason: "config path must be a regular file".to_owned(),
            });
        }
        Ok(_) => {}
    }
    let raw = read_regular_file_utf8(path, MAX_CONFIG_FILE_BYTES)?;
    let config = parse_and_validate_config(&raw)?;
    Ok(LoadedConfig {
        config,
        digest: content_digest(raw.as_bytes()),
        exists: true,
    })
}

pub fn parse_and_validate_config(
    raw: &str,
) -> Result<DesktopWidgetsConfig, DesktopWidgetConfigError> {
    let config: DesktopWidgetsConfig = parse_toml(raw)?;
    validate_config(&config)?;
    Ok(config)
}

pub fn validate_config(config: &DesktopWidgetsConfig) -> Result<(), DesktopWidgetConfigError> {
    if config.version != DESKTOP_WIDGETS_CONFIG_VERSION {
        return Err(DesktopWidgetConfigError::UnsupportedVersion(config.version));
    }
    let mut seen = BTreeSet::new();
    for widget in &config.widgets {
        validate_placement(widget)?;
        if !seen.insert(widget.id.as_str()) {
            return Err(DesktopWidgetConfigError::DuplicateId(widget.id.clone()));
        }
    }
    Ok(())
}

pub fn validate_placement(w: &DesktopWidgetPlacement) -> Result<(), DesktopWidgetConfigError> {
    let bad = |reason: &str| DesktopWidgetConfigError::InvalidPlacement {
        id: w.id.clone(),
        reason: reason.to_owned(),
    };
    if w.id.trim().is_empty() || !is_valid_identifier(&w.id) {
        return Err(bad("id must be non-empty ASCII alphanumeric/./-/_"));
    }
    if w.plugin.trim().is_empty() || !is_valid_identifier(&w.plugin) {
        return Err(bad("plugin must be non-empty ASCII alphanumeric/./-/_"));
    }
    if w.output.trim().is_empty() {
        return Err(bad("output must not be empty"));
    }
    if w.workspace.trim().is_empty() {
        return Err(bad("workspace must not be empty"));
    }
    validate_geometry_fields(w, &bad)
}

fn validate_geometry_fields(
    w: &DesktopWidgetPlacement,
    bad: &impl Fn(&str) -> DesktopWidgetConfigError,
) -> Result<(), DesktopWidgetConfigError> {
    if !is_finite_pair(w.offset) {
        return Err(bad("offset must be finite"));
    }
    if !is_positive_finite_size(w.size) {
        return Err(bad("size must be finite and positive"));
    }
    if !is_unit_opacity(w.opacity) {
        return Err(bad("opacity must be within [0, 1]"));
    }
    Ok(())
}

#[must_use]
pub(crate) fn is_finite_pair(pair: [f32; 2]) -> bool {
    pair[0].is_finite() && pair[1].is_finite()
}

#[must_use]
pub(crate) fn is_positive_finite_size(size: [f32; 2]) -> bool {
    is_finite_pair(size) && size[0] > 0.0 && size[1] > 0.0
}

#[must_use]
pub(crate) fn is_unit_opacity(opacity: f32) -> bool {
    opacity.is_finite() && (0.0..=1.0).contains(&opacity)
}

#[must_use]
pub fn is_valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

pub fn save_config_atomic(
    path: &Path,
    config: &DesktopWidgetsConfig,
) -> Result<String, DesktopWidgetConfigError> {
    validate_config(config)?;
    let encoded = format_toml_pretty(config)?;
    write_file_atomic_private(path, encoded.as_bytes())?;
    Ok(content_digest(encoded.as_bytes()))
}
