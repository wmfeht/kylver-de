//! Pure-Rust non-destructive file patchers (`managed_block`, JSON/JSONC deep merge,
//! format-preserving `toml_edit` merge with `append_arrays`, section-aware INI merge) and unified
//! diff generator.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use kylver_luau::{ManagedBlockPlacement, SyncScalar};
use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, Value as TomlValue};

use crate::ServiceError;

const DIFF_CONTEXT_LINES: usize = 3;
const MAX_LCS_CELLS: usize = 2_000_000;

fn managed_block_delimiters(marker: &str, comment: &str) -> (String, String) {
    let c = comment.trim();
    let m = marker.trim();
    if c == "/*" {
        (
            format!("/* BEGIN KYLVER SYNC {m} */"),
            format!("/* END KYLVER SYNC {m} */"),
        )
    } else {
        (
            format!("{c} BEGIN KYLVER SYNC {m}"),
            format!("{c} END KYLVER SYNC {m}"),
        )
    }
}

/// Inserts or replaces a delimited Kylver sync block inside `existing`, preserving 100% of user
/// content outside the managed delimiters.
///
/// - When `comment == "/*"`, emits valid CSS/C block comments (`/* BEGIN KYLVER SYNC <marker> */`
///   and `/* END KYLVER SYNC <marker> */`).
/// - When inserting a new block, respects `placement` ([`ManagedBlockPlacement::Top`] prepends at
///   line 0; [`ManagedBlockPlacement::Bottom`] appends at EOF). When updating an existing block,
///   replaces it in place.
/// - Repeated invocations with identical inputs are strictly idempotent.
///
/// # Errors
/// Returns [`ServiceError::InvalidArgs`] if `existing` contains orphaned `BEGIN` markers, stray
/// `END` markers without a preceding `BEGIN`, or duplicate `BEGIN`/`END` markers for `marker`
/// (refusing to corrupt user content).
pub fn apply_managed_block(
    existing: &str,
    marker: &str,
    comment: &str,
    content: &str,
    placement: ManagedBlockPlacement,
) -> Result<String, ServiceError> {
    let (begin, end) = managed_block_delimiters(marker, comment);
    let body = content.trim_end_matches(['\r', '\n']);

    let mut block_lines: Vec<&str> = Vec::new();
    block_lines.push(begin.as_str());
    if !body.is_empty() {
        for line in body.lines() {
            block_lines.push(line.trim_end_matches('\r'));
        }
    }
    block_lines.push(end.as_str());

    if existing.is_empty() {
        let mut out = block_lines.join("\n");
        out.push('\n');
        return Ok(out);
    }

    let existing_lines: Vec<&str> = existing
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .collect();

    if let Some((start_idx, end_idx)) = find_managed_block_range(&existing_lines, &begin, &end)? {
        let mut out_lines: Vec<&str> = Vec::with_capacity(existing_lines.len() + block_lines.len());
        out_lines.extend_from_slice(&existing_lines[..start_idx]);
        out_lines.extend(block_lines);
        out_lines.extend_from_slice(&existing_lines[end_idx + 1..]);
        let mut out = out_lines.join("\n");
        out.push('\n');
        return Ok(out);
    }

    let mut out_lines = Vec::with_capacity(existing_lines.len() + block_lines.len() + 1);
    match placement {
        ManagedBlockPlacement::Top => {
            out_lines.extend(block_lines);
            if existing_lines.first().is_some_and(|line| !line.is_empty()) {
                out_lines.push("");
            }
            out_lines.extend(existing_lines);
        }
        ManagedBlockPlacement::Bottom => {
            out_lines.extend(existing_lines);
            if out_lines.last().is_some_and(|line| !line.is_empty()) {
                out_lines.push("");
            }
            out_lines.extend(block_lines);
        }
    }
    let mut out = out_lines.join("\n");
    out.push('\n');
    Ok(out)
}

/// Removes the delimited Kylver sync block matching `marker` and `comment` from `existing` while
/// leaving all surrounding user content intact.
///
/// # Errors
/// Returns [`ServiceError::InvalidArgs`] if `existing` contains malformed, orphaned, reversed, or
/// duplicate markers for `marker`.
pub fn strip_managed_block(
    existing: &str,
    marker: &str,
    comment: &str,
) -> Result<String, ServiceError> {
    if existing.is_empty() {
        return Ok(String::new());
    }
    let (begin, end) = managed_block_delimiters(marker, comment);
    let existing_lines: Vec<&str> = existing
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .collect();

    let Some((start_idx, end_idx)) = find_managed_block_range(&existing_lines, &begin, &end)?
    else {
        return Ok(existing.to_owned());
    };

    let mut out_lines: Vec<&str> = Vec::with_capacity(existing_lines.len());
    out_lines.extend_from_slice(&existing_lines[..start_idx]);
    let trailing = &existing_lines[end_idx + 1..];

    if trailing.is_empty() && out_lines.last() == Some(&"") {
        // Block was appended at EOF after a single blank separator line.
        out_lines.pop();
    } else if start_idx == 0 && trailing.first() == Some(&"") {
        // Block was prepended at Top before a single blank separator line.
        out_lines.extend_from_slice(&trailing[1..]);
    } else {
        out_lines.extend_from_slice(trailing);
    }

    if out_lines.is_empty() {
        Ok(String::new())
    } else {
        let mut out = out_lines.join("\n");
        out.push('\n');
        Ok(out)
    }
}

fn find_managed_block_range(
    lines: &[&str],
    begin: &str,
    end: &str,
) -> Result<Option<(usize, usize)>, ServiceError> {
    let mut begin_indices = Vec::new();
    let mut end_indices = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed == begin {
            begin_indices.push(idx);
        } else if trimmed == end {
            end_indices.push(idx);
        }
    }

    if begin_indices.is_empty() && end_indices.is_empty() {
        return Ok(None);
    }
    if begin_indices.len() > 1 {
        return Err(ServiceError::InvalidArgs(format!(
            "malformed managed block: duplicate `{begin}` markers found"
        )));
    }
    if end_indices.len() > 1 {
        return Err(ServiceError::InvalidArgs(format!(
            "malformed managed block: duplicate `{end}` markers found"
        )));
    }
    match (begin_indices.first().copied(), end_indices.first().copied()) {
        (Some(start), Some(stop)) if stop > start => Ok(Some((start, stop))),
        (Some(_), Some(_)) => Err(ServiceError::InvalidArgs(format!(
            "malformed managed block: stray `{end}` marker appears before `{begin}`"
        ))),
        (Some(_), None) => Err(ServiceError::InvalidArgs(format!(
            "malformed managed block: orphaned `{begin}` marker without matching `{end}`"
        ))),
        (None, Some(_)) => Err(ServiceError::InvalidArgs(format!(
            "malformed managed block: stray `{end}` marker without preceding `{begin}`"
        ))),
        (None, None) => Ok(None),
    }
}

/// Strips JSONC single-line (`//`) and block (`/* ... */`) comments plus trailing commas before
/// `}` and `]` outside JSON string literals, producing strict RFC 8259 JSON.
///
/// # Errors
/// Returns [`ServiceError::Config`] if `input` contains an unterminated `/*` block comment.
pub fn strip_jsonc_comments_and_trailing_commas(input: &str) -> Result<String, ServiceError> {
    let src = input.strip_prefix('\u{feff}').unwrap_or(input);
    let no_comments = strip_jsonc_comments(src)?;
    Ok(strip_json_trailing_commas(&no_comments))
}

fn strip_jsonc_comments(input: &str) -> Result<String, ServiceError> {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < chars.len() {
        let ch = chars[i];
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if ch == '"' {
            in_string = true;
            out.push(ch);
            i += 1;
        } else if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            let mut closed = false;
            while i < chars.len() {
                if chars[i] == '*' && i + 1 < chars.len() && chars[i + 1] == '/' {
                    i += 2;
                    closed = true;
                    break;
                }
                if chars[i] == '\n' {
                    out.push('\n');
                }
                i += 1;
            }
            if !closed {
                return Err(ServiceError::Config(
                    "unterminated `/*` block comment in JSONC document".to_owned(),
                ));
            }
        } else {
            out.push(ch);
            i += 1;
        }
    }

    Ok(out)
}

fn strip_json_trailing_commas(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < chars.len() {
        let ch = chars[i];
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if ch == '"' {
            in_string = true;
            out.push(ch);
            i += 1;
            continue;
        }

        if ch == ',' {
            let mut look = i + 1;
            while look < chars.len() && chars[look].is_whitespace() {
                look += 1;
            }
            if look < chars.len() && matches!(chars[look], '}' | ']') {
                i += 1;
                continue;
            }
        }

        out.push(ch);
        i += 1;
    }

    out
}

/// Deep-merges `patch` into an optional existing JSON/JSONC document, preserving unrelated keys.
///
/// - `null` values in `patch` delete the corresponding key if present.
/// - Nested JSON objects merge recursively.
/// - Arrays and primitive values replace the target key.
/// - Outputs pretty-formatted JSON with a trailing newline.
///
/// # Errors
/// Returns [`ServiceError::Json`] or [`ServiceError::Config`] if `existing` is malformed JSON/JSONC
/// (including unterminated block comments) or does not have a JSON object root.
pub fn apply_json_merge(
    existing: Option<&str>,
    patch: &serde_json::Map<String, serde_json::Value>,
) -> Result<String, ServiceError> {
    let mut root = match existing {
        Some(raw) if !raw.trim().is_empty() => {
            let cleaned = strip_jsonc_comments_and_trailing_commas(raw)?;
            let parsed: serde_json::Value = serde_json::from_str(&cleaned)?;
            match parsed {
                serde_json::Value::Object(map) => map,
                _ => {
                    return Err(ServiceError::Config(
                        "merge_json target document root must be a JSON object".to_owned(),
                    ));
                }
            }
        }
        _ => serde_json::Map::new(),
    };

    deep_merge_json_map(&mut root, patch);
    let mut rendered = serde_json::to_string_pretty(&serde_json::Value::Object(root))?;
    if !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    Ok(rendered)
}

fn deep_merge_json_map(
    base: &mut serde_json::Map<String, serde_json::Value>,
    patch: &serde_json::Map<String, serde_json::Value>,
) {
    for (key, value) in patch {
        match value {
            serde_json::Value::Null => {
                base.remove(key);
            }
            serde_json::Value::Object(patch_sub) => match base.get_mut(key) {
                Some(serde_json::Value::Object(base_sub)) => {
                    deep_merge_json_map(base_sub, patch_sub);
                }
                _ => {
                    if has_non_null_patch_entry(patch_sub) {
                        let mut fresh = serde_json::Map::new();
                        deep_merge_json_map(&mut fresh, patch_sub);
                        base.insert(key.clone(), serde_json::Value::Object(fresh));
                    }
                }
            },
            other => {
                base.insert(key.clone(), other.clone());
            }
        }
    }
}

fn has_non_null_patch_entry(map: &serde_json::Map<String, serde_json::Value>) -> bool {
    map.values().any(|v| match v {
        serde_json::Value::Null => false,
        serde_json::Value::Object(sub) => has_non_null_patch_entry(sub),
        _ => true,
    })
}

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

    merge_json_map_into_toml_table(doc.as_table_mut(), patch, "", append_arrays)?;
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

fn merge_json_map_into_toml_table(
    table: &mut Table,
    patch: &serde_json::Map<String, serde_json::Value>,
    prefix: &str,
    append_arrays: &[String],
) -> Result<(), ServiceError> {
    for (key, value) in patch {
        let full_path = join_dot_path(prefix, key);
        match value {
            serde_json::Value::Null => {
                remove_toml_key_preserving_header(table, key);
            }
            serde_json::Value::Object(sub_map) => match table.get_mut(key) {
                Some(Item::Table(sub_tbl)) => {
                    merge_json_map_into_toml_table(sub_tbl, sub_map, &full_path, append_arrays)?;
                }
                Some(Item::Value(TomlValue::InlineTable(inline))) => {
                    merge_json_map_into_inline_table(inline, sub_map, &full_path, append_arrays)?;
                }
                _ => {
                    if has_non_null_patch_entry(sub_map) {
                        let mut sub_tbl = Table::new();
                        merge_json_map_into_toml_table(
                            &mut sub_tbl,
                            sub_map,
                            &full_path,
                            append_arrays,
                        )?;
                        table.insert(key, Item::Table(sub_tbl));
                    }
                }
            },
            serde_json::Value::Array(patch_items)
                if append_arrays.iter().any(|p| p == &full_path) =>
            {
                if let Some(Item::Value(TomlValue::Array(existing_arr))) = table.get_mut(key) {
                    append_unique_toml_array_items(existing_arr, patch_items)?;
                } else {
                    let mut toml_val = json_to_toml_value(value)?;
                    if let Some(Item::Value(existing_val)) = table.get_mut(key) {
                        let decor = existing_val.decor().clone();
                        *toml_val.decor_mut() = decor;
                        *existing_val = toml_val;
                    } else {
                        table.insert(key, Item::Value(toml_val));
                    }
                }
            }
            other => {
                let mut toml_val = json_to_toml_value(other)?;
                if let Some(Item::Value(existing_val)) = table.get_mut(key) {
                    let decor = existing_val.decor().clone();
                    *toml_val.decor_mut() = decor;
                    *existing_val = toml_val;
                } else {
                    table.insert(key, Item::Value(toml_val));
                }
            }
        }
    }
    Ok(())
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

fn merge_json_map_into_inline_table(
    table: &mut InlineTable,
    patch: &serde_json::Map<String, serde_json::Value>,
    prefix: &str,
    append_arrays: &[String],
) -> Result<(), ServiceError> {
    for (key, value) in patch {
        let full_path = join_dot_path(prefix, key);
        match value {
            serde_json::Value::Null => {
                table.remove(key);
            }
            serde_json::Value::Object(sub_map) => match table.get_mut(key) {
                Some(TomlValue::InlineTable(sub_inline)) => {
                    merge_json_map_into_inline_table(
                        sub_inline,
                        sub_map,
                        &full_path,
                        append_arrays,
                    )?;
                }
                _ => {
                    if has_non_null_patch_entry(sub_map) {
                        let mut fresh = InlineTable::new();
                        merge_json_map_into_inline_table(
                            &mut fresh,
                            sub_map,
                            &full_path,
                            append_arrays,
                        )?;
                        table.insert(key, TomlValue::InlineTable(fresh));
                    }
                }
            },
            serde_json::Value::Array(patch_items)
                if append_arrays.iter().any(|p| p == &full_path) =>
            {
                if let Some(TomlValue::Array(existing_arr)) = table.get_mut(key) {
                    append_unique_toml_array_items(existing_arr, patch_items)?;
                } else {
                    let mut toml_val = json_to_toml_value(value)?;
                    if let Some(existing_val) = table.get_mut(key) {
                        let decor = existing_val.decor().clone();
                        *toml_val.decor_mut() = decor;
                        *existing_val = toml_val;
                    } else {
                        table.insert(key, toml_val);
                    }
                }
            }
            other => {
                let mut toml_val = json_to_toml_value(other)?;
                if let Some(existing_val) = table.get_mut(key) {
                    let decor = existing_val.decor().clone();
                    *toml_val.decor_mut() = decor;
                    *existing_val = toml_val;
                } else {
                    table.insert(key, toml_val);
                }
            }
        }
    }
    Ok(())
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
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(TomlValue::from(i))
            } else if let Some(u) = n.as_u64() {
                let i = i64::try_from(u).map_err(|_| {
                    ServiceError::Config(format!("TOML integer out of i64 range: {u}"))
                })?;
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
            merge_json_map_into_inline_table(&mut inline, map, "", &[])?;
            Ok(TomlValue::InlineTable(inline))
        }
        serde_json::Value::Null => Err(ServiceError::Config(
            "TOML arrays cannot contain null values".to_owned(),
        )),
    }
}

fn parse_ini_section_header(trimmed: &str) -> Option<&str> {
    let rest = trimmed.strip_prefix('[')?;
    let close_idx = rest.find(']')?;
    let after = rest[close_idx + 1..].trim();
    if !after.is_empty() && !after.starts_with('#') && !after.starts_with(';') {
        return None;
    }
    let name = rest[..close_idx].trim();
    (!name.is_empty()).then_some(name)
}

/// Section-aware INI updater preserving comments, blank lines, trailing inline comments on
/// section headers (`[Settings] # comment` or `[Settings] ; comment`), unrelated sections, and
/// unrelated keys (for GTK `settings.ini`, `qt5ct.conf`, `qt6ct.conf`, `kdeglobals`, etc.).
///
/// Repeated invocations with identical inputs are strictly idempotent.
#[must_use]
pub fn apply_ini_merge(
    existing: Option<&str>,
    sections: &BTreeMap<String, BTreeMap<String, SyncScalar>>,
) -> String {
    let mut out_lines: Vec<String> = Vec::new();
    let mut written: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut seen_sections: BTreeSet<String> = BTreeSet::new();

    if let Some(raw) = existing
        && !raw.is_empty()
    {
        let mut current_section: Option<String> = None;

        for raw_line in raw.lines() {
            let line = raw_line.trim_end_matches('\r');
            let trimmed = line.trim();

            if let Some(sec_name) = parse_ini_section_header(trimmed) {
                if let Some(prev_section) = current_section.as_deref() {
                    flush_missing_ini_keys(&mut out_lines, prev_section, sections, &mut written);
                }
                let owned_name = sec_name.to_owned();
                seen_sections.insert(owned_name.clone());
                current_section = Some(owned_name);
                out_lines.push(line.to_owned());
                continue;
            }

            if !trimmed.is_empty()
                && !trimmed.starts_with('#')
                && !trimmed.starts_with(';')
                && let Some(sec_name) = current_section.as_deref()
                && let Some(sec_patch) = sections.get(sec_name)
                && let Some((lhs, eq_sep)) = split_ini_key_prefix(line)
            {
                let key_name = lhs.trim();
                if let Some(val) = sec_patch.get(key_name) {
                    let already_written = written
                        .get(sec_name)
                        .is_some_and(|keys| keys.contains(key_name));
                    if !already_written {
                        out_lines.push(format!("{lhs}{eq_sep}{}", val.to_plain_string()));
                        written
                            .entry(sec_name.to_owned())
                            .or_default()
                            .insert(key_name.to_owned());
                    }
                    continue;
                }
            }

            out_lines.push(line.to_owned());
        }

        if let Some(prev_section) = current_section.as_deref() {
            flush_missing_ini_keys(&mut out_lines, prev_section, sections, &mut written);
        }
    }

    for (sec_name, entries) in sections {
        if entries.is_empty() || seen_sections.contains(sec_name) {
            continue;
        }
        if out_lines.last().is_some_and(|line| !line.is_empty()) {
            out_lines.push(String::new());
        }
        out_lines.push(format!("[{sec_name}]"));
        for (key, val) in entries {
            out_lines.push(format!("{key} = {}", val.to_plain_string()));
        }
    }

    if out_lines.is_empty() {
        String::new()
    } else {
        let mut out = out_lines.join("\n");
        out.push('\n');
        out
    }
}

fn split_ini_key_prefix(line: &str) -> Option<(&str, &str)> {
    let eq_idx = line.find('=')?;
    let lhs_raw = &line[..eq_idx];
    let rhs_raw = &line[eq_idx + 1..];
    let key_part = lhs_raw.trim_end();
    if key_part.trim().is_empty() {
        return None;
    }
    let space_before = &lhs_raw[key_part.len()..];
    let space_after = if rhs_raw.starts_with(' ') {
        " "
    } else if space_before.is_empty() {
        ""
    } else {
        " "
    };
    let sep = if space_before.is_empty() && space_after.is_empty() {
        "="
    } else {
        " = "
    };
    Some((key_part, sep))
}

fn flush_missing_ini_keys(
    out_lines: &mut Vec<String>,
    section: &str,
    sections: &BTreeMap<String, BTreeMap<String, SyncScalar>>,
    written: &mut BTreeMap<String, BTreeSet<String>>,
) {
    let Some(entries) = sections.get(section) else {
        return;
    };
    let written_keys = written.entry(section.to_owned()).or_default();
    let missing: Vec<String> = entries
        .iter()
        .filter(|(k, _)| !written_keys.contains(k.as_str()))
        .map(|(k, v)| format!("{k} = {}", v.to_plain_string()))
        .collect();
    if missing.is_empty() {
        return;
    }

    // Insert missing keys right before any trailing blank lines at the end of the section.
    let mut insert_at = out_lines.len();
    while insert_at > 0 && out_lines[insert_at - 1].is_empty() {
        insert_at -= 1;
    }
    for (offset, line) in missing.into_iter().enumerate() {
        out_lines.insert(insert_at + offset, line);
    }
    for key in entries.keys() {
        written_keys.insert(key.clone());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiffEdit<'a> {
    Context(&'a str),
    Remove(&'a str),
    Add(&'a str),
}

/// Generates a clean pure-Rust unified diff (`--- a/<path>` / `+++ b/<path>`) between `old` and
/// `new`. Returns an empty string when `old == new`.
#[must_use]
pub fn unified_diff(path: &str, old: &str, new: &str) -> String {
    if old == new {
        return String::new();
    }

    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let edits = compute_line_edits(&old_lines, &new_lines);

    let mut change_ranges: Vec<(usize, usize)> = Vec::new();
    for (idx, edit) in edits.iter().enumerate() {
        if !matches!(edit, DiffEdit::Context(_)) {
            let start = idx.saturating_sub(DIFF_CONTEXT_LINES);
            let end = (idx + DIFF_CONTEXT_LINES + 1).min(edits.len());
            if let Some(last) = change_ranges.last_mut()
                && start <= last.1
            {
                last.1 = last.1.max(end);
            } else {
                change_ranges.push((start, end));
            }
        }
    }

    if change_ranges.is_empty() {
        return String::new();
    }

    let mut out = String::new();
    let _ = writeln!(out, "--- a/{path}");
    let _ = writeln!(out, "+++ b/{path}");

    for (hunk_start, hunk_end) in change_ranges {
        let mut old_line_no = 1usize;
        let mut new_line_no = 1usize;
        for edit in &edits[..hunk_start] {
            match edit {
                DiffEdit::Context(_) => {
                    old_line_no += 1;
                    new_line_no += 1;
                }
                DiffEdit::Remove(_) => old_line_no += 1,
                DiffEdit::Add(_) => new_line_no += 1,
            }
        }

        let mut old_count = 0usize;
        let mut new_count = 0usize;
        for edit in &edits[hunk_start..hunk_end] {
            match edit {
                DiffEdit::Context(_) => {
                    old_count += 1;
                    new_count += 1;
                }
                DiffEdit::Remove(_) => old_count += 1,
                DiffEdit::Add(_) => new_count += 1,
            }
        }

        let old_header_start = if old_count == 0 {
            old_line_no.saturating_sub(1)
        } else {
            old_line_no
        };
        let new_header_start = if new_count == 0 {
            new_line_no.saturating_sub(1)
        } else {
            new_line_no
        };

        let _ = writeln!(
            out,
            "@@ -{old_header_start},{old_count} +{new_header_start},{new_count} @@"
        );
        for edit in &edits[hunk_start..hunk_end] {
            match edit {
                DiffEdit::Context(line) => {
                    let _ = writeln!(out, " {line}");
                }
                DiffEdit::Remove(line) => {
                    let _ = writeln!(out, "-{line}");
                }
                DiffEdit::Add(line) => {
                    let _ = writeln!(out, "+{line}");
                }
            }
        }
    }

    out
}

fn compute_line_edits<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<DiffEdit<'a>> {
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }

    let mut suffix = 0;
    while suffix < (old.len() - prefix)
        && suffix < (new.len() - prefix)
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_mid = &old[prefix..old.len() - suffix];
    let new_mid = &new[prefix..new.len() - suffix];

    let mut edits = Vec::with_capacity(old.len() + new.len());
    for line in &old[..prefix] {
        edits.push(DiffEdit::Context(line));
    }

    if old_mid.len().saturating_mul(new_mid.len()) > MAX_LCS_CELLS {
        for line in old_mid {
            edits.push(DiffEdit::Remove(line));
        }
        for line in new_mid {
            edits.push(DiffEdit::Add(line));
        }
    } else {
        let m = old_mid.len();
        let n = new_mid.len();
        let cols = n + 1;
        let mut dp = vec![0u32; (m + 1) * cols];

        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * cols + j] = if old_mid[i] == new_mid[j] {
                    dp[(i + 1) * cols + (j + 1)] + 1
                } else {
                    dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
                };
            }
        }

        let mut i = 0;
        let mut j = 0;
        while i < m && j < n {
            if old_mid[i] == new_mid[j] {
                edits.push(DiffEdit::Context(old_mid[i]));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
                edits.push(DiffEdit::Remove(old_mid[i]));
                i += 1;
            } else {
                edits.push(DiffEdit::Add(new_mid[j]));
                j += 1;
            }
        }
        while i < m {
            edits.push(DiffEdit::Remove(old_mid[i]));
            i += 1;
        }
        while j < n {
            edits.push(DiffEdit::Add(new_mid[j]));
            j += 1;
        }
    }

    for line in &old[old.len() - suffix..] {
        edits.push(DiffEdit::Context(line));
    }
    edits
}
