// SPDX-License-Identifier: MIT

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use toml_edit::{
    Array, Decor, DocumentMut, InlineTable, Item, RawString, Table, Value as EditValue,
};

use super::{
    ShellConfig, canonicalize_shell_toml_aliases, check_user_config_path, write_file_atomic,
};
use crate::ServiceError;

const MAX_CONCURRENT_SAVE_ATTEMPTS: usize = 4;

pub(super) fn save_shell_atomic(cfg: &ShellConfig, path: &Path) -> Result<(), ServiceError> {
    let next_table = config_to_toml_table(&cfg.clone().normalized())?;
    update_shell_toml_atomic(path, |doc, existing| {
        let base_cfg = match existing {
            Some(raw) => parse_canonical_shell_config(raw)?,
            None => ShellConfig::default(),
        };
        let base_table = config_to_toml_table(&base_cfg)?;
        Ok(apply_document_diff(doc, &base_table, &next_table))
    })
}

pub(super) fn save_shell_diff_atomic(
    path: &Path,
    base: &ShellConfig,
    next: &ShellConfig,
) -> Result<(), ServiceError> {
    save_shell_diff_atomic_layered(path, base, next, None)
}

pub(super) fn save_shell_diff_atomic_layered(
    path: &Path,
    base: &ShellConfig,
    next: &ShellConfig,
    system_base: Option<&ShellConfig>,
) -> Result<(), ServiceError> {
    let base_norm = base.clone().normalized();
    let next_norm = next.clone().normalized();
    let mut base_table = config_to_toml_table(&base_norm)?;
    let mut next_table = config_to_toml_table(&next_norm)?;
    if let Some(sys) = system_base {
        let sys_general = sys.general.clone().normalized();
        apply_general_clear_tombstones(&mut base_table, &base_norm.general, &sys_general);
        apply_general_clear_tombstones(&mut next_table, &next_norm.general, &sys_general);
    }
    update_shell_toml_atomic(path, |doc, existing| {
        if let Some(raw) = existing {
            let _ = parse_canonical_shell_config(raw)?;
        }
        Ok(apply_document_diff(doc, &base_table, &next_table))
    })
}

pub(super) fn update_muted_apps_atomic(
    path: &Path,
    key: &str,
    muted: bool,
    fallback_base: &[String],
) -> Result<(), ServiceError> {
    update_shell_toml_atomic(path, |doc, existing| {
        if let Some(raw) = existing {
            let _ = parse_canonical_shell_config(raw)?;
        }
        let target_key = existing_muted_apps_key(doc);
        let mut current = read_muted_apps_from_doc(doc, target_key, fallback_base);
        if !apply_muted_app_mutation(&mut current, key, muted) {
            return Ok(false);
        }
        let write_key = target_key.unwrap_or("mutedApps");
        let notifications = doc
            .entry("notifications")
            .or_insert(toml_edit::table())
            .as_table_like_mut()
            .ok_or_else(|| ServiceError::Config("notifications must be a table".to_owned()))?;
        let mut arr = Array::new();
        for item in current {
            arr.push(item);
        }
        notifications.insert(write_key, Item::Value(EditValue::Array(arr)));
        Ok(true)
    })
}

fn existing_muted_apps_key(doc: &DocumentMut) -> Option<&'static str> {
    let notif = doc.get("notifications")?.as_table_like()?;
    if notif.contains_key("mutedApps") {
        Some("mutedApps")
    } else if notif.contains_key("muted_apps") {
        Some("muted_apps")
    } else {
        None
    }
}

fn read_muted_apps_from_doc(
    doc: &DocumentMut,
    target_key: Option<&str>,
    fallback_base: &[String],
) -> Vec<String> {
    let Some(key) = target_key else {
        return fallback_base.to_vec();
    };
    doc.get("notifications")
        .and_then(|item| item.as_table_like())
        .and_then(|notif| notif.get(key))
        .and_then(|item| item.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn apply_muted_app_mutation(current: &mut Vec<String>, key: &str, muted: bool) -> bool {
    if !muted {
        let before = current.len();
        current.retain(|entry| !crate::notifications::same_mute_key(entry, key));
        return current.len() != before;
    }
    if current
        .iter()
        .any(|entry| !entry.contains(['*', '?']) && crate::notifications::same_mute_key(entry, key))
    {
        return false;
    }
    current.push(key.to_owned());
    true
}

pub(super) fn update_hidden_apps_atomic(
    path: &Path,
    desktop_id: &str,
    hidden: bool,
    fallback_base: &[String],
) -> Result<(), ServiceError> {
    let target = desktop_id.trim();
    if target.is_empty() {
        return Ok(());
    }
    update_shell_toml_atomic(path, |doc, existing| {
        if let Some(raw) = existing {
            let _ = parse_canonical_shell_config(raw)?;
        }
        let mut current = read_hidden_apps_from_doc(doc, fallback_base);
        if !apply_hidden_app_mutation(&mut current, target, hidden) {
            return Ok(false);
        }
        let launcher = doc
            .entry("launcher")
            .or_insert(toml_edit::table())
            .as_table_like_mut()
            .ok_or_else(|| ServiceError::Config("launcher must be a table".to_owned()))?;
        let mut arr = Array::new();
        for item in current {
            arr.push(item);
        }
        launcher.insert("hidden_apps", Item::Value(EditValue::Array(arr)));
        Ok(true)
    })
}

fn read_hidden_apps_from_doc(doc: &DocumentMut, fallback_base: &[String]) -> Vec<String> {
    doc.get("launcher")
        .and_then(|item| item.as_table_like())
        .and_then(|launcher| launcher.get("hidden_apps"))
        .and_then(|item| item.as_array())
        .map_or_else(
            || fallback_base.to_vec(),
            |arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            },
        )
}

fn apply_hidden_app_mutation(current: &mut Vec<String>, desktop_id: &str, hidden: bool) -> bool {
    if !hidden {
        let before = current.len();
        current.retain(|entry| entry.trim() != desktop_id);
        return current.len() != before;
    }
    if current.iter().any(|entry| entry.trim() == desktop_id) {
        return false;
    }
    current.push(desktop_id.to_owned());
    true
}

fn apply_general_clear_tombstones(
    next_table: &mut toml::Table,
    next_general: &super::GeneralConfig,
    system_general: &super::GeneralConfig,
) {
    let clear_editor = system_general.editor.is_some() && next_general.editor.is_none();
    let clear_terminal = system_general.terminal.is_some() && next_general.terminal.is_none();
    if !clear_editor && !clear_terminal {
        return;
    }
    let general_entry = next_table
        .entry("general")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    if let toml::Value::Table(general_table) = general_entry {
        if clear_editor {
            general_table.insert("editor".to_owned(), toml::Value::String(String::new()));
        }
        if clear_terminal {
            general_table.insert("terminal".to_owned(), toml::Value::String(String::new()));
        }
    }
}

fn apply_document_diff(doc: &mut DocumentMut, base: &toml::Table, next: &toml::Table) -> bool {
    let outcome = apply_table_diff(
        TableTarget::Root(doc.as_table_mut()),
        &TableDiff {
            base,
            next,
            prefix: "",
        },
    );
    if !outcome.orphan.is_empty() {
        let existing = doc.trailing().as_str().unwrap_or("");
        doc.set_trailing(format!("{}{existing}", outcome.orphan));
    }
    outcome.changed
}

pub(super) fn update_shell_toml_atomic<F>(path: &Path, mut edit: F) -> Result<(), ServiceError>
where
    F: FnMut(&mut DocumentMut, Option<&str>) -> Result<bool, ServiceError>,
{
    check_user_config_path(path)?;
    // Sibling lockfile stays in place so waiting writers never split across inodes.
    let _lock = acquire_config_lock(path)?;
    for _ in 0..MAX_CONCURRENT_SAVE_ATTEMPTS {
        let existing = read_raw_if_exists(path)?;
        let mut doc = parse_document(existing.as_deref())?;
        let changed = edit(&mut doc, existing.as_deref())?;
        if !changed && existing.is_some() {
            return Ok(());
        }
        let mut text = doc.to_string();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        let _ = parse_canonical_shell_config(&text)?;
        if read_raw_if_exists(path)? != existing {
            continue;
        }
        return write_file_atomic(path, text.as_bytes());
    }
    Err(ServiceError::Config(format!(
        "concurrent modification to {} prevented safe save",
        path.display()
    )))
}

pub(super) fn parse_canonical_shell_config(raw: &str) -> Result<ShellConfig, ServiceError> {
    let mut table = toml::from_str::<toml::Table>(raw)?;
    canonicalize_shell_toml_aliases(&mut table);
    let parsed: ShellConfig = toml::Value::Table(table).try_into()?;
    Ok(parsed.normalized())
}

fn config_to_toml_table(cfg: &ShellConfig) -> Result<toml::Table, ServiceError> {
    match toml::Value::try_from(cfg)? {
        toml::Value::Table(table) => Ok(table),
        _ => Err(ServiceError::Config(
            "shell config must serialize as a TOML table".to_owned(),
        )),
    }
}

fn acquire_config_lock(path: &Path) -> Result<fs::File, ServiceError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("shell.toml");
    let lock_path = path.with_file_name(format!(".{file_name}.lock"));
    let lock_file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;
    lock_file.lock()?;
    Ok(lock_file)
}

fn read_raw_if_exists(path: &Path) -> Result<Option<String>, ServiceError> {
    match fs::read_to_string(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn parse_document(raw: Option<&str>) -> Result<DocumentMut, ServiceError> {
    match raw {
        Some(text) if !text.trim().is_empty() => text
            .parse::<DocumentMut>()
            .map_err(|err| ServiceError::Config(err.to_string())),
        _ => Ok(DocumentMut::new()),
    }
}

enum TableTarget<'a> {
    Root(&'a mut Table),
    Standard(&'a mut Table),
    Inline(&'a mut InlineTable),
}

impl TableTarget<'_> {
    fn as_table(&self) -> Option<&Table> {
        match self {
            Self::Root(table) | Self::Standard(table) => Some(table),
            Self::Inline(_) => None,
        }
    }

    fn contains_key(&self, key: &str) -> bool {
        match self {
            Self::Root(table) | Self::Standard(table) => table.contains_key(key),
            Self::Inline(table) => table.contains_key(key),
        }
    }

    fn resolve_key<'k>(&self, prefix: &str, canonical: &'k str) -> &'k str {
        if self.contains_key(canonical) {
            return canonical;
        }
        alias_keys_for(prefix, canonical)
            .iter()
            .copied()
            .find(|alias| self.contains_key(alias))
            .unwrap_or(canonical)
    }

    fn child_table(&mut self, key: &str) -> Option<TableTarget<'_>> {
        match self {
            Self::Root(table) | Self::Standard(table) => match table.get_mut(key)? {
                Item::Table(child) => Some(TableTarget::Standard(child)),
                Item::Value(EditValue::InlineTable(child)) => Some(TableTarget::Inline(child)),
                _ => None,
            },
            Self::Inline(table) => table
                .get_mut(key)?
                .as_inline_table_mut()
                .map(TableTarget::Inline),
        }
    }

    fn child_is_empty_table(&self, key: &str) -> bool {
        match self {
            Self::Root(table) | Self::Standard(table) => match table.get(key) {
                Some(Item::Table(child)) => child.is_empty(),
                Some(Item::Value(EditValue::InlineTable(child))) => child.is_empty(),
                _ => false,
            },
            Self::Inline(table) => table
                .get(key)
                .and_then(EditValue::as_inline_table)
                .is_some_and(InlineTable::is_empty),
        }
    }

    fn set_value(&mut self, key: &str, mut value: EditValue) {
        match self {
            Self::Root(table) | Self::Standard(table) => {
                if let Some(existing) = table.get_mut(key).and_then(Item::as_value_mut) {
                    *value.decor_mut() = existing.decor().clone();
                    *existing = value;
                } else {
                    let header_comment = array_of_tables_header_comment(table.get(key));
                    table.insert(key, Item::Value(value));
                    if let Some(prefix) = header_comment {
                        apply_header_comment_to_key(table, key, &prefix);
                    }
                }
            }
            Self::Inline(table) => {
                if let Some(existing) = table.get_mut(key) {
                    *value.decor_mut() = existing.decor().clone();
                    *existing = value;
                } else {
                    table.insert(key, value);
                }
            }
        }
    }

    fn insert_new_table(&mut self, key: &str, diff: &TableDiff<'_>) -> bool {
        match self {
            Self::Root(table) | Self::Standard(table) => {
                let mut child = Table::new();
                if !apply_table_diff(TableTarget::Standard(&mut child), diff).changed {
                    return false;
                }
                table.insert(key, Item::Table(child));
                true
            }
            Self::Inline(table) => {
                let mut child = InlineTable::new();
                if !apply_table_diff(TableTarget::Inline(&mut child), diff).changed {
                    return false;
                }
                table.insert(key, EditValue::InlineTable(child));
                true
            }
        }
    }

    fn remove_key(&mut self, key: &str, child_orphan: &str) -> DiffOutcome {
        if !self.contains_key(key) {
            return DiffOutcome {
                changed: false,
                orphan: child_orphan.to_owned(),
            };
        }
        let orphan = match self {
            Self::Root(table) => remove_key_preserving_header(table, key, true, child_orphan),
            Self::Standard(table) => remove_key_preserving_header(table, key, false, child_orphan),
            Self::Inline(table) => {
                table.remove(key);
                (!child_orphan.is_empty()).then(|| child_orphan.to_owned())
            }
        };
        DiffOutcome {
            changed: true,
            orphan: orphan.unwrap_or_default(),
        }
    }

    fn place_orphan_near(&mut self, key: &str, comment: &str) -> String {
        if comment.is_empty() {
            return String::new();
        }
        let is_root = matches!(self, Self::Root(_));
        let Some(table) = self.as_table_mut() else {
            return comment.to_owned();
        };
        let neighbors = collect_key_neighbors(table, key);
        place_removed_comment(table, &neighbors, comment, is_root).unwrap_or_default()
    }

    fn as_table_mut(&mut self) -> Option<&mut Table> {
        match self {
            Self::Root(table) | Self::Standard(table) => Some(table),
            Self::Inline(_) => None,
        }
    }
}

#[derive(Default)]
struct DiffOutcome {
    changed: bool,
    orphan: String,
}

impl DiffOutcome {
    fn merge(&mut self, other: Self) {
        self.changed |= other.changed;
        self.orphan.push_str(&other.orphan);
    }
}

struct TableDiff<'a> {
    base: &'a toml::Table,
    next: &'a toml::Table,
    prefix: &'a str,
}

fn apply_table_diff(mut target: TableTarget<'_>, diff: &TableDiff<'_>) -> DiffOutcome {
    let mut outcome = DiffOutcome::default();

    for (key, base_val) in diff
        .base
        .iter()
        .filter(|(key, _)| !diff.next.contains_key(*key))
    {
        outcome.merge(remove_missing_key(&mut target, diff.prefix, key, base_val));
    }

    for (key, next_val) in diff
        .next
        .iter()
        .filter(|(key, val)| diff.base.get(*key) != Some(*val))
    {
        let base_val = diff.base.get(key);
        outcome.merge(apply_updated_key(
            &mut target,
            diff.prefix,
            key,
            (base_val, next_val),
        ));
    }

    outcome
}

fn remove_missing_key(
    target: &mut TableTarget<'_>,
    prefix: &str,
    key: &str,
    base_val: &toml::Value,
) -> DiffOutcome {
    let doc_key = target.resolve_key(prefix, key).to_owned();
    let toml::Value::Table(base_sub) = base_val else {
        return target.remove_key(&doc_key, "");
    };
    let Some(child) = target.child_table(&doc_key) else {
        return target.remove_key(&doc_key, "");
    };
    let child_path = join_path(prefix, key);
    let empty_next = toml::Table::new();
    let child_outcome = apply_table_diff(
        child,
        &TableDiff {
            base: base_sub,
            next: &empty_next,
            prefix: &child_path,
        },
    );
    finish_child_removal(target, &doc_key, child_outcome)
}

fn finish_child_removal(
    target: &mut TableTarget<'_>,
    doc_key: &str,
    child_outcome: DiffOutcome,
) -> DiffOutcome {
    if target.child_is_empty_table(doc_key) {
        let mut outcome = DiffOutcome {
            changed: child_outcome.changed,
            orphan: String::new(),
        };
        outcome.merge(target.remove_key(doc_key, &child_outcome.orphan));
        return outcome;
    }
    place_child_orphan(target, doc_key, child_outcome)
}

fn place_child_orphan(
    target: &mut TableTarget<'_>,
    doc_key: &str,
    child_outcome: DiffOutcome,
) -> DiffOutcome {
    let mut outcome = DiffOutcome {
        changed: child_outcome.changed,
        orphan: String::new(),
    };
    if child_outcome.orphan.is_empty() {
        return outcome;
    }
    let is_table_item = target
        .as_table()
        .and_then(|t| t.get(doc_key))
        .is_some_and(Item::is_table);
    outcome.orphan = if is_table_item {
        target.place_orphan_near(doc_key, &child_outcome.orphan)
    } else {
        child_outcome.orphan
    };
    outcome
}

fn apply_updated_key(
    target: &mut TableTarget<'_>,
    prefix: &str,
    key: &str,
    pair: (Option<&toml::Value>, &toml::Value),
) -> DiffOutcome {
    let doc_key = target.resolve_key(prefix, key).to_owned();
    let (base_val, next_val) = pair;
    let toml::Value::Table(next_sub) = next_val else {
        target.set_value(&doc_key, toml_value_to_edit(next_val));
        return DiffOutcome {
            changed: true,
            orphan: String::new(),
        };
    };
    let empty_base = toml::Table::new();
    let base_sub = match base_val {
        Some(toml::Value::Table(b)) => b,
        _ => &empty_base,
    };
    let child_path = join_path(prefix, key);
    let child_diff = TableDiff {
        base: base_sub,
        next: next_sub,
        prefix: &child_path,
    };
    let Some(child) = target.child_table(&doc_key) else {
        return DiffOutcome {
            changed: target.insert_new_table(&doc_key, &child_diff),
            orphan: String::new(),
        };
    };
    let child_outcome = apply_table_diff(child, &child_diff);
    place_child_orphan(target, &doc_key, child_outcome)
}

fn toml_value_to_edit(value: &toml::Value) -> EditValue {
    match value {
        toml::Value::String(s) => EditValue::from(s.as_str()),
        toml::Value::Integer(i) => EditValue::from(*i),
        toml::Value::Float(f) => EditValue::from(*f),
        toml::Value::Boolean(b) => EditValue::from(*b),
        toml::Value::Datetime(dt) => EditValue::from(*dt),
        toml::Value::Array(items) => {
            let mut arr = Array::new();
            for item in items {
                arr.push(toml_value_to_edit(item));
            }
            EditValue::Array(arr)
        }
        toml::Value::Table(table) => {
            let mut inline = InlineTable::new();
            for (k, v) in table {
                inline.insert(k, toml_value_to_edit(v));
            }
            EditValue::InlineTable(inline)
        }
    }
}

struct KeyNeighbors {
    preceding: Vec<String>,
    following: Vec<String>,
}

fn collect_key_neighbors(table: &Table, key: &str) -> KeyNeighbors {
    let mut preceding = Vec::new();
    let mut following = Vec::new();
    let mut seen = false;
    for (k, _) in table.iter() {
        if k == key {
            seen = true;
        } else if seen {
            following.push(k.to_owned());
        } else {
            preceding.push(k.to_owned());
        }
    }
    KeyNeighbors {
        preceding,
        following,
    }
}

fn remove_key_preserving_header(
    table: &mut Table,
    key: &str,
    is_root: bool,
    child_orphan: &str,
) -> Option<String> {
    let mut saved = collect_removed_comments(table, key);
    if !child_orphan.is_empty() {
        saved.push_str(child_orphan);
    }
    let neighbors = (!saved.is_empty()).then(|| collect_key_neighbors(table, key));

    table.remove(key);

    let neighbors = neighbors?;
    place_removed_comment(table, &neighbors, &saved, is_root)
}

fn collect_removed_comments(table: &Table, key: &str) -> String {
    let mut comments = String::new();
    if let Some(k) = table.key(key) {
        push_raw_comment(&mut comments, k.leaf_decor().prefix(), false);
    }
    if let Some(Item::Table(child)) = table.get(key) {
        let decor = child.decor();
        push_raw_comment(&mut comments, decor.prefix(), false);
        push_raw_comment(&mut comments, decor.suffix(), true);
    }
    comments
}

fn push_raw_comment(out: &mut String, raw: Option<&RawString>, trim_leading_space: bool) {
    let Some(text) = raw.and_then(RawString::as_str) else {
        return;
    };
    if !text.contains('#') {
        return;
    }
    let text = if trim_leading_space {
        text.trim_start_matches([' ', '\t'])
    } else {
        text
    };
    out.push_str(text);
    if !out.ends_with('\n') {
        out.push('\n');
    }
}

fn place_removed_comment(
    table: &mut Table,
    neighbors: &KeyNeighbors,
    prefix: &str,
    is_root: bool,
) -> Option<String> {
    for candidate in &neighbors.following {
        if prepend_prefix_to_item(table, candidate, prefix) {
            return None;
        }
    }
    if append_comment_to_prev_value(table, &neighbors.preceding, prefix) {
        return None;
    }
    if accepts_trailing_comment(table, is_root) {
        append_comment_to_decor_suffix(table.decor_mut(), prefix);
        return None;
    }
    Some(prefix.to_owned())
}

fn accepts_trailing_comment(table: &Table, is_root: bool) -> bool {
    !is_root && !table.is_implicit() && !table.is_dotted()
}

fn prepend_prefix_to_item(table: &mut Table, key: &str, prefix: &str) -> bool {
    if matches!(table.get(key), Some(Item::Value(_))) {
        return table
            .key_mut(key)
            .map(|mut k| prepend_decor_prefix(k.leaf_decor_mut(), prefix))
            .is_some();
    }
    table
        .get_mut(key)
        .is_some_and(|item| prepend_prefix_to_non_value(item, prefix))
}

fn prepend_prefix_to_non_value(item: &mut Item, prefix: &str) -> bool {
    match item {
        Item::Table(child) if child.is_dotted() || child.is_implicit() => {
            prepend_prefix_to_first_rendered_child(child, prefix)
        }
        Item::Table(child) => {
            prepend_decor_prefix(child.decor_mut(), prefix);
            true
        }
        Item::ArrayOfTables(arr) => arr
            .get_mut(0)
            .map(|first| prepend_decor_prefix(first.decor_mut(), prefix))
            .is_some(),
        Item::Value(_) | Item::None => false,
    }
}

fn prepend_prefix_to_first_rendered_child(table: &mut Table, prefix: &str) -> bool {
    let keys: Vec<String> = table.iter().map(|(k, _)| k.to_owned()).collect();
    keys.iter()
        .any(|child_key| prepend_prefix_to_item(table, child_key, prefix))
}

fn append_comment_to_prev_value(table: &mut Table, preceding: &[String], prefix: &str) -> bool {
    preceding.iter().rev().any(|key| {
        table
            .get_mut(key)
            .is_some_and(|item| append_comment_to_item_suffix(item, prefix))
    })
}

fn append_comment_to_item_suffix(item: &mut Item, prefix: &str) -> bool {
    match item {
        Item::Value(value) => {
            append_comment_to_decor_suffix(value.decor_mut(), prefix);
            true
        }
        Item::Table(child) if child.is_dotted() => {
            let child_keys: Vec<String> = child.iter().map(|(k, _)| k.to_owned()).collect();
            append_comment_to_prev_value(child, &child_keys, prefix)
        }
        _ => false,
    }
}

fn append_comment_to_decor_suffix(decor: &mut Decor, prefix: &str) {
    let existing = decor.suffix().and_then(|raw| raw.as_str()).unwrap_or("");
    let trimmed = prefix
        .strip_suffix("\r\n")
        .or_else(|| prefix.strip_suffix('\n'))
        .unwrap_or(prefix);
    decor.set_suffix(format!("{existing}\n{trimmed}"));
}

fn prepend_decor_prefix(decor: &mut Decor, prefix: &str) {
    let existing = decor
        .prefix()
        .and_then(|raw| raw.as_str())
        .unwrap_or("")
        .to_owned();
    decor.set_prefix(format!("{prefix}{existing}"));
}

fn raw_has_comment(raw: Option<&RawString>) -> bool {
    raw.and_then(RawString::as_str)
        .is_some_and(|text| text.contains('#'))
}

fn array_of_tables_header_comment(item: Option<&Item>) -> Option<String> {
    let Item::ArrayOfTables(arr) = item? else {
        return None;
    };
    let decor = arr.get(0)?.decor();
    let mut comments = String::new();
    push_raw_comment(&mut comments, decor.prefix(), false);
    push_raw_comment(&mut comments, decor.suffix(), true);
    (!comments.is_empty()).then_some(comments)
}

fn apply_header_comment_to_key(table: &mut Table, key: &str, prefix: &str) {
    let Some(mut key_mut) = table.key_mut(key) else {
        return;
    };
    if raw_has_comment(key_mut.leaf_decor().prefix()) {
        prepend_decor_prefix(key_mut.leaf_decor_mut(), prefix);
    } else {
        key_mut.leaf_decor_mut().set_prefix(prefix.to_owned());
    }
}

fn join_path(prefix: &str, key: &str) -> String {
    if prefix.is_empty() {
        key.to_owned()
    } else {
        format!("{prefix}.{key}")
    }
}

fn alias_keys_for(prefix: &str, canonical: &str) -> &'static [&'static str] {
    match (prefix, canonical) {
        ("idle", "screensaver_secs") => &["dim_secs"],
        ("idle", "dpms_secs") => &["dpms_off_secs"],
        ("lock", "lock_on_sleep") => &["lock_before_suspend"],
        ("lock", "show_media_widget") => &["show_media"],
        ("bar.layout", "center_begin") => &["center-begin"],
        ("bar.layout", "center_end") => &["center-end"],
        ("notifications", "maxVisible") => &["max_visible"],
        ("notifications", "defaultTimeoutMs") => &["default_timeout_ms"],
        ("notifications", "lowTimeoutMs") => &["low_timeout_ms"],
        ("notifications", "criticalTimeoutMs") => &["critical_timeout_ms"],
        ("notifications", "pauseOnHover") => &["pause_on_hover"],
        ("notifications", "quietOnFullscreen") => &["quiet_on_fullscreen"],
        ("notifications", "criticalBypassesDnd") => &["critical_bypasses_dnd"],
        ("notifications", "groupByApp") => &["group_by_app"],
        ("notifications", "soundEnabled") => &["sound_enabled"],
        ("notifications", "historyLimit") => &["history_limit"],
        ("notifications", "persistHistory") => &["persist_history"],
        ("notifications", "mutedApps") => &["muted_apps"],
        _ => &[],
    }
}
