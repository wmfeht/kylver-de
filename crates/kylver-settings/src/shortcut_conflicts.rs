// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};

use kylver_luau::{format_key_chord, validate_chord};
use kylver_tokens::KeyboardConfig;

use crate::host::KeybindEntry;

pub const LAYOUT_SWITCH_CONFLICT_ID: &str = "input-xkb-layout-switch";
pub const LAYOUT_SWITCH_TITLE: &str = "Layout Switch Shortcut";
pub const LAYOUT_SWITCH_ROW_KEY: &str = "settings-row-input-xkb-layout-switch";
pub const LAYOUT_SWITCH_WRAP_KEY: &str = "input-xkb-layout-switch-wrap";
pub const LAYOUT_SWITCH_CHOICE_FOCUS_KEY: &str = "settings-choice-input-xkb-layout-switch-toggle";
pub const LAYOUT_SWITCH_CLEAR_FOCUS_KEY: &str = "input-xkb-layout-switch-clear";

pub const LAYOUT_SWITCH_OPTIONS: &[(&str, Option<&str>)] = &[
    ("None", None),
    ("Alt + Shift", Some("grp:alt_shift_toggle")),
    ("Mod + Space", Some("grp:win_space_toggle")),
    ("Caps Lock", Some("grp:caps_toggle")),
];

pub const LAYOUT_SWITCH_TOKENS: &[&str] = &[
    "grp:alt_shift_toggle",
    "grp:win_space_toggle",
    "grp:caps_toggle",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConflictTarget {
    Keybind {
        id: String,
        label: String,
        chord: String,
        via_alias: bool,
    },
    LayoutSwitch {
        label: String,
        chord: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutSwitchConflict {
    pub id: String,
    pub label: String,
    pub chord: String,
    pub via_alias: bool,
}

#[must_use]
pub fn xkb_layout_count(layout: &str) -> usize {
    let count = layout
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .count();
    count.max(1)
}

#[must_use]
pub fn active_layout_switch_option(options: &str) -> Option<&'static str> {
    options
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .rev()
        .find_map(|tok| LAYOUT_SWITCH_TOKENS.iter().copied().find(|&g| g == tok))
}

#[must_use]
pub fn layout_switch_label(token: Option<&str>) -> &'static str {
    LAYOUT_SWITCH_OPTIONS
        .iter()
        .find_map(|&(label, opt)| (opt == token).then_some(label))
        .unwrap_or("None")
}

#[must_use]
pub fn layout_switch_canonical_chord(token: &str) -> Option<String> {
    match token {
        "grp:win_space_toggle" => canonical_chord("Super+Space"),
        _ => None,
    }
}

#[must_use]
pub fn canonical_chord(chord: &str) -> Option<String> {
    validate_chord(chord)
        .ok()
        .map(|parsed| format_key_chord(&parsed))
}

#[must_use]
pub fn format_display_chord(chord: &str) -> String {
    let canonical = canonical_chord(chord).unwrap_or_else(|| chord.trim().to_owned());
    canonical.replace('+', " + ")
}

#[must_use]
pub fn active_layout_switch_chord(keyboard: &KeyboardConfig) -> Option<(&'static str, String)> {
    if xkb_layout_count(&keyboard.layout) <= 1 {
        return None;
    }
    let token = active_layout_switch_option(&keyboard.options)?;
    let chord = layout_switch_canonical_chord(token)?;
    Some((token, chord))
}

fn entry_chord_refs(entry: &KeybindEntry) -> impl Iterator<Item = (&str, bool)> {
    std::iter::once((entry.current_chord.as_str(), false))
        .chain(entry.active_aliases.iter().map(|a| (a.as_str(), true)))
}

fn build_chord_index(
    entries: &[KeybindEntry],
    keyboard: &KeyboardConfig,
) -> BTreeMap<String, Vec<String>> {
    let mut by_chord: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for entry in entries {
        for (raw, _) in entry_chord_refs(entry) {
            let Some(parsed) = canonical_chord(raw) else {
                continue;
            };
            push_unique(by_chord.entry(parsed).or_default(), &entry.id);
        }
    }
    if let Some((_, chord)) = active_layout_switch_chord(keyboard) {
        push_unique(
            by_chord.entry(chord).or_default(),
            LAYOUT_SWITCH_CONFLICT_ID,
        );
    }
    by_chord
}

fn push_unique(ids: &mut Vec<String>, candidate: &str) {
    if !ids.iter().any(|existing| existing == candidate) {
        ids.push(candidate.to_owned());
    }
}

pub fn apply_shortcut_conflicts(entries: &mut [KeybindEntry], keyboard: &KeyboardConfig) {
    let by_chord = build_chord_index(entries, keyboard);
    for entry in entries {
        let mut others = BTreeSet::new();
        for (raw, _) in entry_chord_refs(entry) {
            let Some(parsed) = canonical_chord(raw) else {
                continue;
            };
            if let Some(ids) = by_chord.get(&parsed) {
                others.extend(
                    ids.iter()
                        .filter(|other| other.as_str() != entry.id)
                        .cloned(),
                );
            }
        }
        entry.conflict_with = others.into_iter().collect();
    }
}

fn match_chord_with_entry(entry: &KeybindEntry, target: &str) -> Option<(String, bool)> {
    for (raw, via_alias) in entry_chord_refs(entry) {
        if let Some(parsed) = canonical_chord(raw)
            && parsed == target
        {
            return Some((parsed, via_alias));
        }
    }
    None
}

#[must_use]
pub fn layout_switch_conflicts(
    entries: &[KeybindEntry],
    keyboard: &KeyboardConfig,
) -> Vec<LayoutSwitchConflict> {
    let Some((_, target)) = active_layout_switch_chord(keyboard) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let (chord, via_alias) = match_chord_with_entry(entry, &target)?;
            Some(LayoutSwitchConflict {
                id: entry.id.clone(),
                label: entry.label.clone(),
                chord,
                via_alias,
            })
        })
        .collect()
}

#[must_use]
pub fn keybind_conflict_targets(
    entry: &KeybindEntry,
    entries: &[KeybindEntry],
    keyboard: &KeyboardConfig,
) -> Vec<ConflictTarget> {
    let mut targets = Vec::new();
    let entry_chords: Vec<String> = entry_chord_refs(entry)
        .filter_map(|(raw, _)| canonical_chord(raw))
        .collect();
    if let Some(switch_target) = find_layout_switch_target(&entry_chords, keyboard) {
        targets.push(switch_target);
    }
    for other in entries {
        if other.id == entry.id {
            continue;
        }
        if let Some(target) = find_competing_keybind(&entry_chords, other) {
            targets.push(target);
        }
    }
    targets
}

fn find_layout_switch_target(
    entry_chords: &[String],
    keyboard: &KeyboardConfig,
) -> Option<ConflictTarget> {
    let (_, switch_chord) = active_layout_switch_chord(keyboard)?;
    entry_chords
        .contains(&switch_chord)
        .then_some(ConflictTarget::LayoutSwitch {
            label: LAYOUT_SWITCH_TITLE.to_owned(),
            chord: switch_chord,
        })
}

fn find_competing_keybind(entry_chords: &[String], other: &KeybindEntry) -> Option<ConflictTarget> {
    entry_chords.iter().find_map(|chord| {
        let (matched, via_alias) = match_chord_with_entry(other, chord)?;
        Some(ConflictTarget::Keybind {
            id: other.id.clone(),
            label: other.label.clone(),
            chord: matched,
            via_alias,
        })
    })
}

#[must_use]
pub fn keybind_matches_chord(entry: &KeybindEntry, needle: &str) -> bool {
    let Some(target) = canonical_chord(needle) else {
        return false;
    };
    match_chord_with_entry(entry, &target).is_some()
}

#[must_use]
pub fn layout_switch_matches_chord(keyboard: &KeyboardConfig, needle: &str) -> bool {
    let Some(target) = canonical_chord(needle) else {
        return false;
    };
    active_layout_switch_chord(keyboard).is_some_and(|(_, chord)| chord == target)
}

#[must_use]
pub fn conflict_display_label(id: &str, entries: &[KeybindEntry]) -> String {
    if id == LAYOUT_SWITCH_CONFLICT_ID {
        return LAYOUT_SWITCH_TITLE.to_owned();
    }
    entries
        .iter()
        .find(|kb| kb.id == id)
        .map_or_else(|| id.to_owned(), |kb| kb.label.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_luau::KeybindCategory;

    fn sample_entry(id: &str, label: &str, chord: &str, aliases: &[&str]) -> KeybindEntry {
        KeybindEntry {
            id: id.to_owned(),
            category: KeybindCategory::ShellApps,
            label: label.to_owned(),
            description: String::new(),
            default_chord: chord.to_owned(),
            default_aliases: aliases.iter().map(|s| (*s).to_owned()).collect(),
            current_chord: chord.to_owned(),
            active_aliases: aliases.iter().map(|s| (*s).to_owned()).collect(),
            overridden: false,
            conflict_with: Vec::new(),
        }
    }

    fn two_layout_win_space() -> KeyboardConfig {
        KeyboardConfig {
            layout: "us,de".to_owned(),
            variant: ",".to_owned(),
            options: "grp:win_space_toggle".to_owned(),
            ..KeyboardConfig::default()
        }
    }

    #[test]
    fn normalizes_super_and_mod_consistently() {
        assert_eq!(format_display_chord("Super+Space"), "Mod + Space");
        assert_eq!(format_display_chord("mod+space"), "Mod + Space");
        assert_eq!(format_display_chord("Mod+Space"), "Mod + Space");
        assert_eq!(
            layout_switch_canonical_chord("grp:win_space_toggle").as_deref(),
            Some("Mod+Space")
        );
        assert_eq!(layout_switch_canonical_chord("grp:alt_shift_toggle"), None);
        assert_eq!(layout_switch_canonical_chord("grp:caps_toggle"), None);
    }

    #[test]
    fn detects_two_layout_switch_collision_and_ignores_single_layout() {
        let mut entries = vec![
            sample_entry("launcher_toggle", "Toggle Launcher", "Mod+Space", &[]),
            sample_entry(
                "workspace_up",
                "Previous Workspace",
                "Mod+Shift+Tab",
                &["Mod+U"],
            ),
        ];

        let two = two_layout_win_space();
        apply_shortcut_conflicts(&mut entries, &two);
        assert_eq!(entries[0].conflict_with, vec![LAYOUT_SWITCH_CONFLICT_ID]);
        assert!(entries[1].conflict_with.is_empty());

        let switch_conflicts = layout_switch_conflicts(&entries, &two);
        assert_eq!(switch_conflicts.len(), 1);
        assert_eq!(switch_conflicts[0].id, "launcher_toggle");
        assert!(!switch_conflicts[0].via_alias);

        let one = KeyboardConfig {
            layout: "us".to_owned(),
            ..two
        };
        apply_shortcut_conflicts(&mut entries, &one);
        assert!(entries[0].conflict_with.is_empty());
        assert!(layout_switch_conflicts(&entries, &one).is_empty());
    }

    #[test]
    fn detects_enabled_alias_collisions_and_clears_after_override() {
        let mut entries = vec![
            sample_entry("launcher_toggle", "Toggle Launcher", "Super+U", &[]),
            sample_entry(
                "workspace_up",
                "Previous Workspace",
                "Mod+Shift+Tab",
                &["Mod+U"],
            ),
        ];
        let kb = KeyboardConfig::default();
        apply_shortcut_conflicts(&mut entries, &kb);
        assert_eq!(entries[0].conflict_with, vec!["workspace_up"]);
        assert_eq!(entries[1].conflict_with, vec!["launcher_toggle"]);

        let targets = keybind_conflict_targets(&entries[0], &entries, &kb);
        assert_eq!(
            targets,
            vec![ConflictTarget::Keybind {
                id: "workspace_up".to_owned(),
                label: "Previous Workspace".to_owned(),
                chord: "Mod+U".to_owned(),
                via_alias: true,
            }]
        );

        entries[1].current_chord = "Mod+K".to_owned();
        entries[1].active_aliases.clear();
        apply_shortcut_conflicts(&mut entries, &kb);
        assert!(entries[0].conflict_with.is_empty());
        assert!(entries[1].conflict_with.is_empty());
    }

    #[test]
    fn detects_layout_switch_collision_with_enabled_alias() {
        let entries = vec![sample_entry(
            "custom_switch",
            "Custom Switch",
            "Mod+K",
            &["Super+Space"],
        )];
        let kb = two_layout_win_space();
        let conflicts = layout_switch_conflicts(&entries, &kb);
        assert_eq!(
            conflicts,
            vec![LayoutSwitchConflict {
                id: "custom_switch".to_owned(),
                label: "Custom Switch".to_owned(),
                chord: "Mod+Space".to_owned(),
                via_alias: true,
            }]
        );
        assert!(keybind_matches_chord(&entries[0], "Mod+Space"));
        assert!(layout_switch_matches_chord(&kb, "super+space"));
    }

    #[test]
    fn xkb_layout_count_and_last_wins_option_match_input_page() {
        assert_eq!(xkb_layout_count(""), 1);
        assert_eq!(xkb_layout_count("us"), 1);
        assert_eq!(xkb_layout_count("us, de, "), 2);
        assert_eq!(
            active_layout_switch_option("grp:alt_shift_toggle,grp:win_space_toggle"),
            Some("grp:win_space_toggle")
        );
        assert_eq!(active_layout_switch_option("caps:escape"), None);
    }
}
