//! Page 5: Keybinds — declarative chord rebinding (`keybinds.toml`), live conflict badges,
//! window resize step stepper, `keybinds.luau` editor handoff & reload, and reset-all action.

use kylver_kit::{IconName, KylverLook};
use kylver_luau::{
    DEFAULT_RESIZE_STEP_PX, KeybindCategory, MAX_RESIZE_STEP_PX, MIN_RESIZE_STEP_PX,
};
use kylver_services::EditorTarget;
use rune::{El, row, text};

use crate::controls::{
    BadgeTone, Range, RowSpec, action_button, badge_pill, group_card, icon_button,
    keybind_capture_button, keyed_number_stepper, mono_font, option_row, section_heading,
    switch_row,
};
use crate::host::KeybindEntry;
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the Keybinds page.
pub const SEARCH_KEYWORDS: &str = "keybinds shortcuts hotkeys chords rebind resize step pixels keybinds.toml keybinds.luau workflow shell apps windows layout workspaces session conflict reset reload hardware media audio volume mute mic brightness keyboard backlight system overlays lock lockscreen clipboard emoji theme power menu bar toggle notifications dnd cheatsheet";

const PAGE_WIDE_KEYWORDS: &str = "keybinds shortcuts hotkeys chords rebind conflict";

/// Returns `true` if `needle` (already lowercased) matches any keybind or section on this page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    let any_conflicts = state.keybinds.iter().any(|kb| !kb.conflict_with.is_empty());
    state
        .keybinds
        .iter()
        .any(|kb| keybind_matches(kb, needle, any_conflicts))
}

fn keybind_matches(kb: &KeybindEntry, needle: &str, any_conflicts: bool) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle == "conflict" && any_conflicts {
        return !kb.conflict_with.is_empty();
    }
    if PAGE_WIDE_KEYWORDS.contains(needle) {
        return true;
    }
    kb.label.to_ascii_lowercase().contains(needle)
        || kb.id.to_ascii_lowercase().contains(needle)
        || kb.description.to_ascii_lowercase().contains(needle)
        || kb.current_chord.to_ascii_lowercase().contains(needle)
        || kb.default_chord.to_ascii_lowercase().contains(needle)
        || kb.category.label().to_ascii_lowercase().contains(needle)
}

/// Builds all visible Keybinds page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    let mut out = Vec::new();
    let mut first = true;

    for category in KeybindCategory::ALL {
        if let Some(card) = category_section(state, look, category, &needle, &matches) {
            out.push(section_heading(
                look,
                &category.label().to_ascii_uppercase(),
                first,
            ));
            first = false;
            out.push(card);
        }
    }

    if let Some(card) = workflows_section(state, look, &matches) {
        out.push(section_heading(look, "ADVANCED LUAU WORKFLOWS", first));
        first = false;
        out.push(card);
    }

    if matches("reset all keybinds defaults restore keybinds.toml") {
        let has_overrides = state.keybinds.iter().any(|kb| kb.overridden)
            || state.resize_step_px != DEFAULT_RESIZE_STEP_PX
            || !state.lockscreen_keybind_policy.is_default();
        out.push(
            row()
                .w_full()
                .pt(look.space.md)
                .justify_end()
                .child(action_button(
                    look,
                    "keybinds-reset-all".to_owned(),
                    "Reset all keybinds to defaults",
                    Some(IconName::Refresh),
                    false,
                    !has_overrides,
                    |s, _| s.reset_all_keybinds(),
                )),
        );
    }

    let _ = first;
    out
}

fn category_section(
    state: &SettingsState,
    look: &KylverLook,
    category: KeybindCategory,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows: Vec<Option<El>> = Vec::new();

    let any_conflicts = state.keybinds.iter().any(|kb| !kb.conflict_with.is_empty());
    for entry in state.keybinds.iter().filter(|kb| kb.category == category) {
        if !keybind_matches(entry, needle, any_conflicts) {
            continue;
        }
        rows.push(Some(keybind_row(state, look, entry)));
    }

    if category == KeybindCategory::WindowsLayout
        && matches("windows layout resize step pixels incremental width height keybinds.toml")
    {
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
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "keybinds-resize-step",
                "Window resize step",
                "Logical pixel increment applied per keyboard resize step (16–160 px).",
            )
            .overridden(overridden),
            stepper,
        )));
    }

    if category == KeybindCategory::WorkspacesSession
        && matches(
            "workspaces numbered switch move mod+1 mod+9 mod+0 mod+10 mod+shift+1 mod+shift+0",
        )
    {
        let summary = row()
            .gap(6.0)
            .items_center()
            .child(keycap_pill(look, "Mod + 1..9, 0"))
            .child(keycap_pill(look, "Mod + Shift + 1..9, 0"));
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "keybinds-numbered-workspaces",
                "Numbered workspaces (1–10)",
                "Switch to workspace 1–10 (Mod+0 for 10) or move the focused window with Shift. Customize in keybinds.luau.",
            ),
            summary,
        )));
    }

    if category == KeybindCategory::HardwareMedia
        && matches(
            "hardware media audio volume mute mic brightness keyboard backlight lock screen lockscreen allow keys keybinds.toml",
        )
    {
        let policy = state.lockscreen_keybind_policy;
        let checked =
            policy.allow_audio_keys || policy.allow_media_keys || policy.allow_brightness_keys;
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "keybinds-lockscreen-hardware-keys",
                "Allow media & brightness keys on lock screen",
                "Permit volume, mute, media transport, and backlight keys while the session is locked.",
            )
            .overridden(!policy.is_default()),
            checked,
            |s, enabled, _| {
                s.cancel_recording_keybind();
                s.set_lockscreen_hardware_keys_allowed(enabled);
            },
        )));
    }

    group_card(look, rows)
}

fn keybind_row(state: &SettingsState, look: &KylverLook, entry: &KeybindEntry) -> El {
    let recording = state.recording_keybind.as_deref() == Some(entry.id.as_str());

    let conflict_label = if entry.conflict_with.is_empty() {
        None
    } else {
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
    };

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
        format!("Reset {} to default ({})", entry.label, entry.default_chord),
        IconName::Refresh,
        !entry.overridden,
        move |s, _| s.reset_keybind(&reset_id),
    );

    let controls = row()
        .gap(8.0)
        .items_center()
        .child(capture)
        .child(reset_btn);

    option_row(
        look,
        RowSpec::new(&entry.id, &entry.label, &entry.description).overridden(entry.overridden),
        controls,
    )
}

fn workflows_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    if !matches(
        "advanced luau workflows keybinds.luau custom script editor reload override bundled",
    ) {
        return None;
    }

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

    let controls = row()
        .gap(8.0)
        .items_center()
        .child(status_pill)
        .child(open_btn)
        .child(reload_btn);

    group_card(
        look,
        vec![Some(option_row(
            look,
            RowSpec::new(
                "keybinds-workflow-script",
                "workflows/keybinds/keybinds.luau",
                "Programmatic keybind handlers, conditional macros, and custom Luau workflow logic.",
            )
            .overridden(is_override),
            controls,
        ))],
    )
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
