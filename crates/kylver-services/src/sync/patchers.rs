// SPDX-License-Identifier: MIT

//! Pure-Rust non-destructive file patchers (`managed_block`, JSON/JSONC deep merge,
//! format-preserving `toml_edit` merge with `append_arrays`, section-aware INI merge) and unified
//! diff generator.

mod diff;
mod ini;
mod json;
mod toml;

pub use diff::unified_diff;
pub use ini::{apply_ini_merge, collect_ini_owned_keys, revert_ini_keys};
pub use json::{
    apply_json_merge, collect_json_owned_keys, revert_json_keys,
    strip_jsonc_comments_and_trailing_commas,
};
pub use toml::{apply_toml_merge, collect_toml_owned_keys, revert_toml_keys};

use super::OwnedKeyRecord;
use kylver_luau::ManagedBlockPlacement;
use std::collections::BTreeMap;
use std::ops::Range;

use crate::ServiceError;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyRevertOutcome {
    Patched(String),
    Empty,
    Unchanged,
    Conflict,
}

#[must_use]
pub fn merge_owned_keys(
    existing: &[OwnedKeyRecord],
    incoming: Vec<OwnedKeyRecord>,
) -> Vec<OwnedKeyRecord> {
    let mut by_path: BTreeMap<Vec<String>, OwnedKeyRecord> = existing
        .iter()
        .cloned()
        .map(|rec| (rec.path.clone(), rec))
        .collect();
    for rec in incoming {
        merge_owned_key(&mut by_path, rec);
    }
    by_path.into_values().collect()
}

fn merge_owned_key(by_path: &mut BTreeMap<Vec<String>, OwnedKeyRecord>, mut rec: OwnedKeyRecord) {
    if let Some(ancestor_path) = find_strict_ancestor(by_path, &rec.path) {
        if let Some(ancestor) = by_path.get_mut(&ancestor_path) {
            fold_into_ancestor(ancestor, &rec);
        }
        return;
    }
    for desc in take_strict_descendants(by_path, &rec.path) {
        restore_descendant_original(&mut rec, desc);
    }
    let Some(prev) = by_path.get_mut(&rec.path) else {
        by_path.insert(rec.path.clone(), rec);
        return;
    };
    merge_same_path_record(prev, rec);
}

fn find_strict_ancestor(
    by_path: &BTreeMap<Vec<String>, OwnedKeyRecord>,
    path: &[String],
) -> Option<Vec<String>> {
    (1..path.len())
        .map(|len| &path[..len])
        .find(|prefix| by_path.contains_key(*prefix))
        .map(<[String]>::to_vec)
}

fn take_strict_descendants(
    by_path: &mut BTreeMap<Vec<String>, OwnedKeyRecord>,
    prefix: &[String],
) -> Vec<OwnedKeyRecord> {
    let keys: Vec<Vec<String>> = by_path
        .keys()
        .filter(|path| path.len() > prefix.len() && path.starts_with(prefix))
        .cloned()
        .collect();
    keys.into_iter()
        .filter_map(|key| by_path.remove(&key))
        .collect()
}

fn fold_into_ancestor(ancestor: &mut OwnedKeyRecord, rec: &OwnedKeyRecord) {
    let Some(serde_json::Value::Object(map)) = ancestor.written.as_mut() else {
        return;
    };
    let rel = &rec.path[ancestor.path.len()..];
    if !rec.appended_items.is_empty() {
        if let Some(serde_json::Value::Array(arr)) = json::get_json_path_mut(map, rel) {
            append_unique_items(arr, rec.appended_items.clone());
        }
        return;
    }
    match &rec.written {
        Some(val) => {
            json::set_json_path(map, rel, val.clone());
        }
        None => json::remove_json_path_leaf(map, rel),
    }
}

fn restore_descendant_original(rec: &mut OwnedKeyRecord, desc: OwnedKeyRecord) {
    let Some(serde_json::Value::Object(map)) = rec.original.as_mut() else {
        return;
    };
    let rel = &desc.path[rec.path.len()..];
    if !desc.appended_items.is_empty() {
        restore_descendant_appended_items(map, rel, &desc);
    } else if let Some(orig) = desc.original {
        json::set_json_path(map, rel, orig);
    } else {
        json::remove_json_path_pruning(map, rel);
    }
    if map.is_empty() {
        rec.original = None;
    }
}

fn restore_descendant_appended_items(
    map: &mut serde_json::Map<String, serde_json::Value>,
    rel: &[String],
    desc: &OwnedKeyRecord,
) {
    let Some(serde_json::Value::Array(arr)) = json::get_json_path_mut(map, rel) else {
        return;
    };
    remove_matching_items(arr, &desc.appended_items);
    if arr.is_empty() && desc.original.is_none() {
        json::remove_json_path_pruning(map, rel);
    }
}

fn remove_matching_items(arr: &mut Vec<serde_json::Value>, items: &[serde_json::Value]) {
    for item in items {
        if let Some(pos) = arr.iter().position(|elem| elem == item) {
            arr.remove(pos);
        }
    }
}

fn merge_same_path_record(prev: &mut OwnedKeyRecord, rec: OwnedKeyRecord) {
    if rec.appended_items.is_empty() {
        restore_original_after_append_transition(prev, rec.original);
        prev.written = rec.written;
        prev.appended_items.clear();
        return;
    }
    if !prev.appended_items.is_empty() {
        append_unique_items(&mut prev.appended_items, rec.appended_items);
        return;
    }
    merge_written_array_append(prev, rec.appended_items);
}

fn restore_original_after_append_transition(
    prev: &mut OwnedKeyRecord,
    original: Option<serde_json::Value>,
) {
    if prev.appended_items.is_empty() || prev.original.is_some() {
        return;
    }
    if let Some(serde_json::Value::Array(mut arr)) = original {
        remove_matching_items(&mut arr, &prev.appended_items);
        prev.original = (!arr.is_empty()).then_some(serde_json::Value::Array(arr));
    }
}

fn merge_written_array_append(prev: &mut OwnedKeyRecord, appended: Vec<serde_json::Value>) {
    match prev.written.as_mut() {
        Some(serde_json::Value::Array(items)) if prev.original.is_none() => {
            let mut created = std::mem::take(items);
            append_unique_items(&mut created, appended);
            prev.appended_items = created;
            prev.written = None;
        }
        Some(serde_json::Value::Array(items)) => {
            append_unique_items(items, appended);
        }
        None if prev.original.is_none() => {
            prev.appended_items = appended;
        }
        _ => {}
    }
}

fn append_unique_items(target: &mut Vec<serde_json::Value>, items: Vec<serde_json::Value>) {
    for item in items {
        if !target.contains(&item) {
            target.push(item);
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

struct Delimiters {
    begin: String,
    end: String,
}

fn managed_block_delimiters(marker: &str, comment: &str) -> Delimiters {
    let c = comment.trim();
    let m = marker.trim();
    if c == "/*" {
        Delimiters {
            begin: format!("/* BEGIN KYLVER SYNC {m} */"),
            end: format!("/* END KYLVER SYNC {m} */"),
        }
    } else {
        Delimiters {
            begin: format!("{c} BEGIN KYLVER SYNC {m}"),
            end: format!("{c} END KYLVER SYNC {m}"),
        }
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
    let delimiters = managed_block_delimiters(marker, comment);
    let body = content.trim_end_matches(['\r', '\n']);

    let block = BlockLines::delimited(&delimiters, body.lines());

    if existing.is_empty() {
        return Ok(block.render());
    }

    let mut document = BlockLines::from_lines(existing.lines());
    if let Some(range) = find_managed_block_range(&document, &delimiters)? {
        document.lines.splice(range, block.lines);
    } else {
        document.insert(block, placement);
    }
    Ok(document.render())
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
    let delimiters = managed_block_delimiters(marker, comment);
    let mut document = BlockLines::from_lines(existing.lines());
    let Some(range) = find_managed_block_range(&document, &delimiters)? else {
        return Ok(existing.to_owned());
    };

    document.remove(range);
    Ok(document.render())
}

struct BlockLines<'a> {
    lines: Vec<&'a str>,
}

impl<'a> BlockLines<'a> {
    fn from_lines(input: std::str::Lines<'a>) -> Self {
        Self {
            lines: input.map(|line| line.trim_end_matches('\r')).collect(),
        }
    }

    fn delimited(delimiters: &'a Delimiters, body: std::str::Lines<'a>) -> Self {
        let mut lines = vec![delimiters.begin.as_str()];
        lines.extend(body.map(|line| line.trim_end_matches('\r')));
        lines.push(delimiters.end.as_str());
        Self { lines }
    }

    fn insert(&mut self, mut block: Self, placement: ManagedBlockPlacement) {
        match placement {
            ManagedBlockPlacement::Top => {
                if self.lines.first().is_some_and(|line| !line.is_empty()) {
                    block.lines.push("");
                }
                self.lines.splice(..0, block.lines);
            }
            ManagedBlockPlacement::Bottom => {
                if self.lines.last().is_some_and(|line| !line.is_empty()) {
                    self.lines.push("");
                }
                self.lines.extend(block.lines);
            }
        }
    }

    fn remove(&mut self, mut range: Range<usize>) {
        let lines = &mut self.lines;
        let trailing = &lines[range.end..];

        if trailing.is_empty() && lines[..range.start].last() == Some(&"") {
            // Block was appended at EOF after a single blank separator line.
            range.start -= 1;
        } else if range.start == 0 && trailing.first() == Some(&"") {
            // Block was prepended at Top before a single blank separator line.
            range.end += 1;
        }

        lines.drain(range);
    }

    fn render(&self) -> String {
        let mut out = self.lines.join("\n");
        if !self.lines.is_empty() {
            out.push('\n');
        }
        out
    }
}

fn find_managed_block_range(
    document: &BlockLines<'_>,
    delimiters: &Delimiters,
) -> Result<Option<Range<usize>>, ServiceError> {
    let Delimiters { begin, end } = delimiters;
    let mut starts = MarkerPosition::Missing;
    let mut stops = MarkerPosition::Missing;
    for (idx, line) in document.lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed == begin {
            starts.record(idx);
        } else if trimmed == end {
            stops.record(idx);
        }
    }

    // Duplicate BEGIN takes precedence even if a second END was encountered first.
    let start = starts.unique(begin)?;
    let stop = stops.unique(end)?;
    validate_range(delimiters, start, stop)
}

fn validate_range(
    delimiters: &Delimiters,
    start: Option<usize>,
    stop: Option<usize>,
) -> Result<Option<Range<usize>>, ServiceError> {
    let Delimiters { begin, end } = delimiters;
    match (start, stop) {
        (Some(start), Some(stop)) if stop > start => Ok(Some(start..stop + 1)),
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

enum MarkerPosition {
    Missing,
    Single(usize),
    Duplicate,
}

impl MarkerPosition {
    fn record(&mut self, index: usize) {
        *self = match self {
            Self::Missing => Self::Single(index),
            Self::Single(_) | Self::Duplicate => Self::Duplicate,
        };
    }

    fn unique(self, marker: &str) -> Result<Option<usize>, ServiceError> {
        match self {
            Self::Missing => Ok(None),
            Self::Single(index) => Ok(Some(index)),
            Self::Duplicate => Err(ServiceError::InvalidArgs(format!(
                "malformed managed block: duplicate `{marker}` markers found"
            ))),
        }
    }
}
