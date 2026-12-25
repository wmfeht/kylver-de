// SPDX-License-Identifier: MIT

use kylver_core::{Action, CloseOverviewMode, KeyChord, KeyModifiers, OverviewItemId};
use kylver_luau::{KeybindOverrides, WorkflowRegistry};
use kylver_ssd::{OverviewTargetShortcuts, target_strip_action_label};

use super::*;

const MOD: KeyModifiers = KeyModifiers {
    ctrl: false,
    mod_key: true,
    shift: false,
};

fn chord(key: &str) -> KeyChord {
    KeyChord::new(MOD, key)
}

fn rebound_overview_overrides() -> KeybindOverrides {
    let mut overrides = KeybindOverrides::default();
    overrides.bindings.extend([
        ("workspace_up".to_owned(), "Mod+F1".to_owned()),
        ("workspace_down".to_owned(), "Mod+F2".to_owned()),
        ("overview_toggle".to_owned(), "Mod+U".to_owned()),
        ("window_stash_toggle".to_owned(), "Mod+I".to_owned()),
        ("window_close".to_owned(), "Ctrl+X".to_owned()),
    ]);
    overrides
}

fn rebound_overview_scene() -> (Display<KylverState>, KylverState, WindowId) {
    let (display, mut state) = test_state("kylver-overview-rebound-454", Size::new(1280, 720));
    state
        .workflow_registry
        .set_overrides(rebound_overview_overrides());
    state.dispatch(Action::SwitchWorkspace(2));
    let _ws2_win = add_window(&mut state, "org.example.notes", "Notes");
    state.dispatch(Action::SwitchWorkspace(1));
    let ws1_win = add_window(&mut state, "org.mozilla.firefox", "Firefox");
    state.dispatch(Action::SyncAppCatalog(vec![kylver_core::AppCatalogEntry {
        desktop_id: "org.gimp.GIMP".to_owned(),
        name: "GIMP".to_owned(),
        app_id: "gimp".to_owned(),
        exec_basename: "gimp".to_owned(),
        ..kylver_core::AppCatalogEntry::default()
    }]));
    (display, state, ws1_win)
}

fn assert_chord_action(state: &KylverState, key: &str, expected: Action) {
    let outcome = state.overview_chord_outcome(&chord(key));
    assert!(
        matches!(
            outcome,
            OverviewKeyOutcome::Actions(ref a) if a == std::slice::from_ref(&expected)
        ),
        "expected {expected:?} for Mod+{key}"
    );
}

fn assert_chords_swallowed(state: &KylverState, keys: &[&str]) {
    for &key in keys {
        let outcome = state.overview_chord_outcome(&chord(key));
        assert!(
            matches!(outcome, OverviewKeyOutcome::Swallow),
            "expected Swallow for Mod+{key}"
        );
    }
}

fn assert_strip_label(state: &KylverState, win: WindowId, expected: &str) {
    let spec = crate::backend::scene::window_target_strip_spec(state, win, 720);
    assert_eq!(target_strip_action_label(&spec), expected);
}

fn assert_rebound_stash_cycle(state: &mut KylverState, win: WindowId) {
    let mod_i = chord("i");
    assert_strip_label(state, win, "Mod+I Stash · Ctrl+X Close");
    assert!(state.trigger_key_chord(&mod_i));
    assert!(state.core.is_window_stashed(win));
    assert_strip_label(state, win, "Enter / Mod+I Restore · Ctrl+X Close");
    // When stashed below the viewport, the first rebound press reveals instead of unstashing.
    assert!(state.trigger_key_chord(&mod_i));
    assert_eq!(
        state.core.overview().reveal_action,
        Some(kylver_core::OverviewTargetAction::Stash)
    );
    snap_overview(state);
    assert!(state.trigger_key_chord(&mod_i));
    assert!(!state.core.is_window_stashed(win));
}

fn assert_toggle_roundtrip(state: &mut KylverState, win: WindowId) {
    let mod_u = chord("u");
    assert_eq!(
        (
            state.trigger_key_chord(&chord("o")),
            state.trigger_key_chord(&chord("s")),
            state.trigger_key_chord(&mod_u),
        ),
        (false, false, true)
    );
    assert_eq!(
        (
            state.core.is_overview_active(),
            state.core.overview().selected
        ),
        (true, Some(win))
    );
    assert_chords_swallowed(state, &["o", "s", "w"]);
    assert_chord_action(
        state,
        "u",
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    assert_chord_action(state, "i", Action::ToggleStashSelectedInOverview);
    assert_rebound_stash_cycle(state, win);
    assert!(state.trigger_key_chord(&mod_u));
    assert!(!state.core.is_overview_active());
}

fn assert_filtered_view_roundtrip(state: &mut KylverState, ws1_win: WindowId) {
    let (mod_u, mod_i) = (chord("u"), chord("i"));
    assert!(state.trigger_key_chord(&mod_u));
    state.dispatch(Action::OverviewSetFilter("firefox".to_owned()));
    snap_overview(state);
    assert_chords_swallowed(state, &["o", "s"]);
    assert_eq!(
        (
            state.trigger_key_chord(&mod_i),
            state.core.is_window_stashed(ws1_win),
        ),
        (true, true)
    );
    snap_overview(state);
    assert_eq!(
        (
            state.trigger_key_chord(&mod_i),
            state.core.is_window_stashed(ws1_win),
            state.trigger_key_chord(&mod_u),
            state.core.is_overview_active(),
        ),
        (true, false, true, false)
    );
}

fn assert_launch_card_roundtrip(state: &mut KylverState, ws1_win: WindowId) {
    let (mod_u, mod_i) = (chord("u"), chord("i"));
    let gimp = Some(OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()));
    assert!(state.trigger_key_chord(&mod_u));
    state.dispatch(Action::OverviewSetFilter("gimp".to_owned()));
    assert_eq!(state.core.overview().selected_item, gimp);
    assert_chords_swallowed(state, &["o", "s"]);
    assert_eq!(
        (
            state.trigger_key_chord(&mod_i),
            state.core.is_window_stashed(ws1_win),
            state.core.is_overview_active(),
            state.core.overview().selected_item.clone(),
        ),
        (true, false, true, gimp)
    );
    assert_eq!(
        (
            state.trigger_key_chord(&mod_u),
            state.core.is_overview_active(),
        ),
        (true, false)
    );
}

#[test]
fn rebound_overview_and_stash_honor_workflow_in_grid_filtered_and_launch_views() {
    let (_d, mut state, ws1_win) = rebound_overview_scene();
    assert_eq!(
        state.overview_target_shortcuts(),
        OverviewTargetShortcuts {
            stash: Some("Mod+I".to_owned()),
            close: Some("Ctrl+X".to_owned()),
        }
    );
    assert_toggle_roundtrip(&mut state, ws1_win);
    assert_filtered_view_roundtrip(&mut state, ws1_win);
    assert_launch_card_roundtrip(&mut state, ws1_win);
}

fn tap_key(state: &mut KylverState, evdev: u32, t: u32) {
    state.handle_key_event(Keycode::new(evdev + 8), KeyState::Pressed, t);
    state.handle_key_event(Keycode::new(evdev + 8), KeyState::Released, t + 1);
}

#[test]
fn held_rebound_overview_and_stash_keys_do_not_fall_through_to_section_jump() {
    const EV_LEFTMETA: u32 = 125;
    const EV_U: u32 = 22;
    const EV_I: u32 = 23;

    let (_d, mut state, ws1_win) = rebound_overview_scene();
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSelectWindow(ws1_win));

    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 10);
    tap_key(&mut state, EV_U, 11);
    assert!(!state.core.is_overview_active());

    state.handle_key_event(Keycode::new(EV_U + 8), KeyState::Pressed, 20);
    state.handle_key_event(Keycode::new(EV_U + 8), KeyState::Pressed, 30);
    assert_eq!(
        (
            state.core.is_overview_active(),
            state.core.overview().selected
        ),
        (true, Some(ws1_win))
    );
    state.handle_key_event(Keycode::new(EV_U + 8), KeyState::Released, 35);

    state.handle_key_event(Keycode::new(EV_I + 8), KeyState::Pressed, 40);
    state.handle_key_event(Keycode::new(EV_I + 8), KeyState::Pressed, 50);
    assert_eq!(
        (
            state.core.is_window_stashed(ws1_win),
            state.core.overview().selected
        ),
        (true, Some(ws1_win))
    );
    state.handle_key_event(Keycode::new(EV_I + 8), KeyState::Released, 55);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 56);
}

#[test]
fn overview_target_shortcuts_omit_printable_overrides_and_resolve_custom_workflow() {
    let (_d, mut state, ws1_win) = rebound_overview_scene();
    let mut printable = KeybindOverrides::default();
    printable
        .bindings
        .insert("window_stash_toggle".to_owned(), "x".to_owned());
    state.workflow_registry.set_overrides(printable);
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSelectWindow(ws1_win));
    assert_eq!(
        state.overview_target_shortcuts(),
        OverviewTargetShortcuts {
            stash: None,
            close: Some("Mod+W".to_owned()),
        }
    );
    assert_strip_label(&state, ws1_win, "Mod+W Close");

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let plugin_dir = tmp.path().join("custom_wf");
    std::fs::create_dir_all(&plugin_dir).expect("mkdir");
    std::fs::write(
        plugin_dir.join("manifest.toml"),
        "id = \"test.custom_ov\"\nname = \"Custom\"\nkind = \"workflow\"\nentry = \"init.luau\"\ncapabilities = [\"window.manage\"]\n",
    )
    .expect("manifest");
    std::fs::write(
        plugin_dir.join("init.luau"),
        "local M = {}\nfunction M.setup(k)\n  k.bind(\"Mod+Y\", function() return { k.action.stash_focused() } end)\n  k.bind(\"Mod+O\", function() return {} end)\n  k.bind(\"Mod+S\", function() return {} end)\n  k.bind(\"Mod+P\", function() return { k.action.toggle_overview() } end)\nend\nreturn M\n",
    )
    .expect("script");
    let bundled = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
    state.workflow_registry = WorkflowRegistry::discover(vec![bundled, tmp.path().to_path_buf()]);
    assert_eq!(
        state.overview_target_shortcuts(),
        OverviewTargetShortcuts {
            stash: Some("Mod+Y".to_owned()),
            close: Some("Mod+W".to_owned()),
        }
    );
    assert_chord_action(
        &state,
        "p",
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    assert_chord_action(&state, "y", Action::ToggleStashSelectedInOverview);
    assert_chords_swallowed(&state, &["o", "s"]);
}

fn assert_shortcut_cache_refresh(
    state: &mut KylverState,
    expected: &OverviewTargetShortcuts,
    expected_count: usize,
) {
    assert_eq!(state.cached_overview_target_shortcuts(), None);
    let refreshed = state.refresh_overview_target_shortcuts().clone();
    assert_eq!(
        (&refreshed, state.overview_shortcut_resolve_count),
        (expected, expected_count)
    );
    let cached_again = state.refresh_overview_target_shortcuts().clone();
    assert_eq!(
        (
            state.cached_overview_target_shortcuts(),
            &cached_again,
            state.overview_shortcut_resolve_count,
        ),
        (Some(expected), expected, expected_count)
    );
}

#[test]
fn overview_target_shortcuts_cache_tracks_workflow_revision_and_overview_state() {
    let (_d, mut state, _ws1_win) = rebound_overview_scene();
    let rev0 = state.workflow_registry.revision();
    let expected_rebound = OverviewTargetShortcuts {
        stash: Some("Mod+I".to_owned()),
        close: Some("Ctrl+X".to_owned()),
    };
    let expected_default = OverviewTargetShortcuts {
        stash: Some("Mod+S".to_owned()),
        close: Some("Mod+W".to_owned()),
    };

    assert_shortcut_cache_refresh(&mut state, &expected_rebound, 1);

    state.dispatch(Action::OpenOverview);
    assert_shortcut_cache_refresh(&mut state, &expected_rebound, 2);

    state
        .workflow_registry
        .set_overrides(KeybindOverrides::default());
    let rev1 = state.workflow_registry.revision();
    assert!(rev1 > rev0);
    assert_shortcut_cache_refresh(&mut state, &expected_default, 3);

    state.workflow_registry.rescan_and_reload();
    let rev2 = state.workflow_registry.revision();
    assert!(rev2 > rev1);
    assert_shortcut_cache_refresh(&mut state, &expected_default, 4);

    let bundled = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
    state.workflow_registry =
        WorkflowRegistry::discover_with_overrides(vec![bundled], rebound_overview_overrides());
    assert!(state.workflow_registry.revision() > rev2);
    assert_shortcut_cache_refresh(&mut state, &expected_rebound, 5);
}
