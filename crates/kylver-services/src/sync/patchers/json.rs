// SPDX-License-Identifier: MIT

use super::{KeyRevertOutcome, has_non_null_patch_entry};
use crate::ServiceError;
use crate::sync::OwnedKeyRecord;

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

fn copy_string(chars: &mut std::str::Chars<'_>, out: &mut String) {
    out.push('"');
    while let Some(ch) = chars.next() {
        out.push(ch);
        match ch {
            '"' => break,
            '\\' => out.extend(chars.next()),
            _ => {}
        }
    }
}

fn strip_jsonc_comments(input: &str) -> Result<String, ServiceError> {
    let mut chars = input.chars();
    let mut out = String::with_capacity(input.len());
    while let Some(ch) = chars.next() {
        match ch {
            '"' => copy_string(&mut chars, &mut out),
            '/' if chars.as_str().starts_with('/') => {
                let rest = chars.as_str();
                chars = rest[rest.find('\n').unwrap_or(rest.len())..].chars();
            }
            '/' if chars.as_str().starts_with('*') => {
                chars.next();
                let (comment, rest) = chars.as_str().split_once("*/").ok_or_else(|| {
                    ServiceError::Config(
                        "unterminated `/*` block comment in JSONC document".to_owned(),
                    )
                })?;
                out.extend(comment.chars().filter(|&c| c == '\n'));
                chars = rest.chars();
            }
            _ => out.push(ch),
        }
    }
    Ok(out)
}

fn strip_json_trailing_commas(input: &str) -> String {
    let mut chars = input.chars();
    let mut out = String::with_capacity(input.len());
    while let Some(ch) = chars.next() {
        match ch {
            '"' => copy_string(&mut chars, &mut out),
            ',' if chars.as_str().trim_start().starts_with(['}', ']']) => {}
            _ => out.push(ch),
        }
    }
    out
}

type JsonMap = serde_json::Map<String, serde_json::Value>;

fn parse_json_object_root(raw: &str) -> Result<JsonMap, ServiceError> {
    let cleaned = strip_jsonc_comments_and_trailing_commas(raw)?;
    let parsed: serde_json::Value = serde_json::from_str(&cleaned)?;
    match parsed {
        serde_json::Value::Object(map) => Ok(map),
        _ => Err(ServiceError::Config(
            "merge_json target document root must be a JSON object".to_owned(),
        )),
    }
}

fn load_optional_json_root(existing: Option<&str>) -> Result<JsonMap, ServiceError> {
    match existing {
        Some(raw) if !raw.trim().is_empty() => parse_json_object_root(raw),
        _ => Ok(JsonMap::new()),
    }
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
pub fn apply_json_merge(existing: Option<&str>, patch: &JsonMap) -> Result<String, ServiceError> {
    let mut root = load_optional_json_root(existing)?;
    deep_merge_json_map(&mut root, patch);
    render_json_map(root)
}

fn render_json_map(root: JsonMap) -> Result<String, ServiceError> {
    let mut rendered = serde_json::to_string_pretty(&serde_json::Value::Object(root))?;
    if !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    Ok(rendered)
}

pub fn collect_json_owned_keys(
    existing: Option<&str>,
    patch: &JsonMap,
) -> Result<Vec<OwnedKeyRecord>, ServiceError> {
    let root = load_optional_json_root(existing)?;
    let mut collector = JsonKeyCollector::default();
    collector.walk(&root, patch);
    Ok(collector.out)
}

#[derive(Default)]
struct JsonKeyCollector {
    empty: JsonMap,
    prefix: Vec<String>,
    out: Vec<OwnedKeyRecord>,
}

impl JsonKeyCollector {
    fn walk(&mut self, base: &JsonMap, patch: &JsonMap) {
        for (key, value) in patch {
            self.prefix.push(key.clone());
            self.record(base.get(key), value);
            self.prefix.pop();
        }
    }

    fn record(&mut self, existing: Option<&serde_json::Value>, value: &serde_json::Value) {
        match value {
            serde_json::Value::Null => {
                if let Some(orig) = existing {
                    self.push_entry(Some(orig.clone()), None);
                }
            }
            serde_json::Value::Object(patch_sub) => self.record_object(existing, patch_sub),
            other => self.push_entry(existing.cloned(), Some(other.clone())),
        }
    }

    fn record_object(&mut self, existing: Option<&serde_json::Value>, patch_sub: &JsonMap) {
        match existing {
            Some(serde_json::Value::Object(base_sub)) => self.walk(base_sub, patch_sub),
            None if has_non_null_patch_entry(patch_sub) => {
                let empty = std::mem::take(&mut self.empty);
                self.walk(&empty, patch_sub);
                self.empty = empty;
            }
            Some(orig) if has_non_null_patch_entry(patch_sub) => {
                let mut fresh = JsonMap::new();
                deep_merge_json_map(&mut fresh, patch_sub);
                self.push_entry(Some(orig.clone()), Some(serde_json::Value::Object(fresh)));
            }
            _ => {}
        }
    }

    fn push_entry(
        &mut self,
        original: Option<serde_json::Value>,
        written: Option<serde_json::Value>,
    ) {
        self.out.push(OwnedKeyRecord {
            path: self.prefix.clone(),
            original,
            written,
            appended_items: Vec::new(),
        });
    }
}

#[must_use]
pub fn revert_json_keys(current: &str, keys: &[OwnedKeyRecord]) -> KeyRevertOutcome {
    if current.trim().is_empty() {
        return KeyRevertOutcome::Conflict;
    }
    let Ok(mut root) = parse_json_object_root(current) else {
        return KeyRevertOutcome::Conflict;
    };
    let mut changed = false;
    for rec in keys {
        match revert_single_json_key(&mut root, rec) {
            Ok(did_change) => changed |= did_change,
            Err(()) => return KeyRevertOutcome::Conflict,
        }
    }
    finish_json_revert(root, changed)
}

fn revert_single_json_key(root: &mut JsonMap, rec: &OwnedKeyRecord) -> Result<bool, ()> {
    let cur = get_json_path(root, &rec.path);
    if cur == rec.original.as_ref() {
        return Ok(false);
    }
    if cur != rec.written.as_ref() {
        return Err(());
    }
    match &rec.original {
        Some(orig) if set_json_path(root, &rec.path, orig.clone()) => Ok(true),
        Some(_) => Err(()),
        None => {
            remove_json_path_pruning(root, &rec.path);
            Ok(true)
        }
    }
}

fn finish_json_revert(root: JsonMap, changed: bool) -> KeyRevertOutcome {
    if !changed {
        return KeyRevertOutcome::Unchanged;
    }
    if root.is_empty() {
        return KeyRevertOutcome::Empty;
    }
    render_json_map(root).map_or(KeyRevertOutcome::Conflict, KeyRevertOutcome::Patched)
}

fn get_json_path<'a>(root: &'a JsonMap, path: &[String]) -> Option<&'a serde_json::Value> {
    let (last, parents) = path.split_last()?;
    let mut map = root;
    for seg in parents {
        map = map.get(seg)?.as_object()?;
    }
    map.get(last)
}

pub(super) fn get_json_path_mut<'a>(
    root: &'a mut JsonMap,
    path: &[String],
) -> Option<&'a mut serde_json::Value> {
    let (last, parents) = path.split_last()?;
    let mut map = root;
    for seg in parents {
        map = map.get_mut(seg)?.as_object_mut()?;
    }
    map.get_mut(last)
}

pub(super) fn set_json_path(root: &mut JsonMap, path: &[String], value: serde_json::Value) -> bool {
    let Some((last, parents)) = path.split_last() else {
        return false;
    };
    let mut map = root;
    for seg in parents {
        let entry = map
            .entry(seg.clone())
            .or_insert_with(|| serde_json::Value::Object(JsonMap::new()));
        let Some(next) = entry.as_object_mut() else {
            return false;
        };
        map = next;
    }
    map.insert(last.clone(), value);
    true
}

pub(super) fn remove_json_path_leaf(root: &mut JsonMap, path: &[String]) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let mut map = root;
    for seg in parents {
        let Some(serde_json::Value::Object(next)) = map.get_mut(seg) else {
            return;
        };
        map = next;
    }
    map.remove(last);
}

pub(super) fn remove_json_path_pruning(map: &mut JsonMap, path: &[String]) -> bool {
    let Some((first, rest)) = path.split_first() else {
        return false;
    };
    if rest.is_empty() {
        return map.remove(first).is_some();
    }
    let Some(serde_json::Value::Object(child)) = map.get_mut(first) else {
        return false;
    };
    let removed = remove_json_path_pruning(child, rest);
    if removed && child.is_empty() {
        map.remove(first);
    }
    removed
}

fn deep_merge_json_map(base: &mut JsonMap, patch: &JsonMap) {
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
