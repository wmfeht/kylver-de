// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::config::{
    ConfigAnchor, DESKTOP_WIDGETS_CONFIG_VERSION, DesktopWidgetPlacement, is_finite_pair,
    is_positive_finite_size, is_unit_opacity, is_valid_identifier,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SanitizedWidgetExport {
    pub version: u32,
    pub id: String,
    pub plugin: String,
    pub anchor: ConfigAnchor,
    pub offset: [f32; 2],
    pub size: [f32; 2],
    pub z: i32,
    pub opacity: f32,
    pub interactive: bool,
    pub settings: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImportPreview {
    pub export: SanitizedWidgetExport,
    pub replaces_existing_id: bool,
    pub stripped_fields: Vec<&'static str>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ExportImportError {
    #[error("unsupported export version {0}")]
    UnsupportedVersion(u32),
    #[error("invalid widget identifier '{0}'")]
    InvalidIdentifier(String),
    #[error("invalid exported geometry: {0}")]
    InvalidGeometry(&'static str),
    #[error("confirmation required before replacing existing widget '{0}'")]
    ConfirmationRequired(String),
}

#[must_use]
pub fn sanitize_for_export(placement: &DesktopWidgetPlacement) -> SanitizedWidgetExport {
    let settings = sanitize_settings_map(&placement.settings);
    SanitizedWidgetExport {
        version: DESKTOP_WIDGETS_CONFIG_VERSION,
        id: placement.id.clone(),
        plugin: placement.plugin.clone(),
        anchor: placement.anchor,
        offset: placement.offset,
        size: placement.size,
        z: placement.z,
        opacity: placement.opacity,
        interactive: placement.interactive,
        settings,
    }
}

fn sanitize_settings_map(raw: &BTreeMap<String, toml::Value>) -> BTreeMap<String, toml::Value> {
    raw.iter()
        .filter(|(key, val)| !is_sensitive_or_local_key(key) && !contains_absolute_path(val))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn is_sensitive_or_local_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "output"
            | "output_id"
            | "permissions"
            | "grants"
            | "live_data"
            | "model"
            | "cached_assets"
            | "cache_dir"
            | "asset_path"
            | "private"
    )
}

fn contains_absolute_path(value: &toml::Value) -> bool {
    match value {
        toml::Value::String(s) => s.starts_with('/') || s.starts_with("~/"),
        toml::Value::Array(items) => items.iter().any(contains_absolute_path),
        toml::Value::Table(map) => map.values().any(contains_absolute_path),
        _ => false,
    }
}

pub fn preview_import(
    export: &SanitizedWidgetExport,
    existing_ids: &BTreeSet<String>,
) -> Result<ImportPreview, ExportImportError> {
    validate_export(export)?;
    let replaces_existing_id = existing_ids.contains(&export.id);
    Ok(ImportPreview {
        export: export.clone(),
        replaces_existing_id,
        stripped_fields: vec![
            "output",
            "permissions",
            "live_data",
            "model",
            "cached_assets",
            "absolute_paths",
        ],
    })
}

pub fn apply_import(
    export: &SanitizedWidgetExport,
    target_output: &str,
    existing_ids: &BTreeSet<String>,
    confirm_replace: bool,
) -> Result<DesktopWidgetPlacement, ExportImportError> {
    let preview = preview_import(export, existing_ids)?;
    if preview.replaces_existing_id && !confirm_replace {
        return Err(ExportImportError::ConfirmationRequired(export.id.clone()));
    }
    let clean_settings = sanitize_settings_map(&export.settings);
    Ok(DesktopWidgetPlacement {
        id: export.id.clone(),
        plugin: export.plugin.clone(),
        output: target_output.to_owned(),
        workspace: "all".to_owned(),
        anchor: export.anchor,
        offset: export.offset,
        size: export.size,
        z: export.z,
        opacity: export.opacity,
        interactive: export.interactive,
        enabled: true,
        private: false,
        settings: clean_settings,
    })
}

fn validate_export(export: &SanitizedWidgetExport) -> Result<(), ExportImportError> {
    if export.version != DESKTOP_WIDGETS_CONFIG_VERSION {
        return Err(ExportImportError::UnsupportedVersion(export.version));
    }
    if !is_valid_identifier(&export.id) {
        return Err(ExportImportError::InvalidIdentifier(export.id.clone()));
    }
    if !is_valid_identifier(&export.plugin) {
        return Err(ExportImportError::InvalidIdentifier(export.plugin.clone()));
    }
    if !is_finite_pair(export.offset) {
        return Err(ExportImportError::InvalidGeometry("offset must be finite"));
    }
    if !is_positive_finite_size(export.size) {
        return Err(ExportImportError::InvalidGeometry("size must be positive"));
    }
    if !is_unit_opacity(export.opacity) {
        return Err(ExportImportError::InvalidGeometry(
            "opacity must be in [0, 1]",
        ));
    }
    Ok(())
}
