// SPDX-License-Identifier: MIT

use super::*;

const PLAIN: KeyModifiers = KeyModifiers {
    ctrl: false,
    mod_key: false,
    shift: false,
};
const CTRL: KeyModifiers = KeyModifiers {
    ctrl: true,
    ..PLAIN
};
const MOD: KeyModifiers = KeyModifiers {
    mod_key: true,
    ..PLAIN
};
const SHIFT: KeyModifiers = KeyModifiers {
    shift: true,
    ..PLAIN
};

fn keymap_scene() -> (Display<KylverState>, KylverState, WindowId, WindowId) {
    let (display, mut state) = test_state("kylver-overview-keymap-unit", Size::new(1280, 720));
    let w1 = add_window(&mut state, "org.mozilla.firefox", "Firefox");
    let w2 = add_window(&mut state, "code-oss", "Code");
    state.dispatch(Action::OpenOverview);
    assert_eq!(state.core.overview().selected, Some(w2));
    (display, state, w1, w2)
}

fn assert_actions(state: &KylverState, cases: &[(&str, KeyModifiers, Action)]) {
    for &(key, modifiers, ref expected) in cases {
        let OverviewKeyOutcome::Actions(actions) = state.overview_key_outcome(key, modifiers, None)
        else {
            panic!("expected {expected:?} for {modifiers:?} + {key}");
        };
        assert_eq!(
            actions,
            std::slice::from_ref(expected),
            "{modifiers:?} + {key}"
        );
    }
}

fn assert_swallowed(state: &KylverState, cases: &[(&str, KeyModifiers)]) {
    for &(key, modifiers) in cases {
        assert!(
            matches!(
                state.overview_key_outcome(key, modifiers, None),
                OverviewKeyOutcome::Swallow
            ),
            "{modifiers:?} + {key}"
        );
    }
}

fn assert_appends(state: &KylverState, key: &str, typed: char) {
    let OverviewKeyOutcome::Actions(actions) = state.overview_key_outcome(key, PLAIN, Some(typed))
    else {
        panic!("expected filter input from {key}");
    };
    assert_eq!(
        actions,
        [Action::OverviewFilterAppend(typed.to_string())],
        "{key}"
    );
}

fn chord_outcome(state: &KylverState, modifiers: KeyModifiers, key: &str) -> OverviewKeyOutcome {
    state.overview_chord_outcome(&kylver_core::KeyChord::new(modifiers, key))
}

#[test]
fn overview_delete_closes_only_outside_filter_and_mod_w_closes_in_both() {
    let (_display, mut state, _, selected) = keymap_scene();
    for (key, modifiers) in [
        ("w", MOD),
        ("q", MOD),
        ("Delete", PLAIN),
        ("KP_Delete", PLAIN),
    ] {
        assert!(
            matches!(chord_outcome(&state, modifiers, key), OverviewKeyOutcome::CloseWindow(id) if id == selected),
            "{key}"
        );
    }
    state.dispatch(Action::OverviewSetFilter("code".to_owned()));
    assert_eq!(state.core.overview().selected, Some(selected));
    assert_swallowed(&state, &[("Delete", PLAIN), ("KP_Delete", PLAIN)]);
    assert!(
        matches!(chord_outcome(&state, MOD, "w"), OverviewKeyOutcome::CloseWindow(id) if id == selected)
    );
}

#[test]
fn overview_scroll_tabs_never_close_the_selection_and_close_can_be_rebound() {
    let (_display, mut state, _, _) = keymap_scene();
    // Apply an in-memory layout map without persisting it in the shared test config.
    state.dispatch(Action::SetWorkspaceLayouts(
        [(1, "kylver.scroll".into())].into(),
    ));
    assert!(matches!(
        chord_outcome(&state, MOD, "g"),
        OverviewKeyOutcome::Swallow
    ));
    for key in ["w", "q"] {
        assert!(matches!(
            chord_outcome(&state, MOD, key),
            OverviewKeyOutcome::CloseWindow(_)
        ));
    }

    let mut overrides = kylver_luau::KeybindOverrides::default();
    overrides
        .bindings
        .insert("window_close".into(), "Ctrl+X".into());
    state.workflow_registry.set_overrides(overrides);
    for key in ["w", "q"] {
        assert!(matches!(
            chord_outcome(&state, MOD, key),
            OverviewKeyOutcome::Swallow
        ));
    }
    assert!(matches!(
        chord_outcome(&state, CTRL, "x"),
        OverviewKeyOutcome::CloseWindow(_)
    ));
}

#[test]
fn overview_accepts_function_key_close_but_keeps_printable_keys_for_search() {
    let (_display, mut state, _, _) = keymap_scene();
    for key in ["F2", "x"] {
        let mut overrides = kylver_luau::KeybindOverrides::default();
        overrides.bindings.insert("window_close".into(), key.into());
        state.workflow_registry.set_overrides(overrides);
        let result = chord_outcome(&state, PLAIN, key);
        if key == "F2" {
            assert!(matches!(result, OverviewKeyOutcome::CloseWindow(_)));
        } else {
            assert!(matches!(result, OverviewKeyOutcome::Actions(actions)
                if actions == [Action::OverviewFilterAppend("x".into())]));
        }
    }
}

#[test]
fn overview_printable_keypad_and_editing_chords_control_the_filter() {
    let (_display, state, _, _) = keymap_scene();
    assert_appends(&state, "KP_Decimal", '.');
    assert_appends(&state, "KP_Delete", '.');
    assert_appends(&state, "w", 'w');
    assert!(matches!(
        state.overview_key_outcome("space", PLAIN, Some(' ')),
        OverviewKeyOutcome::Swallow
    ));
    assert_actions(
        &state,
        &[
            ("w", CTRL, Action::OverviewFilterPopWord),
            ("BackSpace", CTRL, Action::OverviewFilterPopWord),
            ("BackSpace", PLAIN, Action::OverviewFilterPop),
            ("u", CTRL, Action::OverviewFilterClear),
        ],
    );
}

#[test]
fn overview_navigation_moves_between_cards_sections_and_workspaces() {
    use Action::{
        OverviewJumpSection, OverviewMoveSelection, OverviewSelectDelta, OverviewSelectItem,
    };
    let (_display, state, first, last) = keymap_scene();
    for (arrow, key, direction) in [
        ("Left", "h", OverviewDirection::Left),
        ("Right", "l", OverviewDirection::Right),
        ("Up", "k", OverviewDirection::Up),
        ("Down", "j", OverviewDirection::Down),
    ] {
        assert_actions(
            &state,
            &[
                (arrow, PLAIN, OverviewMoveSelection(direction)),
                (key, CTRL, OverviewMoveSelection(direction)),
            ],
        );
    }
    assert_actions(
        &state,
        &[
            ("p", CTRL, OverviewSelectDelta(-1)),
            ("n", CTRL, OverviewSelectDelta(1)),
            ("Tab", PLAIN, OverviewSelectDelta(1)),
            ("Tab", SHIFT, OverviewSelectDelta(-1)),
            ("ISO_Left_Tab", PLAIN, OverviewSelectDelta(-1)),
            ("Page_Up", PLAIN, OverviewJumpSection(-1)),
            ("Page_Down", PLAIN, OverviewJumpSection(1)),
            ("Page_Up", MOD, OverviewJumpSection(-1)),
            ("Prior", MOD, OverviewJumpSection(-1)),
            ("u", MOD, OverviewJumpSection(-1)),
            ("Page_Down", MOD, OverviewJumpSection(1)),
            ("Next", MOD, OverviewJumpSection(1)),
            ("i", MOD, OverviewJumpSection(1)),
            (
                "Home",
                PLAIN,
                OverviewSelectItem(OverviewItemId::Window(first)),
            ),
            (
                "End",
                PLAIN,
                OverviewSelectItem(OverviewItemId::Window(last)),
            ),
            ("3", MOD, Action::SwitchWorkspace(3)),
            ("0", MOD, Action::SwitchWorkspace(10)),
            ("2", CTRL, Action::OverviewSelectIndex(1)),
            ("0", CTRL, Action::OverviewSelectIndex(9)),
        ],
    );
}

fn assert_confirm_keys(state: &KylverState) {
    assert_actions(
        state,
        &[
            (
                "Return",
                PLAIN,
                Action::CloseOverview {
                    mode: CloseOverviewMode::Confirm,
                },
            ),
            (
                "Return",
                SHIFT,
                Action::CloseOverview {
                    mode: CloseOverviewMode::PullToCurrent,
                },
            ),
        ],
    );
}

fn select_gimp_ghost(state: &mut KylverState) {
    state.dispatch(Action::SyncAppCatalog(vec![kylver_core::AppCatalogEntry {
        desktop_id: "org.gimp.GIMP".to_owned(),
        name: "GIMP".to_owned(),
        exec_basename: "gimp".to_owned(),
        ..kylver_core::AppCatalogEntry::default()
    }]));
    state.dispatch(Action::OverviewSetFilter("gimp".to_owned()));
    assert_eq!(
        state.core.overview().selected_item,
        Some(OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()))
    );
    assert_eq!(state.core.overview().selected, None);
}

fn filter_out_selected_ghost(state: &mut KylverState) {
    select_gimp_ghost(state);
    state.dispatch(Action::OverviewSetFilter("zzznomatch".to_owned()));
    let overview = state.core.overview();
    assert!(overview.items.is_empty());
    assert_eq!(overview.selected, None);
    assert_eq!(overview.selected_item, None);
}

#[test]
fn overview_commands_confirm_windows_and_ghosts_but_cannot_close_ghosts() {
    let (_display, mut state, _, _) = keymap_scene();
    assert_confirm_keys(&state);
    assert_actions(
        &state,
        &[
            (
                "o",
                MOD,
                Action::CloseOverview {
                    mode: CloseOverviewMode::Cancel,
                },
            ),
            ("s", MOD, Action::ToggleStashSelectedInOverview),
            (
                "KP_Enter",
                SHIFT,
                Action::CloseOverview {
                    mode: CloseOverviewMode::PullToCurrent,
                },
            ),
        ],
    );
    // Ghost app items: Return/Shift+Return/Home/End operate on `filtered_items` /
    // `selected_item` even when `selected` (window-only) is None, while Mod+W/Delete swallow.
    select_gimp_ghost(&mut state);
    assert_confirm_keys(&state);
    for key in ["Home", "End"] {
        let ghost = OverviewItemId::GhostApp("org.gimp.GIMP".to_owned());
        assert_actions(&state, &[(key, PLAIN, Action::OverviewSelectItem(ghost))]);
    }
    assert_swallowed(&state, &[("w", MOD), ("Delete", PLAIN)]);
}

#[test]
fn empty_search_allows_editing_but_swallows_selection_and_close_commands() {
    let (_display, mut state, _, _) = keymap_scene();
    // Non-empty filter with 0 matches: Space appends ' ', Escape clears filter first.
    filter_out_selected_ghost(&mut state);
    assert_appends(&state, "space", ' ');
    assert_actions(&state, &[("Escape", PLAIN, Action::OverviewFilterClear)]);
    assert_swallowed(
        &state,
        &[
            ("Return", PLAIN),
            ("KP_Enter", PLAIN),
            ("End", PLAIN),
            ("w", MOD),
            ("Delete", PLAIN),
        ],
    );
}

#[test]
fn cancel_empty_search_restores_focus_and_stash_blocks_workspace_switch() {
    let (_display, mut state, _, w2) = keymap_scene();
    filter_out_selected_ghost(&mut state);
    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
    assert_eq!(state.core.focused_window(), Some(w2));
    state.dispatch(Action::StashFocused);
    assert!(state.core.is_window_stashed(w2));
    assert_eq!(
        state.core.window(w2).expect("w2").stash_suspend_state,
        StashSuspendState::WaylandSuspended
    );
    assert!(state.core.window(w2).expect("w2").configured_suspended);

    // `focus_window` must reject stashed windows without switching workspaces!
    state.dispatch(Action::SwitchWorkspace(2));
    assert_eq!(state.core.active_workspace(), 2);
    assert!(
        !state.focus_window(w2),
        "focus_window must return false for a stashed window"
    );
    assert_eq!(
        state.core.active_workspace(),
        2,
        "focus_window on a stashed window must not spuriously switch workspaces"
    );
    state.dispatch(Action::SwitchWorkspace(1));

    state.dispatch(Action::UnstashWindow {
        id: w2,
        target_workspace: 1,
    });
    assert!(!state.core.is_window_stashed(w2));
    assert_eq!(
        state.core.window(w2).expect("w2").stash_suspend_state,
        StashSuspendState::Active
    );
    assert!(!state.core.window(w2).expect("w2").configured_suspended);
}

#[test]
fn numlock_on_keypad_keys_type_into_overview_filter_instead_of_closing() {
    const EV_NUMLOCK: u32 = 69;
    const EV_KP1: u32 = 79;
    const EV_KPDOT: u32 = 83;

    let (_display, mut state) = test_state("kylver-overview-numlock-test", Size::new(1280, 720));
    let w1 = add_window(&mut state, "app.v1", "Release 1.0");
    state.dispatch(Action::OpenOverview);

    // Turn NumLock ON via XKB keycode, then press KP_1 and KP_Dot (<KPDL>).
    for (idx, ev) in [EV_NUMLOCK, EV_KP1, EV_KPDOT].into_iter().enumerate() {
        let t = 10 + idx as u32 * 10;
        state.handle_key_event(Keycode::new(ev + 8), KeyState::Pressed, t);
        state.handle_key_event(Keycode::new(ev + 8), KeyState::Released, t + 1);
    }
    assert!(state.core.is_overview_active());
    assert_eq!(
        state.core.overview().filter_query,
        "1.",
        "NumLock-ON keypad 1 and decimal must append '1.' to overview filter"
    );
    assert_eq!(state.core.overview().items, vec![w1]);
}
