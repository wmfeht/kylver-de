// SPDX-License-Identifier: MIT

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use toml_edit::{Array, Decor, DocumentMut, InlineTable, Item, Table, Value as EditValue};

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
        Ok(apply_table_diff(
            TableTarget::Standard(doc.as_table_mut()),
            &TableDiff {
                base: &base_table,
                next: &next_table,
                prefix: "",
            },
        ))
    })
}

pub(super) fn save_shell_diff_atomic(
    path: &Path,
    base: &ShellConfig,
    next: &ShellConfig,
) -> Result<(), ServiceError> {
    let base_table = config_to_toml_table(&base.clone().normalized())?;
    let next_table = config_to_toml_table(&next.clone().normalized())?;
    update_shell_toml_atomic(path, |doc, existing| {
        if let Some(raw) = existing {
            let _ = parse_canonical_shell_config(raw)?;
        }
        Ok(apply_table_diff(
            TableTarget::Standard(doc.as_table_mut()),
            &TableDiff {
                base: &base_table,
                next: &next_table,
                prefix: "",
            },
        ))
    })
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
    Standard(&'a mut Table),
    Inline(&'a mut InlineTable),
}

impl TableTarget<'_> {
    fn contains_key(&self, key: &str) -> bool {
        match self {
            Self::Standard(table) => table.contains_key(key),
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
            Self::Standard(table) => match table.get_mut(key)? {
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

    fn child_is_empty_and_uncommented(&self, key: &str) -> bool {
        match self {
            Self::Standard(table) => match table.get(key) {
                Some(Item::Table(child)) => {
                    child.is_empty()
                        && !table
                            .key(key)
                            .and_then(|k| k.leaf_decor().prefix())
                            .and_then(|raw| raw.as_str())
                            .is_some_and(|s| s.contains('#'))
                        && !child
                            .decor()
                            .prefix()
                            .and_then(|raw| raw.as_str())
                            .is_some_and(|s| s.contains('#'))
                        && !child
                            .decor()
                            .suffix()
                            .and_then(|raw| raw.as_str())
                            .is_some_and(|s| s.contains('#'))
                }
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
            Self::Standard(table) => {
                if let Some(existing) = table.get_mut(key).and_then(Item::as_value_mut) {
                    *value.decor_mut() = existing.decor().clone();
                    *existing = value;
                } else {
                    table.insert(key, Item::Value(value));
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
            Self::Standard(table) => {
                let mut child = Table::new();
                if !apply_table_diff(TableTarget::Standard(&mut child), diff) {
                    return false;
                }
                table.insert(key, Item::Table(child));
                true
            }
            Self::Inline(table) => {
                let mut child = InlineTable::new();
                if !apply_table_diff(TableTarget::Inline(&mut child), diff) {
                    return false;
                }
                table.insert(key, EditValue::InlineTable(child));
                true
            }
        }
    }

    fn remove_key(&mut self, key: &str) -> bool {
        if !self.contains_key(key) {
            return false;
        }
        match self {
            Self::Standard(table) => remove_key_preserving_header(table, key),
            Self::Inline(table) => {
                table.remove(key);
            }
        }
        true
    }
}

struct TableDiff<'a> {
    base: &'a toml::Table,
    next: &'a toml::Table,
    prefix: &'a str,
}

fn apply_table_diff(mut target: TableTarget<'_>, diff: &TableDiff<'_>) -> bool {
    let mut changed = false;

    for (key, base_val) in diff
        .base
        .iter()
        .filter(|(key, _)| !diff.next.contains_key(*key))
    {
        changed |= remove_missing_key(&mut target, diff.prefix, key, base_val);
    }

    for (key, next_val) in diff
        .next
        .iter()
        .filter(|(key, val)| diff.base.get(*key) != Some(*val))
    {
        let base_val = diff.base.get(key);
        changed |= apply_updated_key(&mut target, diff.prefix, key, (base_val, next_val));
    }

    changed
}

fn remove_missing_key(
    target: &mut TableTarget<'_>,
    prefix: &str,
    key: &str,
    base_val: &toml::Value,
) -> bool {
    let doc_key = target.resolve_key(prefix, key).to_owned();
    let toml::Value::Table(base_sub) = base_val else {
        return target.remove_key(&doc_key);
    };
    let Some(child) = target.child_table(&doc_key) else {
        return target.remove_key(&doc_key);
    };
    let child_path = join_path(prefix, key);
    let empty_next = toml::Table::new();
    let mut changed = apply_table_diff(
        child,
        &TableDiff {
            base: base_sub,
            next: &empty_next,
            prefix: &child_path,
        },
    );
    if target.child_is_empty_and_uncommented(&doc_key) {
        changed |= target.remove_key(&doc_key);
    }
    changed
}

fn apply_updated_key(
    target: &mut TableTarget<'_>,
    prefix: &str,
    key: &str,
    pair: (Option<&toml::Value>, &toml::Value),
) -> bool {
    let doc_key = target.resolve_key(prefix, key).to_owned();
    let (base_val, next_val) = pair;
    let toml::Value::Table(next_sub) = next_val else {
        target.set_value(&doc_key, toml_value_to_edit(next_val));
        return true;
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
    match target.child_table(&doc_key) {
        Some(child) => apply_table_diff(child, &child_diff),
        None => target.insert_new_table(&doc_key, &child_diff),
    }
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

fn remove_key_preserving_header(table: &mut Table, key: &str) {
    let saved_prefix = table
        .key(key)
        .and_then(|k| k.leaf_decor().prefix())
        .and_then(|raw| raw.as_str())
        .filter(|prefix| prefix.contains('#'))
        .map(str::to_owned);

    let next_key = saved_prefix.as_ref().and_then(|_| {
        let mut iter = table.iter().map(|(k, _)| k.to_owned());
        iter.find(|k| k == key).and_then(|_| iter.next())
    });

    table.remove(key);

    let (Some(prefix), Some(successor)) = (saved_prefix, next_key) else {
        return;
    };

    let is_standard_table = matches!(
        table.get(&successor),
        Some(Item::Table(child)) if !child.is_dotted() && !child.is_implicit()
    );
    if is_standard_table {
        if let Some(Item::Table(child)) = table.get_mut(&successor) {
            prepend_decor_prefix(child.decor_mut(), &prefix);
        }
    } else if let Some(mut succ_key) = table.key_mut(&successor) {
        prepend_decor_prefix(succ_key.leaf_decor_mut(), &prefix);
    }
}

fn prepend_decor_prefix(decor: &mut Decor, prefix: &str) {
    let existing = decor
        .prefix()
        .and_then(|raw| raw.as_str())
        .unwrap_or("")
        .to_owned();
    decor.set_prefix(format!("{prefix}{existing}"));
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
