// SPDX-License-Identifier: MIT

use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, Value as TomlValue};

use super::has_non_null_patch_entry;
use crate::ServiceError;

/// Format-preserving, comment-preserving deep TOML merge backed by [`toml_edit::DocumentMut`].
///
/// - `null` values in `patch` remove the corresponding key (without creating empty tables when a
///   nested patch contains only `null` removals for a table that does not yet exist).
/// - Nested JSON objects merge recursively into existing TOML tables (or inline tables).
/// - Dot-separated key paths listed in `append_arrays` (e.g. `"general.import"`) preserve all
///   existing array elements in order and append only elements from the patch array not already
///   present.
/// - Unrelated user tables, keys, whitespace, and comments survive intact.
///
/// # Errors
/// Returns [`ServiceError::Config`] if `existing` is invalid TOML or `patch` contains values that
/// cannot be represented in TOML (such as `null` inside an array or non-finite floats).
pub fn apply_toml_merge(
    existing: Option<&str>,
    patch: &serde_json::Map<String, serde_json::Value>,
    append_arrays: &[String],
) -> Result<String, ServiceError> {
    let mut doc = match existing {
        Some(raw) if !raw.trim().is_empty() => raw
            .parse::<DocumentMut>()
            .map_err(|err| ServiceError::Config(format!("TOML parse error: {err}")))?,
        _ => DocumentMut::new(),
    };

    Target::Standard(doc.as_table_mut()).merge(patch, "", append_arrays)?;
    let mut out = doc.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

fn join_dot_path(prefix: &str, key: &str) -> String {
    if prefix.is_empty() {
        key.to_owned()
    } else {
        format!("{prefix}.{key}")
    }
}

type JsonMap = serde_json::Map<String, serde_json::Value>;

struct PatchEntry<'a> {
    key: &'a str,
    path: String,
    value: &'a serde_json::Value,
}

enum Target<'a> {
    Standard(&'a mut Table),
    Inline(&'a mut InlineTable),
}

impl Target<'_> {
    fn merge(
        &mut self,
        patch: &JsonMap,
        prefix: &str,
        append_arrays: &[String],
    ) -> Result<(), ServiceError> {
        for (key, value) in patch {
            let entry = PatchEntry {
                key,
                path: join_dot_path(prefix, key),
                value,
            };
            self.apply(&entry, append_arrays)?;
        }
        Ok(())
    }

    fn apply(
        &mut self,
        entry: &PatchEntry<'_>,
        append_arrays: &[String],
    ) -> Result<(), ServiceError> {
        match entry.value {
            serde_json::Value::Null => self.remove(entry.key),
            serde_json::Value::Object(map) => self.merge_object(entry, map, append_arrays)?,
            serde_json::Value::Array(items) if append_arrays.contains(&entry.path) => {
                if let Some(TomlValue::Array(array)) = self.value_mut(entry.key) {
                    append_unique_toml_array_items(array, items)?;
                } else {
                    self.replace(entry.key, json_to_toml_value(entry.value)?);
                }
            }
            other => self.replace(entry.key, json_to_toml_value(other)?),
        }
        Ok(())
    }

    fn remove(&mut self, key: &str) {
        match self {
            Self::Standard(table) => remove_toml_key_preserving_header(table, key),
            Self::Inline(table) => {
                table.remove(key);
            }
        }
    }

    fn value_mut(&mut self, key: &str) -> Option<&mut TomlValue> {
        match self {
            Self::Standard(table) => table.get_mut(key)?.as_value_mut(),
            Self::Inline(table) => table.get_mut(key),
        }
    }

    fn replace(&mut self, key: &str, mut value: TomlValue) {
        if let Some(existing) = self.value_mut(key) {
            *value.decor_mut() = existing.decor().clone();
            *existing = value;
            return;
        }
        match self {
            Self::Standard(table) => {
                table.insert(key, Item::Value(value));
            }
            Self::Inline(table) => {
                table.insert(key, value);
            }
        }
    }

    fn child(&mut self, entry: &PatchEntry<'_>) -> Option<Target<'_>> {
        let key = entry.key;
        match self {
            Self::Standard(table) => match table.get_mut(key)? {
                Item::Table(child) => Some(Target::Standard(child)),
                Item::Value(TomlValue::InlineTable(child)) => Some(Target::Inline(child)),
                _ => None,
            },
            Self::Inline(table) => table
                .get_mut(key)?
                .as_inline_table_mut()
                .map(Target::Inline),
        }
    }

    fn merge_object(
        &mut self,
        entry: &PatchEntry<'_>,
        map: &JsonMap,
        append_arrays: &[String],
    ) -> Result<(), ServiceError> {
        let key = entry.key;
        let path = &entry.path;
        if let Some(mut child) = self.child(entry) {
            return child.merge(map, path, append_arrays);
        }
        if !has_non_null_patch_entry(map) {
            return Ok(());
        }
        match self {
            Self::Standard(table) => {
                let mut child = Table::new();
                Target::Standard(&mut child).merge(map, path, append_arrays)?;
                table.insert(key, Item::Table(child));
            }
            Self::Inline(table) => {
                let mut child = InlineTable::new();
                Target::Inline(&mut child).merge(map, path, append_arrays)?;
                table.insert(key, TomlValue::InlineTable(child));
            }
        }
        Ok(())
    }
}

fn remove_toml_key_preserving_header(table: &mut Table, key: &str) {
    let saved_prefix = table
        .key(key)
        .and_then(|k| k.leaf_decor().prefix())
        .and_then(|raw| raw.as_str())
        .filter(|prefix| prefix.contains('#'))
        .map(str::to_owned);

    let next_key: Option<String> = if saved_prefix.is_some() {
        let mut iter = table.iter().map(|(k, _)| String::from(k));
        iter.find(|k| k == key).and_then(|_| iter.next())
    } else {
        None
    };

    table.remove(key);

    if let (Some(prefix), Some(successor)) = (saved_prefix, next_key)
        && let Some(mut succ_key) = table.key_mut(&successor)
    {
        let existing_prefix = succ_key
            .leaf_decor()
            .prefix()
            .and_then(|raw| raw.as_str())
            .unwrap_or("")
            .to_owned();
        succ_key
            .leaf_decor_mut()
            .set_prefix(format!("{prefix}{existing_prefix}"));
    }
}

fn append_unique_toml_array_items(
    existing: &mut Array,
    patch_items: &[serde_json::Value],
) -> Result<(), ServiceError> {
    for item in patch_items {
        let candidate = json_to_toml_value(item)?;
        let already_present = existing
            .iter()
            .any(|elem| toml_values_semantically_equal(elem, &candidate));
        if !already_present {
            existing.push(candidate);
        }
    }
    Ok(())
}

fn toml_values_semantically_equal(a: &TomlValue, b: &TomlValue) -> bool {
    match (a, b) {
        (TomlValue::String(sa), TomlValue::String(sb)) => sa.value() == sb.value(),
        (TomlValue::Integer(ia), TomlValue::Integer(ib)) => ia.value() == ib.value(),
        (TomlValue::Float(fa), TomlValue::Float(fb)) => {
            fa.value().to_bits() == fb.value().to_bits()
        }
        (TomlValue::Boolean(ba), TomlValue::Boolean(bb)) => ba.value() == bb.value(),
        (TomlValue::Datetime(da), TomlValue::Datetime(db)) => da.value() == db.value(),
        (TomlValue::Array(aa), TomlValue::Array(ab)) => {
            aa.len() == ab.len()
                && aa
                    .iter()
                    .zip(ab.iter())
                    .all(|(x, y)| toml_values_semantically_equal(x, y))
        }
        (TomlValue::InlineTable(ta), TomlValue::InlineTable(tb)) => {
            ta.len() == tb.len()
                && ta.iter().all(|(k, va)| {
                    tb.get(k)
                        .is_some_and(|vb| toml_values_semantically_equal(va, vb))
                })
        }
        _ => false,
    }
}

fn json_to_toml_value(value: &serde_json::Value) -> Result<TomlValue, ServiceError> {
    match value {
        serde_json::Value::Bool(b) => Ok(TomlValue::from(*b)),
        serde_json::Value::Number(n) => toml_number(n),
        serde_json::Value::String(s) => Ok(TomlValue::from(s.as_str())),
        serde_json::Value::Array(items) => {
            let mut arr = Array::new();
            for item in items {
                arr.push(json_to_toml_value(item)?);
            }
            Ok(TomlValue::Array(arr))
        }
        serde_json::Value::Object(map) => {
            let mut inline = InlineTable::new();
            Target::Inline(&mut inline).merge(map, "", &[])?;
            Ok(TomlValue::InlineTable(inline))
        }
        serde_json::Value::Null => Err(ServiceError::Config(
            "TOML arrays cannot contain null values".to_owned(),
        )),
    }
}

fn toml_number(n: &serde_json::Number) -> Result<TomlValue, ServiceError> {
    if let Some(i) = n.as_i64() {
        Ok(TomlValue::from(i))
    } else if let Some(u) = n.as_u64() {
        let i = i64::try_from(u)
            .map_err(|_| ServiceError::Config(format!("TOML integer out of i64 range: {u}")))?;
        Ok(TomlValue::from(i))
    } else if let Some(f) = n.as_f64() {
        if !f.is_finite() {
            return Err(ServiceError::Config(
                "TOML float values must be finite".to_owned(),
            ));
        }
        Ok(TomlValue::from(f))
    } else {
        Err(ServiceError::Config(format!(
            "unsupported JSON number: {n}"
        )))
    }
}
