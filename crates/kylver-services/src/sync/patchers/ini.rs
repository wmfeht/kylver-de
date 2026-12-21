// SPDX-License-Identifier: MIT

use super::KeyRevertOutcome;
use crate::sync::OwnedKeyRecord;
use std::collections::{BTreeMap, BTreeSet};

use kylver_luau::SyncScalar;

fn parse_ini_section_header(trimmed: &str) -> Option<&str> {
    let rest = trimmed.strip_prefix('[')?;
    let close_idx = rest.find(']')?;
    let after = rest[close_idx + 1..].trim();
    if !after.is_empty() && !after.starts_with(['#', ';']) {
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
    let mut merge = IniMerge::default();
    if let Some(raw) = existing.filter(|raw| !raw.is_empty()) {
        merge.update_existing(raw, sections);
    }
    merge.append_missing_sections(sections);
    merge.render()
}

type Sections = BTreeMap<String, BTreeMap<String, SyncScalar>>;

#[derive(Default)]
struct IniMerge {
    lines: Vec<String>,
    written: BTreeMap<String, BTreeSet<String>>,
    seen_sections: BTreeSet<String>,
}

impl IniMerge {
    fn update_existing(&mut self, raw: &str, sections: &Sections) {
        let mut current_section = None;
        for raw_line in raw.lines() {
            let line = raw_line.trim_end_matches('\r');
            let trimmed = line.trim();

            if let Some(sec_name) = parse_ini_section_header(trimmed) {
                self.finish_section(current_section, sections);
                self.seen_sections.insert(sec_name.to_owned());
                current_section = Some(sec_name);
            } else if self.update_key(line, current_section, sections).is_some() {
                continue;
            }
            self.lines.push(line.to_owned());
        }
        self.finish_section(current_section, sections);
    }

    fn finish_section(&mut self, section: Option<&str>, sections: &Sections) {
        if let Some(name) = section {
            flush_missing_ini_keys(&mut self.lines, name, sections, &mut self.written);
        }
    }

    // A patched key consumes its original line even when a duplicate is suppressed.
    fn update_key(&mut self, line: &str, section: Option<&str>, sections: &Sections) -> Option<()> {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(['#', ';']) {
            return None;
        }
        let section = section?;
        let patch = sections.get(section)?;
        let (lhs, sep) = split_ini_key_prefix(line)?;
        let key = lhs.trim();
        let val = patch.get(key)?;
        if !self
            .written
            .get(section)
            .is_some_and(|keys| keys.contains(key))
        {
            self.lines
                .push(format!("{lhs}{sep}{}", val.to_plain_string()));
            self.written
                .entry(section.to_owned())
                .or_default()
                .insert(key.to_owned());
        }
        Some(())
    }

    fn append_missing_sections(&mut self, sections: &Sections) {
        let out_lines = &mut self.lines;
        for (sec_name, entries) in sections {
            if entries.is_empty() || self.seen_sections.contains(sec_name) {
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
    }

    fn render(&self) -> String {
        if self.lines.is_empty() {
            String::new()
        } else {
            let mut out = self.lines.join("\n");
            out.push('\n');
            out
        }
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

struct ParsedIniEntry {
    value: String,
    duplicate: bool,
}

fn parse_ini_values(raw: &str) -> BTreeMap<(String, String), ParsedIniEntry> {
    let mut values: BTreeMap<(String, String), ParsedIniEntry> = BTreeMap::new();
    let mut current_section: Option<&str> = None;
    for raw_line in raw.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if let Some(sec) = parse_ini_section_header(trimmed) {
            current_section = Some(sec);
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with(['#', ';']) {
            continue;
        }
        let Some(sec) = current_section else {
            continue;
        };
        if let Some((lhs, _sep)) = split_ini_key_prefix(line)
            && let Some(eq_idx) = line.find('=')
        {
            let key = lhs.trim().to_owned();
            let val = line[eq_idx + 1..].trim().to_owned();
            values
                .entry((sec.to_owned(), key))
                .and_modify(|entry| entry.duplicate = true)
                .or_insert(ParsedIniEntry {
                    value: val,
                    duplicate: false,
                });
        }
    }
    values
}

#[must_use]
pub fn collect_ini_owned_keys(existing: Option<&str>, sections: &Sections) -> Vec<OwnedKeyRecord> {
    let existing_vals = existing.map(parse_ini_values).unwrap_or_default();
    let mut out = Vec::new();
    for (sec_name, entries) in sections {
        for (key, scalar) in entries {
            let original = existing_vals
                .get(&(sec_name.clone(), key.clone()))
                .map(|entry| serde_json::Value::String(entry.value.clone()));
            out.push(OwnedKeyRecord {
                path: vec![sec_name.clone(), key.clone()],
                original,
                written: Some(serde_json::Value::String(scalar.to_plain_string())),
                appended_items: Vec::new(),
            });
        }
    }
    out
}

enum IniRevertAction<'a> {
    Restore(&'a str),
    Delete,
}

#[must_use]
pub fn revert_ini_keys(current: &str, keys: &[OwnedKeyRecord]) -> KeyRevertOutcome {
    let Ok(actions) = plan_ini_reverts(current, keys) else {
        return KeyRevertOutcome::Conflict;
    };
    if actions.is_empty() {
        return KeyRevertOutcome::Unchanged;
    }
    let mut reverter = IniReverter::default();
    let lines = reverter.apply(current, &actions);
    if lines.iter().all(|l| l.trim().is_empty()) {
        return KeyRevertOutcome::Empty;
    }
    let mut out = lines.join("\n");
    out.push('\n');
    KeyRevertOutcome::Patched(out)
}

fn plan_ini_reverts<'a>(
    current: &str,
    keys: &'a [OwnedKeyRecord],
) -> Result<BTreeMap<(&'a str, &'a str), IniRevertAction<'a>>, ()> {
    let current_vals = parse_ini_values(current);
    let mut actions = BTreeMap::new();
    for rec in keys {
        if let Some((target, action)) = plan_single_ini_revert(&current_vals, rec)? {
            actions.insert(target, action);
        }
    }
    Ok(actions)
}

type IniRevertEntry<'a> = ((&'a str, &'a str), IniRevertAction<'a>);

fn plan_single_ini_revert<'a>(
    current_vals: &BTreeMap<(String, String), ParsedIniEntry>,
    rec: &'a OwnedKeyRecord,
) -> Result<Option<IniRevertEntry<'a>>, ()> {
    let [sec, key] = rec.path.as_slice() else {
        return Err(());
    };
    let orig = optional_json_str(&rec.original)?;
    let written = optional_json_str(&rec.written)?;
    let cur = match current_vals.get(&(sec.clone(), key.clone())) {
        Some(entry) if entry.duplicate => return Err(()),
        Some(entry) => Some(entry.value.as_str()),
        None => None,
    };
    if cur == orig {
        return Ok(None);
    }
    if cur != written {
        return Err(());
    }
    let action = orig.map_or(IniRevertAction::Delete, IniRevertAction::Restore);
    Ok(Some(((sec.as_str(), key.as_str()), action)))
}

fn optional_json_str(val: &Option<serde_json::Value>) -> Result<Option<&str>, ()> {
    match val {
        None => Ok(None),
        Some(serde_json::Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(()),
    }
}

#[derive(Default)]
struct IniReverter<'a> {
    lines: Vec<String>,
    section_name: Option<&'a str>,
    section_header_idx: Option<usize>,
    section_deleted_key: bool,
    section_has_content: bool,
}

impl<'a> IniReverter<'a> {
    fn apply(
        &mut self,
        current: &'a str,
        actions: &BTreeMap<(&str, &str), IniRevertAction<'_>>,
    ) -> Vec<String> {
        for raw_line in current.lines() {
            self.process_line(raw_line.trim_end_matches('\r'), actions);
        }
        self.finish_section();
        while self.lines.last().is_some_and(|l| l.is_empty()) {
            self.lines.pop();
        }
        std::mem::take(&mut self.lines)
    }

    fn process_line(
        &mut self,
        line: &'a str,
        actions: &BTreeMap<(&str, &str), IniRevertAction<'_>>,
    ) {
        let trimmed = line.trim();
        if let Some(next_sec) = parse_ini_section_header(trimmed) {
            self.finish_section();
            self.section_header_idx = Some(self.lines.len());
            self.section_name = Some(next_sec);
            self.section_deleted_key = false;
            self.section_has_content = false;
            self.lines.push(line.to_owned());
            return;
        }
        if self.apply_key_line(line, actions) {
            return;
        }
        self.section_has_content |= !trimmed.is_empty();
        self.lines.push(line.to_owned());
    }

    fn apply_key_line(
        &mut self,
        line: &str,
        actions: &BTreeMap<(&str, &str), IniRevertAction<'_>>,
    ) -> bool {
        let Some(sec) = self.section_name else {
            return false;
        };
        let Some(result) = handle_ini_revert_line(line, sec, actions, &mut self.lines) else {
            return false;
        };
        match result {
            IniLineResult::Restored => self.section_has_content = true,
            IniLineResult::Deleted => self.section_deleted_key = true,
        }
        true
    }

    fn finish_section(&mut self) {
        let should_prune = self.section_deleted_key && !self.section_has_content;
        prune_empty_ini_section(&mut self.lines, self.section_header_idx, should_prune);
    }
}

enum IniLineResult {
    Restored,
    Deleted,
}

fn handle_ini_revert_line(
    line: &str,
    section: &str,
    actions: &BTreeMap<(&str, &str), IniRevertAction<'_>>,
    lines: &mut Vec<String>,
) -> Option<IniLineResult> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with(['#', ';']) {
        return None;
    }
    let (lhs, sep) = split_ini_key_prefix(line)?;
    let action = actions.get(&(section, lhs.trim()))?;
    match action {
        IniRevertAction::Restore(val) => {
            lines.push(format!("{lhs}{sep}{val}"));
            Some(IniLineResult::Restored)
        }
        IniRevertAction::Delete => Some(IniLineResult::Deleted),
    }
}

fn prune_empty_ini_section(lines: &mut Vec<String>, header_idx: Option<usize>, should_prune: bool) {
    let (true, Some(idx)) = (should_prune, header_idx) else {
        return;
    };
    lines.truncate(idx);
    if lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
}
