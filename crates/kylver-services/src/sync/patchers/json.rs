// SPDX-License-Identifier: MIT

use jsonc_parser::ParseOptions;
use jsonc_parser::cst::{CstInputValue, CstNode, CstObject, CstObjectProp, CstRootNode};

use super::{KeyRevertOutcome, has_non_null_patch_entry};
use crate::ServiceError;
use crate::sync::OwnedKeyRecord;

type JsonMap = serde_json::Map<String, serde_json::Value>;

// Restrict extensions to VS Code JSONC (comments and trailing commas) so malformed JSONC fails.
const JSONC_PARSE_OPTIONS: ParseOptions = ParseOptions {
    allow_comments: true,
    allow_trailing_commas: true,
    allow_loose_object_property_names: false,
    allow_missing_commas: false,
    allow_single_quoted_strings: false,
    allow_hexadecimal_numbers: false,
    allow_unary_plus_numbers: false,
    allow_bare_decimal_point_numbers: false,
    allow_non_finite_numbers: false,
    allow_extended_string_escapes: false,
};

fn split_bom(raw: &str) -> (bool, &str) {
    match raw.strip_prefix('\u{feff}') {
        Some(rest) => (true, rest),
        None => (false, raw),
    }
}

fn parse_jsonc_cst(raw: &str) -> Result<(bool, CstRootNode), ServiceError> {
    let (has_bom, src) = split_bom(raw);
    let root = CstRootNode::parse(src, &JSONC_PARSE_OPTIONS)
        .map_err(|err| ServiceError::Config(format!("JSONC parse error: {err}")))?;
    Ok((has_bom, root))
}

fn parse_jsonc_object_cst(raw: &str) -> Result<(bool, CstRootNode), ServiceError> {
    let (has_bom, root) = parse_jsonc_cst(raw)?;
    if root.object_value().is_none() {
        return Err(ServiceError::Config(
            "merge_json target document root must be a JSON object".to_owned(),
        ));
    }
    Ok((has_bom, root))
}

fn render_cst(has_bom: bool, root: &CstRootNode) -> String {
    let body = root.to_string();
    if has_bom {
        let mut out = String::with_capacity('\u{feff}'.len_utf8() + body.len());
        out.push('\u{feff}');
        out.push_str(&body);
        out
    } else {
        body
    }
}

fn node_contains_comment(node: &CstNode) -> bool {
    node.is_comment() || node.children().iter().any(node_contains_comment)
}

fn object_has_comments(obj: &CstObject) -> bool {
    obj.children().iter().any(node_contains_comment)
}

fn root_has_comments(root: &CstRootNode) -> bool {
    root.children().iter().any(node_contains_comment)
}

pub fn strip_jsonc_comments_and_trailing_commas(input: &str) -> Result<String, ServiceError> {
    let (_, root) = parse_jsonc_cst(input)?;
    if root.value().is_none() {
        return Ok(String::new());
    }
    let value = root
        .to_serde_value()
        .ok_or_else(|| ServiceError::Config("invalid JSONC value".to_owned()))?;
    Ok(serde_json::to_string(&value)?)
}

fn load_optional_json_root(existing: Option<&str>) -> Result<JsonMap, ServiceError> {
    let Some(raw) = existing.filter(|s| !s.trim().is_empty()) else {
        return Ok(JsonMap::new());
    };
    let (_, root) = parse_jsonc_object_cst(raw)?;
    match root.to_serde_value() {
        Some(serde_json::Value::Object(map)) => Ok(map),
        _ => Err(ServiceError::Config(
            "merge_json target document root must be a JSON object".to_owned(),
        )),
    }
}

pub fn apply_json_merge(existing: Option<&str>, patch: &JsonMap) -> Result<String, ServiceError> {
    let Some(raw) = existing.filter(|s| !s.trim().is_empty()) else {
        let mut root = JsonMap::new();
        deep_merge_json_map(&mut root, patch);
        return render_json_map(root);
    };
    let (has_bom, root) = parse_jsonc_object_cst(raw)?;
    if let Some(obj) = root.object_value() {
        deep_merge_json_cst(&obj, patch);
    }
    Ok(render_cst(has_bom, &root))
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
    let Ok((has_bom, root)) = parse_jsonc_object_cst(current) else {
        return KeyRevertOutcome::Conflict;
    };
    let Some(root_obj) = root.object_value() else {
        return KeyRevertOutcome::Conflict;
    };
    let mut changed = false;
    for rec in keys {
        match revert_single_json_key(&root_obj, rec) {
            Ok(did_change) => changed |= did_change,
            Err(()) => return KeyRevertOutcome::Conflict,
        }
    }
    finish_json_revert(has_bom, &root, &root_obj, changed)
}

fn revert_single_json_key(root: &CstObject, rec: &OwnedKeyRecord) -> Result<bool, ()> {
    let cur = get_cst_prop(root, &rec.path).and_then(|prop| prop.to_serde_value());
    if cur == rec.original {
        return Ok(false);
    }
    if cur != rec.written {
        return Err(());
    }
    match &rec.original {
        Some(orig) if set_cst_path(root, &rec.path, orig) => Ok(true),
        Some(_) => Err(()),
        None => {
            remove_cst_path_pruning(root, &rec.path);
            Ok(true)
        }
    }
}

fn finish_json_revert(
    has_bom: bool,
    root: &CstRootNode,
    root_obj: &CstObject,
    changed: bool,
) -> KeyRevertOutcome {
    if !changed {
        return KeyRevertOutcome::Unchanged;
    }
    if root_obj.properties().is_empty() && !root_has_comments(root) {
        return KeyRevertOutcome::Empty;
    }
    KeyRevertOutcome::Patched(render_cst(has_bom, root))
}

fn get_cst_prop(root: &CstObject, path: &[String]) -> Option<CstObjectProp> {
    let (last, parents) = path.split_last()?;
    let mut obj = root.clone();
    for seg in parents {
        obj = obj.get(seg)?.object_value()?;
    }
    obj.get(last)
}

fn set_cst_path(root: &CstObject, path: &[String], value: &serde_json::Value) -> bool {
    let Some((last, parents)) = path.split_last() else {
        return false;
    };
    let mut current = root.clone();
    for seg in parents {
        let next = match current.get(seg) {
            Some(prop) => match prop.object_value() {
                Some(obj) => obj,
                None => return false,
            },
            None => current
                .append(seg, CstInputValue::Object(Vec::new()))
                .object_value_or_set(),
        };
        current = next;
    }
    let cst_val = json_to_cst_value(value);
    if let Some(prop) = current.get(last) {
        prop.set_value(cst_val);
    } else {
        current.append(last, cst_val);
    }
    true
}

fn is_empty_without_comments(obj: &CstObject) -> bool {
    obj.properties().is_empty() && !object_has_comments(obj)
}

fn remove_cst_path_pruning(obj: &CstObject, path: &[String]) -> bool {
    let Some((first, rest)) = path.split_first() else {
        return false;
    };
    let Some(prop) = obj.get(first) else {
        return false;
    };
    if rest.is_empty() {
        prop.remove();
        return true;
    }
    let Some(child) = prop.object_value() else {
        return false;
    };
    let removed = remove_cst_path_pruning(&child, rest);
    if removed && is_empty_without_comments(&child) {
        prop.remove();
    }
    removed
}

fn deep_merge_json_cst(obj: &CstObject, patch: &JsonMap) {
    for (key, value) in patch {
        apply_json_cst_entry(obj, key, value);
    }
}

fn apply_json_cst_entry(obj: &CstObject, key: &str, value: &serde_json::Value) {
    match value {
        serde_json::Value::Null => {
            if let Some(prop) = obj.get(key) {
                prop.remove();
            }
        }
        serde_json::Value::Object(patch_sub) => merge_json_cst_object(obj, key, patch_sub),
        other => set_json_cst_leaf(obj, key, other),
    }
}

fn merge_json_cst_object(obj: &CstObject, key: &str, patch_sub: &JsonMap) {
    if let Some(prop) = obj.get(key) {
        if let Some(child) = prop.object_value() {
            deep_merge_json_cst(&child, patch_sub);
            return;
        }
        if has_non_null_patch_entry(patch_sub) {
            prop.set_value(build_pruned_cst_object(patch_sub));
        }
        return;
    }
    if has_non_null_patch_entry(patch_sub) {
        obj.append(key, build_pruned_cst_object(patch_sub));
    }
}

fn set_json_cst_leaf(obj: &CstObject, key: &str, value: &serde_json::Value) {
    if let Some(prop) = obj.get(key) {
        if prop.to_serde_value().as_ref() != Some(value) {
            prop.set_value(json_to_cst_value(value));
        }
    } else {
        obj.append(key, json_to_cst_value(value));
    }
}

fn build_pruned_cst_object(patch_sub: &JsonMap) -> CstInputValue {
    let mut fresh = JsonMap::new();
    deep_merge_json_map(&mut fresh, patch_sub);
    json_to_cst_value(&serde_json::Value::Object(fresh))
}

fn json_to_cst_value(value: &serde_json::Value) -> CstInputValue {
    match value {
        serde_json::Value::Null => CstInputValue::Null,
        serde_json::Value::Bool(b) => CstInputValue::Bool(*b),
        serde_json::Value::Number(n) => CstInputValue::Number(n.to_string()),
        serde_json::Value::String(s) => CstInputValue::String(s.clone()),
        serde_json::Value::Array(items) => {
            CstInputValue::Array(items.iter().map(json_to_cst_value).collect())
        }
        serde_json::Value::Object(map) => CstInputValue::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), json_to_cst_value(v)))
                .collect(),
        ),
    }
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
