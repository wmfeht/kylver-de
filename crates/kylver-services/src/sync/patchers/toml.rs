// SPDX-License-Identifier: MIT

use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, Value as TomlValue};

use super::{KeyRevertOutcome, has_non_null_patch_entry};
use crate::ServiceError;
use crate::sync::OwnedKeyRecord;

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

pub fn collect_toml_owned_keys(
    existing: Option<&str>,
    patch: &JsonMap,
    append_arrays: &[String],
) -> Result<Option<Vec<OwnedKeyRecord>>, ServiceError> {
    let doc = match existing {
        Some(raw) if !raw.trim().is_empty() => raw
            .parse::<DocumentMut>()
            .map_err(|err| ServiceError::Config(format!("TOML parse error: {err}")))?,
        _ => DocumentMut::new(),
    };
    let empty_table = Table::new();
    let mut collector = TomlKeyCollector {
        append_arrays,
        empty_table: &empty_table,
        prefix: Vec::new(),
        out: Vec::new(),
    };
    let ok = collector.walk(TableRef::Standard(doc.as_table()), patch, "")?;
    Ok(ok.then_some(collector.out))
}

#[derive(Clone, Copy)]
enum TableRef<'a> {
    Standard(&'a Table),
    Inline(&'a InlineTable),
}

impl<'a> TableRef<'a> {
    fn get_item(self, key: &str) -> Option<&'a Item> {
        match self {
            Self::Standard(table) => table.get(key),
            Self::Inline(_) => None,
        }
    }

    fn get_value(self, key: &str) -> Option<&'a TomlValue> {
        match self {
            Self::Standard(table) => table.get(key)?.as_value(),
            Self::Inline(table) => table.get(key),
        }
    }

    fn child_table(self, key: &str) -> Option<TableRef<'a>> {
        match self {
            Self::Standard(table) => match table.get(key)? {
                Item::Table(child) => Some(TableRef::Standard(child)),
                Item::Value(TomlValue::InlineTable(child)) => Some(TableRef::Inline(child)),
                _ => None,
            },
            Self::Inline(table) => table.get(key)?.as_inline_table().map(TableRef::Inline),
        }
    }
}

struct TomlKeyCollector<'a> {
    append_arrays: &'a [String],
    empty_table: &'a Table,
    prefix: Vec<String>,
    out: Vec<OwnedKeyRecord>,
}

impl<'a> TomlKeyCollector<'a> {
    fn walk(
        &mut self,
        base: TableRef<'_>,
        patch: &JsonMap,
        dot_prefix: &str,
    ) -> Result<bool, ServiceError> {
        for (key, value) in patch {
            let entry = PatchEntry {
                key,
                path: join_dot_path(dot_prefix, key),
                value,
            };
            self.prefix.push(key.clone());
            let ok = self.record_entry(base, &entry)?;
            self.prefix.pop();
            if !ok {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn record_entry(
        &mut self,
        base: TableRef<'_>,
        entry: &PatchEntry<'_>,
    ) -> Result<bool, ServiceError> {
        match entry.value {
            serde_json::Value::Null => Ok(self.record_null(base, entry.key)),
            serde_json::Value::Object(map) => self.record_object(base, entry, map),
            serde_json::Value::Array(items) if self.append_arrays.contains(&entry.path) => {
                self.record_append_array(base, entry, items)
            }
            other => Ok(self.record_scalar(base, entry.key, other)),
        }
    }

    fn record_null(&mut self, base: TableRef<'_>, key: &str) -> bool {
        let Some(orig) = toml_entry_to_json(base, key) else {
            return true;
        };
        let Some(orig_json) = orig else {
            return false;
        };
        self.push_entry(Some(orig_json), None, Vec::new());
        true
    }

    fn record_object(
        &mut self,
        base: TableRef<'_>,
        entry: &PatchEntry<'_>,
        map: &JsonMap,
    ) -> Result<bool, ServiceError> {
        if let Some(child) = base.child_table(entry.key) {
            return self.walk(child, map, &entry.path);
        }
        if !has_non_null_patch_entry(map) {
            return Ok(true);
        }
        let existing = toml_entry_to_json(base, entry.key);
        if existing.is_none() {
            return self.walk(TableRef::Standard(self.empty_table), map, &entry.path);
        }
        let Some(Some(orig_json)) = existing else {
            return Ok(false);
        };
        let mut fresh = InlineTable::new();
        Target::Inline(&mut fresh).merge(map, "", &[])?;
        let Some(written_json) = toml_value_to_json(&TomlValue::InlineTable(fresh)) else {
            return Ok(false);
        };
        self.push_entry(Some(orig_json), Some(written_json), Vec::new());
        Ok(true)
    }

    fn record_append_array(
        &mut self,
        base: TableRef<'_>,
        entry: &PatchEntry<'_>,
        items: &[serde_json::Value],
    ) -> Result<bool, ServiceError> {
        let Some(TomlValue::Array(existing_arr)) = base.get_value(entry.key) else {
            return Ok(self.record_scalar(base, entry.key, entry.value));
        };
        let mut newly_appended = Vec::new();
        let mut seen_candidates = Vec::new();
        for item in items {
            let candidate = json_to_toml_value(item)?;
            let already_present = existing_arr
                .iter()
                .chain(seen_candidates.iter())
                .any(|elem| toml_values_semantically_equal(elem, &candidate));
            if !already_present {
                seen_candidates.push(candidate);
                newly_appended.push(item.clone());
            }
        }
        if !newly_appended.is_empty() {
            let original = existing_arr
                .is_empty()
                .then(|| serde_json::Value::Array(Vec::new()));
            self.push_entry(original, None, newly_appended);
        }
        Ok(true)
    }

    fn record_scalar(&mut self, base: TableRef<'_>, key: &str, value: &serde_json::Value) -> bool {
        let original = match toml_entry_to_json(base, key) {
            None => None,
            Some(Some(val)) => Some(val),
            Some(None) => return false,
        };
        self.push_entry(original, Some(value.clone()), Vec::new());
        true
    }

    fn push_entry(
        &mut self,
        original: Option<serde_json::Value>,
        written: Option<serde_json::Value>,
        appended_items: Vec<serde_json::Value>,
    ) {
        self.out.push(OwnedKeyRecord {
            path: self.prefix.clone(),
            original,
            written,
            appended_items,
        });
    }
}

fn toml_entry_to_json(base: TableRef<'_>, key: &str) -> Option<Option<serde_json::Value>> {
    if let Some(val) = base.get_value(key) {
        return Some(toml_value_to_json(val));
    }
    match base.get_item(key)? {
        Item::Table(table) => Some(toml_table_to_json(table)),
        Item::Value(val) => Some(toml_value_to_json(val)),
        _ => Some(None),
    }
}

fn toml_table_to_json(table: &Table) -> Option<serde_json::Value> {
    let mut map = JsonMap::new();
    for (k, item) in table {
        let val = match item {
            Item::Table(sub) => toml_table_to_json(sub)?,
            Item::Value(v) => toml_value_to_json(v)?,
            _ => return None,
        };
        map.insert(k.to_owned(), val);
    }
    Some(serde_json::Value::Object(map))
}

fn toml_value_to_json(val: &TomlValue) -> Option<serde_json::Value> {
    match val {
        TomlValue::String(s) => Some(serde_json::Value::String(s.value().clone())),
        TomlValue::Integer(i) => Some(serde_json::json!(*i.value())),
        TomlValue::Float(f) => {
            serde_json::Number::from_f64(*f.value()).map(serde_json::Value::Number)
        }
        TomlValue::Boolean(b) => Some(serde_json::Value::Bool(*b.value())),
        TomlValue::Array(arr) => {
            let items: Option<Vec<_>> = arr.iter().map(toml_value_to_json).collect();
            items.map(serde_json::Value::Array)
        }
        TomlValue::InlineTable(tbl) => {
            let mut map = JsonMap::new();
            for (k, v) in tbl {
                map.insert(k.to_owned(), toml_value_to_json(v)?);
            }
            Some(serde_json::Value::Object(map))
        }
        TomlValue::Datetime(_) => None,
    }
}

#[must_use]
pub fn revert_toml_keys(current: &str, keys: &[OwnedKeyRecord]) -> KeyRevertOutcome {
    if current.trim().is_empty() {
        return KeyRevertOutcome::Conflict;
    }
    let Ok(mut doc) = current.parse::<DocumentMut>() else {
        return KeyRevertOutcome::Conflict;
    };
    let mut changed = false;
    for rec in keys {
        match revert_single_toml_key(&mut doc, rec) {
            Ok(did_change) => changed |= did_change,
            Err(()) => return KeyRevertOutcome::Conflict,
        }
    }
    if !changed {
        return KeyRevertOutcome::Unchanged;
    }
    let mut out = doc.to_string();
    if out.trim().is_empty() {
        return KeyRevertOutcome::Empty;
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    KeyRevertOutcome::Patched(out)
}

fn revert_single_toml_key(doc: &mut DocumentMut, rec: &OwnedKeyRecord) -> Result<bool, ()> {
    if !rec.appended_items.is_empty() {
        return revert_toml_appended_items(doc, rec);
    }
    let cur = get_toml_path_json(doc.as_table(), &rec.path);
    if cur == rec.original {
        return Ok(false);
    }
    if cur != rec.written {
        return Err(());
    }
    match &rec.original {
        Some(orig) => {
            let val = json_to_toml_value(orig).map_err(|_| ())?;
            set_toml_path(doc.as_table_mut(), &rec.path, val)?;
        }
        None => {
            remove_toml_path_pruning(doc.as_table_mut(), &rec.path);
        }
    }
    Ok(true)
}

fn revert_toml_appended_items(doc: &mut DocumentMut, rec: &OwnedKeyRecord) -> Result<bool, ()> {
    let Some(arr) = get_toml_array_mut(doc.as_table_mut(), &rec.path) else {
        return Err(());
    };
    let mut removed_any = false;
    for item in &rec.appended_items {
        let candidate = json_to_toml_value(item).map_err(|_| ())?;
        let pos = arr
            .iter()
            .position(|elem| toml_values_semantically_equal(elem, &candidate));
        if let Some(pos) = pos {
            arr.remove(pos);
            removed_any = true;
        }
    }
    let created_empty = arr.is_empty() && rec.original.is_none();
    if removed_any && created_empty {
        remove_toml_path_pruning(doc.as_table_mut(), &rec.path);
    }
    Ok(removed_any)
}

fn get_toml_array_mut<'a>(table: &'a mut Table, path: &[String]) -> Option<&'a mut Array> {
    let (last, parents) = path.split_last()?;
    let mut target = Target::Standard(table);
    for seg in parents {
        target = match target {
            Target::Standard(t) => match t.get_mut(seg)? {
                Item::Table(child) => Target::Standard(child),
                Item::Value(TomlValue::InlineTable(child)) => Target::Inline(child),
                _ => return None,
            },
            Target::Inline(t) => Target::Inline(t.get_mut(seg)?.as_inline_table_mut()?),
        };
    }
    match target {
        Target::Standard(t) => t.get_mut(last)?.as_value_mut()?.as_array_mut(),
        Target::Inline(t) => t.get_mut(last)?.as_array_mut(),
    }
}

fn get_toml_path_json(table: &Table, path: &[String]) -> Option<serde_json::Value> {
    let (last, parents) = path.split_last()?;
    let mut cur = TableRef::Standard(table);
    for seg in parents {
        cur = cur.child_table(seg)?;
    }
    toml_entry_to_json(cur, last).flatten()
}

fn set_toml_path(table: &mut Table, path: &[String], value: TomlValue) -> Result<(), ()> {
    let (last, parents) = path.split_last().ok_or(())?;
    let mut target = Target::Standard(table);
    for seg in parents {
        target = match target {
            Target::Standard(t) => {
                if !t.contains_key(seg) {
                    t.insert(seg, Item::Table(Table::new()));
                }
                match t.get_mut(seg).ok_or(())? {
                    Item::Table(child) => Target::Standard(child),
                    Item::Value(TomlValue::InlineTable(child)) => Target::Inline(child),
                    _ => return Err(()),
                }
            }
            Target::Inline(t) => {
                if !t.contains_key(seg) {
                    t.insert(seg, TomlValue::InlineTable(InlineTable::new()));
                }
                Target::Inline(t.get_mut(seg).ok_or(())?.as_inline_table_mut().ok_or(())?)
            }
        };
    }
    target.replace(last, value);
    Ok(())
}

fn remove_toml_path_pruning(table: &mut Table, path: &[String]) -> bool {
    let Some((first, rest)) = path.split_first() else {
        return false;
    };
    if rest.is_empty() {
        let existed = table.contains_key(first);
        if existed {
            remove_toml_key_preserving_header(table, first);
        }
        return existed;
    }
    let (removed, empty) = match table.get_mut(first) {
        Some(Item::Table(child)) => {
            let removed = remove_toml_path_pruning(child, rest);
            (removed, child.is_empty())
        }
        Some(Item::Value(TomlValue::InlineTable(child))) => {
            let removed = remove_inline_path_pruning(child, rest);
            (removed, child.is_empty())
        }
        _ => return false,
    };
    if removed && empty {
        table.remove(first);
    }
    removed
}

fn remove_inline_path_pruning(table: &mut InlineTable, path: &[String]) -> bool {
    let Some((first, rest)) = path.split_first() else {
        return false;
    };
    if rest.is_empty() {
        return table.remove(first).is_some();
    }
    let Some(TomlValue::InlineTable(child)) = table.get_mut(first) else {
        return false;
    };
    let removed = remove_inline_path_pruning(child, rest);
    if removed && child.is_empty() {
        table.remove(first);
    }
    removed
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
