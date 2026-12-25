// SPDX-License-Identifier: MIT

//! Page 5: Keybinds — declarative chord rebinding (`keybinds.toml`), live conflict badges,
//! window resize step stepper, `keybinds.luau` editor handoff & reload, and reset-all action.

use std::fmt::Write as _;

use kylver_kit::{IconName, KylverLook};
use kylver_luau::{
    DEFAULT_RESIZE_STEP_PX, KeybindCategory, LockscreenKeybindPolicy, MAX_RESIZE_STEP_PX,
    MIN_RESIZE_STEP_PX,
};
use kylver_services::EditorTarget;
use rune::{El, col, row, text};

use crate::controls::{
    BadgeTone, Range, RowSpec, action_button, badge_pill, group_card, icon_button,
    keybind_capture_button, keyed_number_stepper, mono_font, option_row, row_desc_font,
    section_heading, switch_row,
};
use crate::host::KeybindEntry;
use crate::search::{SearchMeta, SearchQuery};
use crate::state::{PageTarget, SettingsPage, SettingsState};

/// Searchable keywords for global settings search across the Keybinds page.
pub const SEARCH_KEYWORDS: &str = "keybinds shortcuts hotkeys chords rebind resize step pixels keybinds.toml keybinds.luau workflow shell apps windows layout workspaces session conflict reset reload hardware media audio volume mute mic brightness keyboard backlight system overlays lock lockscreen clipboard emoji theme power menu bar toggle notifications dnd cheatsheet universal copy paste cut super terminal";

const PAGE_WIDE_KEYWORDS: &str = "keybinds shortcuts hotkeys chords rebind conflict";

const RESIZE_STEP_META: SearchMeta = SearchMeta::new(
    "keybinds-resize-step",
    "Window resize step",
    "Logical pixel increment applied per keyboard resize step (16\u{2013}160 px).",
    "windows layout resize step pixels incremental width height keybinds.toml",
);
const NUMBERED_WORKSPACES_META: SearchMeta = SearchMeta::new(
    "keybinds-numbered-workspaces",
    "Numbered workspaces (1\u{2013}10)",
    "Mod+1\u{2013}0 switches workspace. Add Shift to move a window or, on scroll, Ctrl to move a column.",
    "workspaces numbered switch move mod+1 mod+9 mod+0 mod+10 mod+shift+1 mod+shift+0 session",
);
const LOCKSCREEN_KEYS_META: SearchMeta = SearchMeta::new(
    "keybinds-lockscreen-hardware-keys",
    "Lock-screen key permissions",
    "Manage Volume & mute, Playback, and Brightness keys while locked in Power & Lock. Reset all keybinds restores all three to allowed.",
    "hardware media audio volume mute mic brightness keyboard backlight lock screen lockscreen allow keys keybinds.toml power",
);
const UNIVERSAL_COPY_PASTE_META: SearchMeta = SearchMeta::new(
    "keybinds-universal-copy-paste",
    "Universal Super+C / Super+V copy & paste",
    "Translate Super+C/V/X to Ctrl+Shift+C/V in terminals and Ctrl+C/V/X in other apps. Excluded VMs and remote viewers receive raw Super chords.",
    "system overlays universal copy paste cut super clipboard terminal exclusions keybinds.toml",
);
const WORKFLOWS_META: SearchMeta = SearchMeta::new(
    "keybinds-workflow-script",
    "workflows/keybinds/keybinds.luau",
    "Programmatic keybind handlers, conditional macros, and custom Luau workflow logic.",
    "advanced luau workflows keybinds.luau custom script editor reload override bundled",
);
const RESET_ALL_META: SearchMeta = SearchMeta::new(
    "keybinds-reset-all",
    "Reset all keybinds",
    "Restore keybinds, resize step, universal copy/paste, and lock-screen Volume & mute, Playback, and Brightness permissions to defaults (all allowed) in keybinds.toml.",
    "reset all keybinds defaults restore keybinds.toml lockscreen volume playback brightness",
);

const STATIC_METAS: &[SearchMeta] = &[
    RESIZE_STEP_META,
    NUMBERED_WORKSPACES_META,
    LOCKSCREEN_KEYS_META,
    UNIVERSAL_COPY_PASTE_META,
    WORKFLOWS_META,
    RESET_ALL_META,
];

#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    matches_query(state, &SearchQuery::parse(needle))
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if query.is_empty() || STATIC_METAS.iter().any(|meta| meta.matches(query)) {
        return true;
    }
    let any_conflicts = state.keybinds.iter().any(|kb| !kb.conflict_with.is_empty());
    state
        .keybinds
        .iter()
        .any(|kb| keybind_matches(kb, query, any_conflicts))
}

fn keybind_matches(kb: &KeybindEntry, query: &SearchQuery, any_conflicts: bool) -> bool {
    if query.is_empty() {
        return true;
    }
    if query.tokens() == ["conflict"] && any_conflicts {
        return !kb.conflict_with.is_empty();
    }
    if query.matches_text(PAGE_WIDE_KEYWORDS) {
        return true;
    }
    let mut fields: Vec<&str> = vec![
        &kb.label,
        &kb.id,
        &kb.description,
        &kb.current_chord,
        &kb.default_chord,
        kb.category.label(),
    ];
    fields.extend(kb.active_aliases.iter().map(String::as_str));
    fields.extend(kb.default_aliases.iter().map(String::as_str));
    query.matches_fields(&fields)
}

#[must_use]
pub fn build(state: &SettingsState) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);

    let mut out = Vec::new();

    for category in KeybindCategory::ALL {
        if let Some(card) = category_section(state, category, &query) {
            out.push(section_heading(
                look,
                &category.label().to_ascii_uppercase(),
                out.is_empty(),
            ));
            out.push(card);
        }
    }

    if let Some(card) = workflows_section(state, look, &query) {
        out.push(section_heading(
            look,
            "ADVANCED LUAU WORKFLOWS",
            out.is_empty(),
        ));
        out.push(card);
    }

    if RESET_ALL_META.matches(&query) {
        out.push(reset_all_row(state));
    }
    out
}

fn reset_all_row(state: &SettingsState) -> El {
    let look = &state.look;
    let has_overrides = state.keybinds.iter().any(|kb| kb.overridden)
        || state.resize_step_px != DEFAULT_RESIZE_STEP_PX
        || !state.lockscreen_keybind_policy.is_default()
        || !state.universal_copy_paste_policy.is_default();
    let note = col().grow(1.0).shrink().min_w(220.0).child(
        text(RESET_ALL_META.description)
            .key("keybinds-reset-all-description")
            .font(row_desc_font(look))
            .color(look.kit.c.text_muted)
            .wrap(),
    );
    row()
        .w_full()
        .pt(look.space.md)
        .flex_wrap()
        .gaps(10.0, look.space.xl)
        .items_center()
        .child(note)
        .child(action_button(
            look,
            "keybinds-reset-all".to_owned(),
            "Reset all keybinds to defaults",
            Some(IconName::Refresh),
            false,
            !has_overrides,
            |s, _| s.reset_all_keybinds(),
        ))
}

fn category_section(
    state: &SettingsState,
    category: KeybindCategory,
    query: &SearchQuery,
) -> Option<El> {
    let look = &state.look;
    let any_conflicts = state.keybinds.iter().any(|kb| !kb.conflict_with.is_empty());
    let mut rows: Vec<_> = state
        .keybinds
        .iter()
        .filter(|kb| kb.category == category)
        .filter(|kb| keybind_matches(kb, query, any_conflicts))
        .map(|entry| Some(keybind_row(state, look, entry)))
        .collect();
    let extra = match category {
        KeybindCategory::WindowsLayout => RESIZE_STEP_META
            .matches(query)
            .then(|| resize_step_row(state)),
        KeybindCategory::WorkspacesSession => NUMBERED_WORKSPACES_META
            .matches(query)
            .then(|| numbered_workspaces_row(look)),
        KeybindCategory::HardwareMedia => LOCKSCREEN_KEYS_META
            .matches(query)
            .then(|| lockscreen_keys_row(state)),
        KeybindCategory::SystemOverlays => UNIVERSAL_COPY_PASTE_META
            .matches(query)
            .then(|| universal_copy_paste_row(state)),
        _ => None,
    };
    if extra.is_some() {
        rows.push(extra);
    }
    group_card(look, rows)
}

fn resize_step_row(state: &SettingsState) -> El {
    let look = &state.look;
    let overridden = state.resize_step_px != DEFAULT_RESIZE_STEP_PX;
    let stepper = keyed_number_stepper(
        look,
        "keybinds-resize-step".to_owned(),
        "Window resize step".to_owned(),
        f64::from(state.resize_step_px),
        Range::new(
            f64::from(MIN_RESIZE_STEP_PX),
            f64::from(MAX_RESIZE_STEP_PX),
            8.0,
        ),
        "px",
        false,
        |s, val, _| {
            s.cancel_recording_keybind();
            s.set_resize_step_px(val.round() as i32);
        },
    );
    option_row(
        look,
        RESIZE_STEP_META.row_spec().overridden(overridden),
        stepper,
    )
}

fn numbered_workspaces_row(look: &KylverLook) -> El {
    let summary = row()
        .gap(6.0)
        .items_center()
        .child(keycap_pill(look, "Mod + 1..9, 0"))
        .child(keycap_pill(look, "Mod + Shift + 1..9, 0"));
    option_row(look, NUMBERED_WORKSPACES_META.row_spec(), summary)
}

#[must_use]
pub fn format_lockscreen_keys_summary(policy: LockscreenKeybindPolicy) -> String {
    format!("{} of 3 allowed", policy.allowed_count())
}

fn lockscreen_keys_row(state: &SettingsState) -> El {
    let look = &state.look;
    let policy = state.lockscreen_keybind_policy;
    let summary = format_lockscreen_keys_summary(policy);
    let tone = if policy.is_default() {
        BadgeTone::Muted
    } else {
        BadgeTone::Accent
    };
    let controls = row()
        .gap(8.0)
        .items_center()
        .child(badge_pill(look, &summary, tone).key("keybinds-lockscreen-keys-summary"))
        .child(action_button(
            look,
            "keybinds-open-power-lock".to_owned(),
            "Power & Lock",
            Some(IconName::ArrowRight),
            false,
            false,
            |s, tx| {
                s.cancel_recording_keybind();
                s.apply_page_target(&PageTarget {
                    page: SettingsPage::PowerLock,
                    section: Some("lock-keys".to_owned()),
                    connector: None,
                });
                if let Some(scroll_key) = s.pending_scroll_target.take() {
                    tx.scroll_into_view_in("settings-page-scroll", &scroll_key);
                }
            },
        ));
    option_row(
        look,
        LOCKSCREEN_KEYS_META
            .row_spec()
            .overridden(!policy.is_default()),
        controls,
    )
}

fn universal_copy_paste_row(state: &SettingsState) -> El {
    let look = &state.look;
    let policy = &state.universal_copy_paste_policy;
    switch_row(
        look,
        UNIVERSAL_COPY_PASTE_META
            .row_spec()
            .overridden(!policy.is_default()),
        policy.enabled,
        |s, enabled, _| {
            s.cancel_recording_keybind();
            s.set_universal_copy_paste_enabled(enabled);
        },
    )
}

fn format_chord(chord: &str) -> String {
    chord.replace('+', " + ")
}

fn format_chords<'a>(chords: impl IntoIterator<Item = &'a str>) -> String {
    chords
        .into_iter()
        .map(format_chord)
        .collect::<Vec<_>>()
        .join(", ")
}

fn active_keybind_description(entry: &KeybindEntry) -> String {
    if entry.active_aliases.is_empty() {
        entry.description.clone()
    } else {
        format!(
            "{} Also: {}.",
            entry.description,
            format_chords(entry.active_aliases.iter().map(String::as_str))
        )
    }
}

fn push_disabled_aliases(out: &mut String, disabled_aliases: &[&str]) {
    let noun = if disabled_aliases.len() == 1 {
        "alias"
    } else {
        "aliases"
    };
    write!(
        out,
        " Disabled {noun}: {}.",
        format_chords(disabled_aliases.iter().copied())
    )
    .ok();
}

fn keybind_description(entry: &KeybindEntry) -> String {
    let disabled_aliases = entry.disabled_aliases();
    let disabled_default = entry.disabled_default_chord();
    if disabled_aliases.is_empty() && disabled_default.is_none() {
        return active_keybind_description(entry);
    }
    let mut out = entry.description.clone();
    if let Some(default_chord) = disabled_default {
        write!(out, " Disabled default: {}.", format_chord(default_chord)).ok();
    }
    if !disabled_aliases.is_empty() {
        push_disabled_aliases(&mut out, &disabled_aliases);
    }
    out
}

fn disabled_badge_label(
    disabled_aliases: &[&str],
    disabled_default: Option<&str>,
) -> Option<&'static str> {
    match (disabled_aliases.len(), disabled_default.is_some()) {
        (0, false) => None,
        (0, true) => Some("Default disabled"),
        (1, _) => Some("Alias disabled"),
        _ => Some("Aliases disabled"),
    }
}

fn reset_button_label(entry: &KeybindEntry) -> String {
    if entry.default_aliases.is_empty() {
        format!("Reset {} to default ({})", entry.label, entry.default_chord)
    } else {
        format!(
            "Reset {} to default ({}, {})",
            entry.label,
            entry.default_chord,
            entry.default_aliases.join(", ")
        )
    }
}

fn conflict_badge_label(state: &SettingsState, entry: &KeybindEntry) -> Option<String> {
    if entry.conflict_with.is_empty() {
        return None;
    }
    let names: Vec<&str> = entry
        .conflict_with
        .iter()
        .map(|other_id| {
            state
                .keybinds
                .iter()
                .find(|kb| kb.id == *other_id)
                .map_or(other_id.as_str(), |kb| kb.label.as_str())
        })
        .collect();
    Some(format!("Conflicts with {}", names.join(", ")))
}

fn keybind_row(state: &SettingsState, look: &KylverLook, entry: &KeybindEntry) -> El {
    let recording = state.recording_keybind.as_deref() == Some(entry.id.as_str());
    let conflict_label = conflict_badge_label(state, entry);
    let disabled_aliases = entry.disabled_aliases();
    let disabled_default = entry.disabled_default_chord();

    let capture_id = entry.id.clone();
    let capture = keybind_capture_button(
        look,
        format!("keybind-capture-{}", entry.id),
        &entry.label,
        &entry.current_chord,
        recording,
        conflict_label.as_deref(),
        move |s, _| s.start_recording_keybind(&capture_id),
    );

    let reset_id = entry.id.clone();
    let reset_btn = icon_button(
        look,
        format!("keybind-reset-{}", entry.id),
        reset_button_label(entry),
        IconName::Refresh,
        !entry.overridden,
        move |s, _| s.reset_keybind(&reset_id),
    );

    let mut controls = row().gap(8.0).items_center();
    if let Some(badge) = disabled_badge_label(&disabled_aliases, disabled_default) {
        controls = controls.child(
            badge_pill(look, badge, BadgeTone::Warning)
                .key(format!("keybind-disabled-badge-{}", entry.id)),
        );
    }
    controls = controls.child(capture).child(reset_btn);

    let description = keybind_description(entry);
    option_row(
        look,
        RowSpec::new(&entry.id, &entry.label, &description).overridden(entry.overridden),
        controls,
    )
}

fn workflows_section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    if !WORKFLOWS_META.matches(query) {
        return None;
    }

    let (is_override, target) = workflow_script(state);
    let controls = workflow_controls(look, is_override, target);
    group_card(
        look,
        vec![Some(option_row(
            look,
            WORKFLOWS_META.row_spec().overridden(is_override),
            controls,
        ))],
    )
}

fn workflow_script(state: &SettingsState) -> (bool, EditorTarget) {
    let entry = state
        .luau_configs
        .iter()
        .find(|cfg| cfg.id == "kylver.keybinds");
    let is_override = entry.is_some_and(|e| e.is_user_override);
    let target = entry.map_or_else(
        || {
            EditorTarget::File(
                state
                    .diagnostics
                    .workflows_dir
                    .join("keybinds/keybinds.luau"),
            )
        },
        |e| e.target.clone(),
    );

    (is_override, target)
}

fn workflow_controls(look: &KylverLook, is_override: bool, target: EditorTarget) -> El {
    let status_pill = if is_override {
        badge_pill(look, "User override", BadgeTone::Accent)
    } else {
        badge_pill(look, "Bundled default", BadgeTone::Muted)
    };

    let open_btn = action_button(
        look,
        "keybinds-open-luau".to_owned(),
        "Open in Editor",
        Some(IconName::ExternalLink),
        false,
        false,
        move |s, _| {
            s.cancel_recording_keybind();
            s.open_in_editor(&target);
        },
    );

    let reload_btn = icon_button(
        look,
        "keybinds-reload-workflows".to_owned(),
        "Reload workflows",
        IconName::Refresh,
        false,
        |s, _| {
            s.cancel_recording_keybind();
            s.reload_workflows();
        },
    );

    row()
        .gap(8.0)
        .items_center()
        .child(status_pill)
        .child(open_btn)
        .child(reload_btn)
}

fn keycap_pill(look: &KylverLook, label: &str) -> El {
    let c = &look.kit.c;
    row()
        .px(8.0)
        .py(3.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(look.fill.muted)
        .border(1.0, crate::controls::control_border(look))
        .child(
            text(label.to_owned())
                .font(mono_font(look))
                .color(c.text_muted),
        )
}
