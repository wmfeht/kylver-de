// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::path::Path;

use kylver_luau::ext_manifest::{SettingFieldKind, SettingFieldSchema};

use super::config::{
    DesktopWidgetConfigError, DesktopWidgetPlacement, DesktopWidgetsConfig, ExternalChangeStatus,
    load_config,
};

#[must_use]
pub fn filter_settings_for_luau(
    raw_settings: &BTreeMap<String, toml::Value>,
    schema: &[SettingFieldSchema],
) -> BTreeMap<String, serde_json::Value> {
    let mut out = BTreeMap::new();
    for field in schema {
        let Some(value) = raw_settings.get(&field.key) else {
            continue;
        };
        if let Some(json) = validate_setting_value(value, &field.kind) {
            out.insert(field.key.clone(), json);
        }
    }
    out
}

fn validate_setting_value(
    value: &toml::Value,
    kind: &SettingFieldKind,
) -> Option<serde_json::Value> {
    match kind {
        SettingFieldKind::Bool => value.as_bool().map(serde_json::Value::Bool),
        SettingFieldKind::Int { min, max, .. } => validate_int_setting(value, *min, *max),
        SettingFieldKind::Float { min, max, .. } => validate_float_setting(value, *min, *max),
        SettingFieldKind::String { .. } => value
            .as_str()
            .map(|s| serde_json::Value::String(s.to_owned())),
        SettingFieldKind::Enum { options } => validate_enum_setting(value, options),
        SettingFieldKind::StringList => value.as_array().and_then(|items| {
            items
                .iter()
                .map(|i| i.as_str().map(|s| serde_json::Value::String(s.to_owned())))
                .collect::<Option<Vec<_>>>()
                .map(serde_json::Value::Array)
        }),
        SettingFieldKind::ObjectList { .. } => None,
    }
}

fn validate_int_setting(
    value: &toml::Value,
    min: Option<i64>,
    max: Option<i64>,
) -> Option<serde_json::Value> {
    let n = value.as_integer()?;
    if min.is_some_and(|lo| n < lo) || max.is_some_and(|hi| n > hi) {
        return None;
    }
    Some(serde_json::Value::Number(n.into()))
}

fn validate_float_setting(
    value: &toml::Value,
    min: Option<f64>,
    max: Option<f64>,
) -> Option<serde_json::Value> {
    let n = match value {
        toml::Value::Float(f) => *f,
        toml::Value::Integer(i) => *i as f64,
        _ => return None,
    };
    if !n.is_finite() {
        return None;
    }
    if min.is_some_and(|lo| n < lo) || max.is_some_and(|hi| n > hi) {
        return None;
    }
    serde_json::Number::from_f64(n).map(serde_json::Value::Number)
}

fn validate_enum_setting(
    value: &toml::Value,
    options: &[kylver_luau::ext_manifest::EnumOption],
) -> Option<serde_json::Value> {
    let raw = value.as_str()?;
    let allowed = options.iter().any(|opt| opt.value == raw);
    allowed.then(|| serde_json::Value::String(raw.to_owned()))
}

pub fn merge_settings_preserving_unknown(
    existing: &mut BTreeMap<String, toml::Value>,
    updates: &BTreeMap<String, toml::Value>,
    schema: &[SettingFieldSchema],
) {
    let known: std::collections::BTreeSet<&str> = schema.iter().map(|s| s.key.as_str()).collect();
    for (k, v) in updates {
        if known.contains(k.as_str()) {
            existing.insert(k.clone(), v.clone());
        }
    }
}

#[must_use]
pub fn detect_conflicting_ids(
    live: &DesktopWidgetsConfig,
    external: &DesktopWidgetsConfig,
    draft: &DesktopWidgetsConfig,
) -> Vec<String> {
    let live_map = index_by_id(live);
    let ext_map = index_by_id(external);
    let draft_map = index_by_id(draft);
    let mut ids = std::collections::BTreeSet::new();
    ids.extend(live_map.keys().copied());
    ids.extend(ext_map.keys().copied());
    ids.extend(draft_map.keys().copied());

    ids.into_iter()
        .filter(|id| {
            let ext_changed = ext_map.get(id) != live_map.get(id);
            let draft_changed = draft_map.get(id) != live_map.get(id);
            ext_changed && draft_changed && ext_map.get(id) != draft_map.get(id)
        })
        .map(str::to_owned)
        .collect()
}

fn index_by_id(cfg: &DesktopWidgetsConfig) -> BTreeMap<&str, &DesktopWidgetPlacement> {
    cfg.widgets.iter().map(|w| (w.id.as_str(), w)).collect()
}

pub fn check_external_change(
    path: &Path,
    base_digest: &str,
    live: &DesktopWidgetsConfig,
    draft: &DesktopWidgetsConfig,
) -> Result<ExternalChangeStatus, DesktopWidgetConfigError> {
    let disk = load_config(path)?;
    if !disk.exists {
        return if base_digest.is_empty() {
            Ok(ExternalChangeStatus::Unchanged)
        } else {
            Ok(ExternalChangeStatus::Removed)
        };
    }
    if disk.digest == base_digest {
        return Ok(ExternalChangeStatus::Unchanged);
    }
    let conflicting_ids = detect_conflicting_ids(live, &disk.config, draft);
    Ok(ExternalChangeStatus::Modified {
        disk_digest: disk.digest,
        conflicting_ids,
    })
}
