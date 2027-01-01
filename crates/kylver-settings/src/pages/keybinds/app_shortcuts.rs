// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_protocol::ipc::{AppHotkeySource, AppHotkeySummary};
use kylver_tokens::SavedAppShortcut;
use rune::{El, col, row, text};

use crate::controls::{
    BadgeTone, KeycapSpec, RowSpec, action_button, badge_pill, group_card, icon_button,
    keybind_capture_keycap, option_row, row_desc_font,
};
use crate::search::SearchMeta;
use crate::shortcut_conflicts::canonical_chord;
use crate::state::SettingsState;

use super::ViewFilter;

pub(super) const APP_SHORTCUTS_SECTION_KEY: &str = "keybinds-section-app-shortcuts";
pub(super) const APP_SHORTCUTS_CARD_KEY: &str = "keybinds-card-app-shortcuts";
pub(super) const APP_SHORTCUTS_META: SearchMeta = SearchMeta::new(
    "keybinds-app-shortcuts",
    "App shortcuts",
    "Manage saved GlobalShortcuts portal bindings and active xx-hotkey-v1 bindings registered by applications.",
    "app shortcuts global shortcuts xx-hotkey portal push-to-talk revoke rebind mouse4 mouse5",
);

pub(super) fn has_app_shortcuts(state: &SettingsState) -> bool {
    !state.app_shortcuts.apps.is_empty()
        || state
            .active_app_hotkeys
            .iter()
            .any(|hk| hk.source == AppHotkeySource::XxHotkey)
}

fn normalize_for_conflict(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let normalized = trimmed
        .split('+')
        .map(|part| match part.trim().to_ascii_lowercase().as_str() {
            "logo" | "super" | "meta" | "mod" => "super".to_owned(),
            "ctrl" | "control" => "ctrl".to_owned(),
            "alt" => "alt".to_owned(),
            "shift" => "shift".to_owned(),
            other => other.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("+");
    canonical_chord(&normalized).unwrap_or(normalized)
}

fn trigger_conflict_label(
    state: &SettingsState,
    app_id: &str,
    shortcut_id: &str,
    trigger: &str,
) -> Option<String> {
    let target = normalize_for_conflict(trigger);
    if target.is_empty() {
        return None;
    }
    for kb in &state.keybinds {
        if normalize_for_conflict(&kb.current_chord) == target {
            return Some(format!("Kylver: {}", kb.label));
        }
    }
    state
        .app_shortcuts
        .find_trigger_conflict(app_id, shortcut_id, trigger)
        .map(|(other_app, other_id)| format!("{other_app} ({other_id})"))
}

fn saved_shortcut_row(
    state: &SettingsState,
    look: &KylverLook,
    app_id: &str,
    shortcut_id: &str,
    saved: &SavedAppShortcut,
) -> El {
    let recording = state
        .recording_app_shortcut
        .as_ref()
        .is_some_and(|(a, s)| a == app_id && s == shortcut_id);
    let conflict = if saved.enabled {
        trigger_conflict_label(state, app_id, shortcut_id, &saved.trigger)
    } else {
        None
    };
    let row_id = format!("app-shortcut-portal-{app_id}-{shortcut_id}");
    let title = if saved.description.trim().is_empty() {
        shortcut_id
    } else {
        &saved.description
    };
    let desc = format!("{app_id} \u{00b7} {shortcut_id}");
    let chord_label = if saved.trigger.trim().is_empty() {
        "Unbound"
    } else {
        saved.trigger.trim()
    };

    let app_for_cap = app_id.to_owned();
    let sc_for_cap = shortcut_id.to_owned();
    let capture = keybind_capture_keycap(
        look,
        KeycapSpec {
            key: format!("app-shortcut-capture-{app_id}-{shortcut_id}"),
            action_label: title,
            chord: chord_label,
            recording,
            conflicted: conflict.is_some(),
        },
        move |s, _| s.start_recording_app_shortcut(&app_for_cap, &sc_for_cap),
    );

    let app_for_toggle = app_id.to_owned();
    let sc_for_toggle = shortcut_id.to_owned();
    let next_enabled = !saved.enabled;
    let toggle_label = if saved.enabled { "Disable" } else { "Enable" };
    let toggle_btn = action_button(
        look,
        format!("app-shortcut-toggle-{app_id}-{shortcut_id}"),
        toggle_label,
        None,
        false,
        false,
        move |s, _| s.set_app_shortcut_enabled(&app_for_toggle, &sc_for_toggle, next_enabled),
    );

    let app_for_del = app_id.to_owned();
    let sc_for_del = shortcut_id.to_owned();
    let remove_btn = icon_button(
        look,
        format!("app-shortcut-remove-{app_id}-{shortcut_id}"),
        format!("Remove {title} for {app_id}"),
        IconName::Trash,
        false,
        move |s, _| s.revoke_saved_app_shortcut(&app_for_del, &sc_for_del),
    );

    let controls = row()
        .gap(8.0)
        .items_center()
        .child(badge_pill(look, "Portal", BadgeTone::Muted))
        .child(capture)
        .child(toggle_btn)
        .child(remove_btn);

    let row_el = option_row(
        look,
        RowSpec::new(&row_id, title, &desc).overridden(!saved.enabled),
        controls,
    );
    let Some(conflict_target) = conflict else {
        return row_el;
    };
    col()
        .key(format!("app-shortcut-wrap-{app_id}-{shortcut_id}"))
        .w_full()
        .min_w(0.0)
        .child(row_el)
        .child(
            row()
                .w_full()
                .px(18.0)
                .pb(12.0)
                .gap(8.0)
                .items_center()
                .child(badge_pill(look, "Conflicts with", BadgeTone::Danger))
                .child(
                    text(conflict_target)
                        .font(row_desc_font(look))
                        .color(look.kit.c.text_base),
                ),
        )
}

fn active_xx_hotkey_row(look: &KylverLook, hk: &AppHotkeySummary) -> El {
    let title = if hk.description.trim().is_empty() {
        hk.app_id.as_str()
    } else {
        hk.description.as_str()
    };
    let desc = if hk.app_id.trim().is_empty() {
        "Active session-only binding (xx-hotkey-v1)".to_owned()
    } else {
        format!("{} \u{00b7} Active session-only binding", hk.app_id)
    };
    let revoke_id = hk.id;
    let controls = row()
        .gap(8.0)
        .items_center()
        .child(badge_pill(look, "xx-hotkey", BadgeTone::Accent))
        .child(super::keycap_pill(look, &hk.trigger))
        .child(action_button(
            look,
            format!("app-shortcut-revoke-xx-{}", hk.id),
            "Revoke",
            Some(IconName::Close),
            false,
            true,
            move |s, _| s.revoke_active_app_hotkey(revoke_id),
        ));
    let xx_row_id = format!("app-shortcut-xx-{}", hk.id);
    option_row(look, RowSpec::new(&xx_row_id, title, &desc), controls)
}

pub(super) fn app_shortcuts_section(
    state: &SettingsState,
    look: &KylverLook,
    view_filter: &ViewFilter<'_>,
) -> Option<El> {
    if !view_filter.matches_static(APP_SHORTCUTS_META, has_app_shortcuts(state)) {
        return None;
    }
    let mut rows: Vec<Option<El>> = Vec::new();
    for (app_id, entry) in &state.app_shortcuts.apps {
        for (shortcut_id, saved) in &entry.shortcuts {
            rows.push(Some(saved_shortcut_row(
                state,
                look,
                app_id,
                shortcut_id,
                saved,
            )));
        }
    }
    for hk in &state.active_app_hotkeys {
        if hk.source == AppHotkeySource::XxHotkey {
            rows.push(Some(active_xx_hotkey_row(look, hk)));
        }
    }
    if rows.is_empty() {
        let empty = option_row(
            look,
            RowSpec::new(
                "app-shortcuts-empty",
                "No app shortcuts registered yet",
                "Global shortcuts approved via the desktop portal or registered over xx-hotkey-v1 appear here for rebinding and revocation.",
            ),
            badge_pill(look, "None active", BadgeTone::Muted),
        );
        rows.push(Some(empty));
    }
    group_card(look, rows).map(|card| card.clip_rounded(look.round(10.0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::state::SettingsPage;
    use std::sync::Arc;

    #[test]
    fn settings_app_shortcuts_conflict_rebind_toggle_and_revoke() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut cfg = kylver_tokens::AppShortcutsConfig::default();
        cfg.upsert_shortcut(
            "com.discordapp.Discord",
            "ptt",
            "Push to Talk".to_owned(),
            "CTRL+ALT+m".to_owned(),
            true,
        );
        cfg.upsert_shortcut(
            "com.obsproject.Studio",
            "rec",
            "Record".to_owned(),
            "ctrl+alt+m".to_owned(),
            true,
        );
        host.set_app_shortcuts_config(cfg);
        host.set_active_app_hotkeys(vec![AppHotkeySummary {
            id: 7,
            source: AppHotkeySource::XxHotkey,
            app_id: "com.discordapp.Phoenix".to_owned(),
            shortcut_id: "overlay".to_owned(),
            description: "Overlay Lock".to_owned(),
            trigger: "BTN_EXTRA".to_owned(),
            conflict: None,
        }]);

        let mut state = SettingsState::new(host.clone(), SettingsPage::Keybinds);
        assert_eq!(state.app_shortcuts.apps.len(), 2);
        assert_eq!(state.active_app_hotkeys.len(), 1);
        assert_eq!(
            trigger_conflict_label(&state, "com.discordapp.Discord", "ptt", "CTRL+ALT+m"),
            Some("com.obsproject.Studio (rec)".to_owned())
        );

        state.rebind_app_shortcut("com.discordapp.Discord", "ptt", "BTN_SIDE");
        assert_eq!(
            state
                .app_shortcuts
                .get("com.discordapp.Discord", "ptt")
                .map(|s| s.trigger.as_str()),
            Some("BTN_SIDE")
        );
        state.set_app_shortcut_enabled("com.discordapp.Discord", "ptt", false);
        assert_eq!(
            state
                .app_shortcuts
                .get("com.discordapp.Discord", "ptt")
                .map(|s| s.enabled),
            Some(false)
        );
        state.revoke_saved_app_shortcut("com.obsproject.Studio", "rec");
        assert!(
            !state
                .app_shortcuts
                .apps
                .contains_key("com.obsproject.Studio")
        );

        state.revoke_active_app_hotkey(7);
        assert!(state.active_app_hotkeys.is_empty());
    }

    #[test]
    fn app_shortcut_recorder_revoke_all_modifier_rules_and_active_visibility() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut cfg = kylver_tokens::AppShortcutsConfig::default();
        cfg.upsert_shortcut(
            "com.example.App",
            "ptt",
            "Push to Talk".to_owned(),
            "CTRL+m".to_owned(),
            true,
        );
        host.set_app_shortcuts_config(cfg);
        host.set_active_app_hotkeys(vec![
            AppHotkeySummary {
                id: 11,
                source: AppHotkeySource::Portal,
                app_id: "com.example.App".to_owned(),
                shortcut_id: "ptt".to_owned(),
                description: "Push to Talk".to_owned(),
                trigger: "CTRL+m".to_owned(),
                conflict: None,
            },
            AppHotkeySummary {
                id: 12,
                source: AppHotkeySource::Portal,
                app_id: "com.example.App".to_owned(),
                shortcut_id: "ptt".to_owned(),
                description: "Push to Talk".to_owned(),
                trigger: "CTRL+m".to_owned(),
                conflict: None,
            },
        ]);
        let mut state = SettingsState::new(host.clone(), SettingsPage::Keybinds);

        state.start_recording_app_shortcut("com.example.App", "ptt");
        assert!(state.recording_app_shortcut.is_some());
        state.start_recording_keybind("focus-left");
        assert!(state.recording_app_shortcut.is_none());

        state.start_recording_app_shortcut("com.example.App", "ptt");
        assert!(state.recording_app_shortcut.is_some());
        state.start_recording_keybind_search();
        assert!(state.recording_app_shortcut.is_none());

        let mut tx = rune::Tx::default();
        state.start_recording_app_shortcut("com.example.App", "ptt");
        for key in [rune::Key::Enter, rune::Key::Tab, rune::Key::Backspace] {
            state.clear_status_banner();
            let ev = rune::KeyEvent::from(key);
            assert!(state.handle_key(&ev, &mut tx));
            assert!(state.recording_app_shortcut.is_some());
            assert!(
                state
                    .status_banner
                    .as_deref()
                    .is_some_and(|msg| msg.contains("requires Ctrl, Alt, or Super"))
            );
            assert_eq!(
                state
                    .app_shortcuts
                    .get("com.example.App", "ptt")
                    .map(|s| s.trigger.as_str()),
                Some("CTRL+m")
            );
        }

        state.revoke_saved_app_shortcut("com.example.App", "ptt");
        assert!(state.app_shortcuts.apps.is_empty());
        assert!(state.active_app_hotkeys.is_empty());

        state.active_app_hotkeys = vec![AppHotkeySummary {
            id: 98,
            source: AppHotkeySource::Portal,
            app_id: "com.example.Orphan".to_owned(),
            shortcut_id: "orphan".to_owned(),
            description: "Orphan".to_owned(),
            trigger: "CTRL+p".to_owned(),
            conflict: None,
        }];
        assert!(!has_app_shortcuts(&state));

        host.set_active_app_hotkeys(vec![AppHotkeySummary {
            id: 99,
            source: AppHotkeySource::XxHotkey,
            app_id: "com.example.Live".to_owned(),
            shortcut_id: "live".to_owned(),
            description: "Live".to_owned(),
            trigger: "BTN_EXTRA".to_owned(),
            conflict: None,
        }]);
        state.active_app_hotkeys = host.active_app_hotkeys();
        assert!(has_app_shortcuts(&state));
    }

    #[test]
    fn navigate_to_clears_recording_app_shortcut_and_stops_key_hijack() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut cfg = kylver_tokens::AppShortcutsConfig::default();
        cfg.upsert_shortcut(
            "com.example.App",
            "ptt",
            "Push to Talk".to_owned(),
            "CTRL+m".to_owned(),
            true,
        );
        host.set_app_shortcuts_config(cfg);
        let mut state = SettingsState::new(host, SettingsPage::Keybinds);

        state.start_recording_app_shortcut("com.example.App", "ptt");
        assert!(state.recording_app_shortcut.is_some());

        state.navigate_to(SettingsPage::Appearance);
        assert!(state.recording_app_shortcut.is_none());

        let mut tx = rune::Tx::default();
        for ev in [
            rune::KeyEvent::from(rune::Key::Enter),
            rune::KeyEvent {
                key: rune::Key::Text("z".to_owned()),
                mods: rune::Mods {
                    ctrl: true,
                    shift: true,
                    ..rune::Mods::default()
                },
            },
        ] {
            state.clear_status_banner();
            assert!(!state.handle_key(&ev, &mut tx));
            assert!(state.status_banner.is_none());
            assert_eq!(
                state
                    .app_shortcuts
                    .get("com.example.App", "ptt")
                    .map(|s| s.trigger.as_str()),
                Some("CTRL+m")
            );
        }
    }
}
