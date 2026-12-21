// SPDX-License-Identifier: MIT

//! Cursor discovery and keybinding presentation.

use kylver_luau::{
    BUILTIN_KEYBINDS, KeybindOverrides, KeybindSpec, detect_conflicts, format_key_chord,
    validate_chord,
};
use kylver_services::default_xdg_icon_dirs;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use crate::host::KeybindEntry;

/// Discovers installed XCursor theme names across explicit `icon_dirs` by checking for
/// `<dir>/<theme>/cursors/` subdirectories, deduplicating and sorting alphabetically.
#[must_use]
pub fn discover_cursor_themes_in(icon_dirs: &[PathBuf]) -> Vec<String> {
    icon_dirs
        .iter()
        .filter_map(|dir| fs::read_dir(dir).ok())
        .flatten()
        .flatten()
        .filter_map(cursor_theme_name)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn cursor_theme_name(entry: fs::DirEntry) -> Option<String> {
    let path = entry.path();
    if !path.is_dir() || !path.join("cursors").is_dir() {
        return None;
    }
    let name = entry.file_name().into_string().ok()?;
    if matches!(name.as_str(), "" | "default") || name.starts_with('.') {
        return None;
    }
    Some(name)
}

/// Discovers installed XCursor theme names from standard XDG icon directories.
#[must_use]
pub fn discover_cursor_themes() -> Vec<String> {
    let mut dirs = default_xdg_icon_dirs();
    for fallback in ["/usr/local/share/icons", "/usr/share/icons"] {
        let path = PathBuf::from(fallback);
        if !dirs.contains(&path) {
            dirs.push(path);
        }
    }
    discover_cursor_themes_in(&dirs)
}

/// Builds resolved [`KeybindEntry`] rows with active conflict annotations from `overrides`.
#[must_use]
pub fn resolve_keybind_entries(overrides: &KeybindOverrides) -> Vec<KeybindEntry> {
    let conflicts_by_chord = detect_conflicts(BUILTIN_KEYBINDS, overrides);
    BUILTIN_KEYBINDS
        .iter()
        .map(|spec| {
            let effective = overrides
                .effective_chord(spec.id, spec.default_chord)
                .to_owned();
            let active_aliases = overrides
                .active_aliases(spec)
                .iter()
                .map(|alias| (*alias).to_owned())
                .collect();
            let overridden = overrides.is_spec_overridden(spec);
            let conflict_with = collect_spec_conflicts(&conflicts_by_chord, spec, overrides);
            KeybindEntry {
                id: spec.id.to_owned(),
                category: spec.category,
                label: spec.label.to_owned(),
                description: spec.description.to_owned(),
                default_chord: spec.default_chord.to_owned(),
                default_aliases: spec
                    .default_aliases
                    .iter()
                    .map(|alias| (*alias).to_owned())
                    .collect(),
                current_chord: effective,
                active_aliases,
                overridden,
                conflict_with,
            }
        })
        .collect()
}

fn collect_spec_conflicts(
    conflicts_by_chord: &BTreeMap<String, Vec<String>>,
    spec: &KeybindSpec,
    overrides: &KeybindOverrides,
) -> Vec<String> {
    let mut others = BTreeSet::new();
    for chord in overrides.effective_chords(spec) {
        let canonical = validate_chord(chord)
            .map(|c| format_key_chord(&c))
            .unwrap_or_else(|_| chord.to_owned());
        let Some(ids) = conflicts_by_chord.get(&canonical) else {
            continue;
        };
        others.extend(
            ids.iter()
                .filter(|other| other.as_str() != spec.id)
                .cloned(),
        );
    }
    others.into_iter().collect()
}
