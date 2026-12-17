// SPDX-License-Identifier: MIT

use super::{EnumOption, HashSet, MAX_SCHEMA_DEPTH, SettingFieldKind, SettingFieldSchema};

pub(super) fn validate(fields: &[SettingFieldSchema], depth: usize) -> Result<(), String> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(format!(
            "settings_schema exceeded maximum nesting depth ({MAX_SCHEMA_DEPTH})"
        ));
    }
    let mut seen_keys = HashSet::new();
    for field in fields {
        validate_identity(field, &mut seen_keys)?;
        validate_kind(&field.key, &field.kind, depth)?;
    }
    Ok(())
}

fn valid_key(key: &str) -> bool {
    let trimmed = key.trim();
    !trimmed.is_empty() && trimmed == key && !key.contains('\0')
}

fn validate_identity<'a>(
    field: &'a SettingFieldSchema,
    seen: &mut HashSet<&'a str>,
) -> Result<(), String> {
    let key = &field.key;
    if !valid_key(key) {
        return Err(format!(
            "settings_schema field key '{key}' must be non-empty without leading/trailing whitespace or NUL bytes"
        ));
    }
    if !seen.insert(key) {
        return Err(format!("duplicate settings_schema key '{key}'"));
    }
    if field.label.trim().is_empty() {
        return Err(format!(
            "settings_schema field '{key}' must have a non-empty 'label'"
        ));
    }
    Ok(())
}

fn validate_kind(key: &str, kind: &SettingFieldKind, depth: usize) -> Result<(), String> {
    match kind {
        SettingFieldKind::Int { min, max, step, .. } => validate_bounds(key, *min, *max, *step),
        SettingFieldKind::Float { min, max, step, .. } => {
            validate_finite(key, [("min", *min), ("max", *max), ("step", *step)])?;
            validate_bounds(key, *min, *max, *step)
        }
        SettingFieldKind::Enum { options } => validate_options(key, options),
        SettingFieldKind::ObjectList { item_fields } => {
            if item_fields.is_empty() {
                return Err(format!(
                    "settings_schema object_list field '{key}' must define at least one item_field"
                ));
            }
            validate(item_fields, depth + 1)
        }
        SettingFieldKind::Bool | SettingFieldKind::String { .. } | SettingFieldKind::StringList => {
            Ok(())
        }
    }
}

fn validate_finite(key: &str, values: [(&str, Option<f64>); 3]) -> Result<(), String> {
    for (name, val) in values {
        if let Some(v) = val
            && !v.is_finite()
        {
            return Err(format!(
                "settings_schema field '{key}' has non-finite {name} ({v})"
            ));
        }
    }
    Ok(())
}

fn validate_bounds<T: PartialOrd + std::fmt::Display + From<i32>>(
    key: &str,
    min: Option<T>,
    max: Option<T>,
    step: Option<T>,
) -> Result<(), String> {
    if let (Some(min), Some(max)) = (min, max)
        && min > max
    {
        return Err(format!(
            "settings_schema field '{key}' has min ({min}) > max ({max})"
        ));
    }
    if let Some(step) = step
        && step <= T::from(0)
    {
        return Err(format!(
            "settings_schema field '{key}' has non-positive step ({step})"
        ));
    }
    Ok(())
}

fn validate_options(key: &str, options: &[EnumOption]) -> Result<(), String> {
    if options.is_empty() {
        return Err(format!(
            "settings_schema enum field '{key}' must define at least one option"
        ));
    }
    let mut seen = HashSet::new();
    for opt in options {
        let value = &opt.value;
        if value.trim().is_empty() {
            return Err(format!(
                "settings_schema enum field '{key}' contains an option with an empty value"
            ));
        }
        if opt.label.trim().is_empty() {
            return Err(format!(
                "settings_schema enum field '{key}' option '{value}' must have a non-empty label"
            ));
        }
        if !seen.insert(value.as_str()) {
            return Err(format!(
                "settings_schema enum field '{key}' contains duplicate option value '{value}'"
            ));
        }
    }
    Ok(())
}
