// SPDX-License-Identifier: MIT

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
