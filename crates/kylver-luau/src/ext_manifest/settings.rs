// SPDX-License-Identifier: MIT

use super::{HashSet, MAX_SCHEMA_DEPTH, SettingFieldKind, SettingFieldSchema};

/// Merges user setting `overrides` over manifest `defaults` and validates/clamps every key
/// described in `schema`.
///
/// - Keys not listed in `schema` are merged directly (`overrides` wins over `defaults`).
/// - Keys listed in `schema` are type-checked and clamped (`min`/`max`, allowed enum values,
///   string list element types, and depth-bounded recursive `object_list` item validation up to
///   [`MAX_SCHEMA_DEPTH`]).
/// - If a user override has an invalid type or disallowed enum value, resolution falls back
///   cleanly to the validated default from `defaults` (or a type-appropriate zero/first-option
///   fallback if `defaults` does not provide a valid value).
#[must_use]
pub fn resolve_and_validate_settings(
    defaults: &serde_json::Map<String, serde_json::Value>,
    schema: &[SettingFieldSchema],
    overrides: &serde_json::Map<String, serde_json::Value>,
) -> serde_json::Map<String, serde_json::Value> {
    resolve_and_validate_settings_depth(defaults, schema, overrides, 0)
}

fn resolve_and_validate_settings_depth(
    defaults: &serde_json::Map<String, serde_json::Value>,
    schema: &[SettingFieldSchema],
    overrides: &serde_json::Map<String, serde_json::Value>,
    depth: usize,
) -> serde_json::Map<String, serde_json::Value> {
    let mut resolved = defaults.clone();
    if depth > MAX_SCHEMA_DEPTH {
        return resolved;
    }

    let schema_keys: HashSet<&str> = schema.iter().map(|f| f.key.as_str()).collect();

    for (k, v) in overrides {
        if !schema_keys.contains(k.as_str()) {
            resolved.insert(k.clone(), v.clone());
        }
    }

    for field in schema {
        let validated_default = defaults
            .get(&field.key)
            .and_then(|v| sanitize_setting_value(v, &field.kind, depth))
            .unwrap_or_else(|| fallback_value_for_kind(&field.kind));

        let final_value = overrides
            .get(&field.key)
            .and_then(|v| sanitize_setting_value(v, &field.kind, depth))
            .unwrap_or(validated_default);

        resolved.insert(field.key.clone(), final_value);
    }

    resolved
}

fn sanitize_setting_value(
    value: &serde_json::Value,
    kind: &SettingFieldKind,
    depth: usize,
) -> Option<serde_json::Value> {
    match kind {
        SettingFieldKind::Bool => value.as_bool().map(serde_json::Value::Bool),
        SettingFieldKind::Int { min, max, .. } => {
            Some(clamp_i64(json_number_as_i64(value)?, *min, *max))
        }
        SettingFieldKind::Float { min, max, .. } => {
            clamp_f64(value.as_f64().filter(|v| v.is_finite())?, *min, *max)
        }
        SettingFieldKind::Enum { options } => {
            let raw = value.as_str()?;
            if options.iter().any(|opt| opt.value == raw) {
                Some(serde_json::Value::String(raw.to_owned()))
            } else {
                None
            }
        }
        SettingFieldKind::String { .. } => value
            .as_str()
            .map(|s| serde_json::Value::String(s.to_owned())),
        SettingFieldKind::StringList => {
            let items = value.as_array()?;
            if items.iter().all(serde_json::Value::is_string) {
                Some(serde_json::Value::Array(items.clone()))
            } else {
                None
            }
        }
        SettingFieldKind::ObjectList { item_fields } => {
            if depth >= MAX_SCHEMA_DEPTH {
                return None;
            }
            let items = value.as_array()?;
            let empty_defaults = serde_json::Map::new();
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let obj = item.as_object()?;
                let sanitized_obj = resolve_and_validate_settings_depth(
                    &empty_defaults,
                    item_fields,
                    obj,
                    depth + 1,
                );
                out.push(serde_json::Value::Object(sanitized_obj));
            }
            Some(serde_json::Value::Array(out))
        }
    }
}

fn json_number_as_i64(value: &serde_json::Value) -> Option<i64> {
    if let Some(i) = value.as_i64() {
        return Some(i);
    }
    if let Some(u) = value.as_u64() {
        return i64::try_from(u).ok();
    }
    let f = value.as_f64()?;
    if !f.is_finite() || f.fract() != 0.0 {
        return None;
    }
    if (i64::MIN as f64..i64::MAX as f64).contains(&f) {
        Some(f as i64)
    } else {
        None
    }
}

fn clamp_i64(raw: i64, min: Option<i64>, max: Option<i64>) -> serde_json::Value {
    let mut clamped = raw;
    if let Some(min_v) = min {
        clamped = clamped.max(min_v);
    }
    if let Some(max_v) = max {
        clamped = clamped.min(max_v);
    }
    serde_json::Value::from(clamped)
}

fn clamp_f64(raw: f64, min: Option<f64>, max: Option<f64>) -> Option<serde_json::Value> {
    let mut clamped = raw;
    if let Some(min_v) = min
        && min_v.is_finite()
    {
        clamped = clamped.max(min_v);
    }
    if let Some(max_v) = max
        && max_v.is_finite()
    {
        clamped = clamped.min(max_v);
    }
    serde_json::Number::from_f64(clamped).map(serde_json::Value::Number)
}

fn fallback_value_for_kind(kind: &SettingFieldKind) -> serde_json::Value {
    match kind {
        SettingFieldKind::Bool => serde_json::Value::Bool(false),
        SettingFieldKind::Int { min, max, .. } => clamp_i64(0, *min, *max),
        SettingFieldKind::Float { min, max, .. } => clamp_f64(0.0, *min, *max)
            .unwrap_or_else(|| serde_json::Value::Number(serde_json::Number::from(0))),
        SettingFieldKind::Enum { options } => serde_json::Value::String(
            options
                .first()
                .map(|opt| opt.value.clone())
                .unwrap_or_default(),
        ),
        SettingFieldKind::String { .. } => serde_json::Value::String(String::new()),
        SettingFieldKind::StringList | SettingFieldKind::ObjectList { .. } => {
            serde_json::Value::Array(Vec::new())
        }
    }
}
