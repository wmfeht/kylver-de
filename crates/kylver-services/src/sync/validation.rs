// SPDX-License-Identifier: MIT

use crate::ServiceError;
use kylver_luau::{SettingFieldKind, SettingFieldSchema, SyncPlugin};

pub(super) fn validate_setting_update(
    target_id: &str,
    key: &str,
    value: &serde_json::Value,
    plugin: &SyncPlugin,
) -> Result<serde_json::Value, ServiceError> {
    let schema = &plugin.manifest().settings_schema;
    let defaults = &plugin.manifest().defaults;
    if value.is_null() {
        return Err(ServiceError::InvalidArgs(format!(
            "setting `{key}` on `{target_id}` must not be null"
        )));
    }

    if let Some(field) = schema.iter().find(|f| f.key == key) {
        return validate_value_for_field(target_id, key, value, &field.kind);
    }

    if !schema.is_empty() && !defaults.contains_key(key) {
        return Err(ServiceError::InvalidArgs(format!(
            "unknown setting `{key}` for sync target `{target_id}`"
        )));
    }

    Ok(value.clone())
}

fn validate_value_for_field(
    target_id: &str,
    key: &str,
    value: &serde_json::Value,
    kind: &SettingFieldKind,
) -> Result<serde_json::Value, ServiceError> {
    match kind {
        SettingFieldKind::Bool => value.as_bool().map(serde_json::Value::Bool).ok_or_else(|| {
            ServiceError::InvalidArgs(format!(
                "setting `{key}` on `{target_id}` expects a boolean"
            ))
        }),

        SettingFieldKind::Int { min, max, .. } => {
            validate_integer(target_id, key, value, (*min, *max))
        }
        SettingFieldKind::Float { min, max, .. } => {
            validate_float(target_id, key, value, (*min, *max))
        }
        SettingFieldKind::Enum { options } => {
            let s = value.as_str().ok_or_else(|| {
                ServiceError::InvalidArgs(format!(
                    "setting `{key}` on `{target_id}` expects an enum string"
                ))
            })?;
            if options.iter().any(|opt| opt.value == s) {
                Ok(serde_json::Value::String(s.to_owned()))
            } else {
                let allowed: Vec<&str> = options.iter().map(|opt| opt.value.as_str()).collect();
                Err(ServiceError::InvalidArgs(format!(
                    "invalid enum value `{s}` for `{key}` on `{target_id}` (expected one of: {})",
                    allowed.join(", ")
                )))
            }
        }
        SettingFieldKind::String { .. } => value
            .as_str()
            .map(|s| serde_json::Value::String(s.to_owned()))
            .ok_or_else(|| {
                ServiceError::InvalidArgs(format!(
                    "setting `{key}` on `{target_id}` expects a string"
                ))
            }),
        SettingFieldKind::StringList => validate_strings(target_id, key, value),
        SettingFieldKind::ObjectList { item_fields } => {
            validate_objects(target_id, key, value, item_fields)
        }
    }
}

fn validate_integer(
    target_id: &str,
    key: &str,
    value: &serde_json::Value,
    (min, max): (Option<i64>, Option<i64>),
) -> Result<serde_json::Value, ServiceError> {
    let raw = value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|u| i64::try_from(u).ok()))
        .ok_or_else(|| {
            ServiceError::InvalidArgs(format!(
                "setting `{key}` on `{target_id}` expects an integer"
            ))
        })?;
    let mut clamped = raw;
    if let Some(lo) = min {
        clamped = clamped.max(lo);
    }
    if let Some(hi) = max {
        clamped = clamped.min(hi);
    }
    Ok(serde_json::Value::Number(clamped.into()))
}

fn validate_float(
    target_id: &str,
    key: &str,
    value: &serde_json::Value,
    (min, max): (Option<f64>, Option<f64>),
) -> Result<serde_json::Value, ServiceError> {
    let raw = value.as_f64().filter(|f| f.is_finite()).ok_or_else(|| {
        ServiceError::InvalidArgs(format!(
            "setting `{key}` on `{target_id}` expects a finite number"
        ))
    })?;
    let mut clamped = raw;
    if let Some(lo) = min {
        clamped = clamped.max(lo);
    }
    if let Some(hi) = max {
        clamped = clamped.min(hi);
    }
    let num = serde_json::Number::from_f64(clamped).ok_or_else(|| {
        ServiceError::InvalidArgs(format!(
            "setting `{key}` on `{target_id}` produced a non-finite number"
        ))
    })?;
    Ok(serde_json::Value::Number(num))
}

fn validate_strings(
    target_id: &str,
    key: &str,
    value: &serde_json::Value,
) -> Result<serde_json::Value, ServiceError> {
    let arr = value.as_array().ok_or_else(|| {
        ServiceError::InvalidArgs(format!(
            "setting `{key}` on `{target_id}` expects an array of strings"
        ))
    })?;
    let mut cleaned = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or_else(|| {
            ServiceError::InvalidArgs(format!(
                "setting `{key}` on `{target_id}` expects only string elements"
            ))
        })?;
        cleaned.push(serde_json::Value::String(s.to_owned()));
    }
    Ok(serde_json::Value::Array(cleaned))
}

fn validate_objects(
    target_id: &str,
    key: &str,
    value: &serde_json::Value,
    item_fields: &[SettingFieldSchema],
) -> Result<serde_json::Value, ServiceError> {
    let arr = value.as_array().ok_or_else(|| {
        ServiceError::InvalidArgs(format!(
            "setting `{key}` on `{target_id}` expects an array of objects"
        ))
    })?;
    let mut cleaned = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item.as_object().ok_or_else(|| {
            ServiceError::InvalidArgs(format!(
                "setting `{key}` on `{target_id}` expects object entries"
            ))
        })?;
        let mut next_obj = serde_json::Map::new();
        for (sub_k, sub_v) in obj {
            if let Some(sub_field) = item_fields.iter().find(|f| &f.key == sub_k) {
                let validated = validate_value_for_field(target_id, sub_k, sub_v, &sub_field.kind)?;
                next_obj.insert(sub_k.clone(), validated);
            }
        }
        cleaned.push(serde_json::Value::Object(next_obj));
    }
    Ok(serde_json::Value::Array(cleaned))
}
