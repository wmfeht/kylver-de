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

fn press_xkb(state: &mut KylverState, evdev: u32, t: u32) {
    state.handle_key_event(Keycode::new(evdev + 8), KeyState::Pressed, t);
    state.handle_key_event(Keycode::new(evdev + 8), KeyState::Released, t + 1);
}

fn press_xkb_mod(state: &mut KylverState, modifier: u32, evdev: u32, t: u32) {
    state.handle_key_event(Keycode::new(modifier + 8), KeyState::Pressed, t);
    press_xkb(state, evdev, t + 1);
    state.handle_key_event(Keycode::new(modifier + 8), KeyState::Released, t + 3);
}

fn lock_scene(filter: &str, rebound: Option<&str>) -> (Display<KylverState>, KylverState) {
    let (display, mut state) = test_state("kylver-overview-lock-unit", Size::new(1280, 720));
    add_window(&mut state, "org.example.docs", "Design Doc");
    add_window(&mut state, "code-oss", "Code");
    if let Some(binding) = rebound {
        let mut overrides = kylver_luau::KeybindOverrides::default();
        overrides
            .bindings
            .insert("session_lock".into(), binding.into());
        state.workflow_registry.set_overrides(overrides);
    }
    state.dispatch(Action::OpenOverview);
    if !filter.is_empty() {
        state.dispatch(Action::OverviewSetFilter(filter.to_owned()));
    }
    assert!(state.core.is_overview_active());
    (display, state)
}

#[test]
fn overview_lock_shortcuts_route_once_in_grid_filtered_and_empty_views() {
    const EV_ESC: u32 = 1;
    const EV_F12: u32 = 88;
    const EV_LEFTMETA: u32 = 125;
    const EV_SCREENLOCK: u32 = 152;

    let views = [("", 2_usize), ("doc", 1_usize), ("zzznomatch", 0_usize)];
    for (filter, expected_items) in views {
        let (_d, state) = lock_scene(filter, None);
        assert_eq!(state.core.overview().items.len(), expected_items);
        for (mods, key) in [(MOD, "Escape"), (PLAIN, "XF86ScreenSaver")] {
            assert!(
                matches!(
                    chord_outcome(&state, mods, key),
                    OverviewKeyOutcome::Actions(ref actions) if actions == &[Action::LockSession]
                ),
                "filter={filter:?} chord={mods:?}+{key}"
            );
        }

        let (_d, mut default_state) = lock_scene(filter, None);
        press_xkb_mod(&mut default_state, EV_LEFTMETA, EV_ESC, 10);
        assert_eq!(
            default_state.core.session_lock_phase(),
            kylver_core::SessionLockPhase::Locking
        );
        assert!(!default_state.core.is_overview_active());
        assert!(default_state.active_key_repeat.is_none());

        let (_d, mut hw_state) = lock_scene(filter, None);
        press_xkb(&mut hw_state, EV_SCREENLOCK, 20);
        assert_eq!(
            hw_state.core.session_lock_phase(),
            kylver_core::SessionLockPhase::Locking
        );
        assert!(!hw_state.core.is_overview_active());
        assert!(hw_state.active_key_repeat.is_none());

        let (_d, mut rebound_state) = lock_scene(filter, Some("F12"));
        assert!(matches!(
            chord_outcome(&rebound_state, PLAIN, "F12"),
            OverviewKeyOutcome::Actions(ref actions) if actions == &[Action::LockSession]
        ));
        let expected_old_escape = if filter.is_empty() {
            Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            }
        } else {
            Action::OverviewFilterClear
        };
        assert!(matches!(
            chord_outcome(&rebound_state, MOD, "Escape"),
            OverviewKeyOutcome::Actions(ref actions) if actions == &[expected_old_escape]
        ));
        press_xkb(&mut rebound_state, EV_F12, 30);
        assert_eq!(
            rebound_state.core.session_lock_phase(),
            kylver_core::SessionLockPhase::Locking
        );
        assert!(!rebound_state.core.is_overview_active());
        assert!(rebound_state.active_key_repeat.is_none());

        let mut core_state = kylver_core::CompositorState::new(Size::new(1280, 720));
        let fx = kylver_core::reduce(&mut core_state, Action::LockSession);
        assert_eq!(
            fx.iter()
                .filter(|effect| matches!(effect, kylver_core::Effect::LockSession))
                .count(),
            1
        );
        assert!(kylver_core::reduce(&mut core_state, Action::LockSession).is_empty());
    }
}

#[test]
fn overview_rebound_lock_overrides_local_keys_but_keeps_printable_search_and_plain_escape() {
    let (_d, mut state) = lock_scene("doc", Some("Mod+O"));
    assert!(matches!(
        chord_outcome(&state, MOD, "o"),
        OverviewKeyOutcome::Actions(ref actions) if actions == &[Action::LockSession]
    ));
    assert!(matches!(
        chord_outcome(&state, PLAIN, "Escape"),
        OverviewKeyOutcome::Actions(ref actions) if actions == &[Action::OverviewFilterClear]
    ));
    assert!(state.trigger_key_chord(&kylver_core::KeyChord::new(PLAIN, "Escape")));
    assert!(state.core.is_overview_active());
    assert!(state.core.overview().filter_query.is_empty());
    assert!(!state.core.is_locked());

    assert!(state.trigger_key_chord(&kylver_core::KeyChord::new(PLAIN, "Escape")));
    assert!(!state.core.is_overview_active());
    assert!(!state.core.is_locked());

    let (_d, printable_state) = lock_scene("", Some("x"));
    assert!(matches!(
        chord_outcome(&printable_state, PLAIN, "x"),
        OverviewKeyOutcome::Actions(ref actions) if actions == &[Action::OverviewFilterAppend("x".into())]
    ));
}

fn system_control_cases() -> Vec<(KeyModifiers, &'static str, Action)> {
    use kylver_core::{
        AudioAction as A, BrightnessAction::Step, BrightnessTarget as T, MediaAction as M,
    };
    let disp = |delta_pct| {
        Action::Brightness(Step {
            target: T::Display,
            delta_pct,
        })
    };
    let kbd = |delta_pct| {
        Action::Brightness(Step {
            target: T::Keyboard,
            delta_pct,
        })
    };
    let shot = Action::OpenCaptureOverlay {
        mode: Some("screenshot".into()),
    };
    vec![
        (
            PLAIN,
            "XF86AudioRaiseVolume",
            Action::Audio(A::VolumeStep { delta_pct: 5 }),
        ),
        (
            PLAIN,
            "XF86AudioLowerVolume",
            Action::Audio(A::VolumeStep { delta_pct: -5 }),
        ),
        (PLAIN, "XF86AudioMute", Action::Audio(A::ToggleMute)),
        (PLAIN, "XF86AudioMicMute", Action::Audio(A::ToggleMicMute)),
        (PLAIN, "XF86AudioPlay", Action::Media(M::PlayPause)),
        (PLAIN, "XF86AudioPause", Action::Media(M::Pause)),
        (PLAIN, "XF86AudioNext", Action::Media(M::Next)),
        (PLAIN, "XF86AudioPrev", Action::Media(M::Previous)),
        (PLAIN, "XF86AudioStop", Action::Media(M::Stop)),
        (PLAIN, "XF86MonBrightnessUp", disp(5)),
        (PLAIN, "XF86MonBrightnessDown", disp(-5)),
        (PLAIN, "XF86KbdBrightnessUp", kbd(5)),
        (PLAIN, "XF86KbdBrightnessDown", kbd(-5)),
        (PLAIN, "Print", shot),
        (MOD, "Escape", Action::LockSession),
    ]
}

#[test]
fn overview_preserves_defined_system_controls_and_blocks_desk_actions() {
    let controls = system_control_cases();
    for filter in ["", "doc", "zzznomatch"] {
        let (_d, state) = lock_scene(filter, None);
        for &(mods, key, ref expected) in &controls {
            assert!(
                matches!(
                    chord_outcome(&state, mods, key),
                    OverviewKeyOutcome::Actions(ref actions) if actions == std::slice::from_ref(expected)
                ),
                "filter={filter:?} chord={mods:?}+{key}"
            );
        }
        assert!(matches!(
            state.overview_workflow_outcome(
                &kylver_core::KeyChord::new(MOD, "k"),
                vec![Action::CycleKeyboardLayout { delta: 1 }],
            ),
            Some(OverviewKeyOutcome::Actions(ref a)) if a == &[Action::CycleKeyboardLayout { delta: 1 }]
        ));
        assert!(
            state
                .overview_workflow_outcome(
                    &kylver_core::KeyChord::new(MOD, "Escape"),
                    vec![Action::CloseFocused, Action::LockSession],
                )
                .is_none()
        );
    }

    let (_d, mut state) = lock_scene("doc", None);
    for (mods, key) in [(MOD, "Space"), (MOD, "h"), (MOD, "Comma")] {
        assert!(
            matches!(
                chord_outcome(&state, mods, key),
                OverviewKeyOutcome::Swallow
            ),
            "desk action {mods:?}+{key} must remain blocked in overview"
        );
    }
    assert!(
        !matches!(
            chord_outcome(&state, MOD, "Return"),
            OverviewKeyOutcome::Actions(ref a) if a.iter().any(|act| matches!(act, Action::Spawn { .. }))
        ),
        "Mod+Return must not spawn a terminal in overview"
    );
    const EV_VOLUP: u32 = 115;
    state.handle_key_event(Keycode::new(EV_VOLUP + 8), KeyState::Pressed, 10);
    assert!(
        state.active_key_repeat.is_some(),
        "repeatable volume key in overview must arm compositor key repeat"
    );
    state.handle_key_event(Keycode::new(EV_VOLUP + 8), KeyState::Released, 11);
    assert!(state.active_key_repeat.is_none());
}

fn step_overview_until_settled(state: &mut KylverState) {
    for _ in 0..120 {
        let _ = state
            .reconciler
            .reconcile_with_animations(&state.core, 0.016, true);
        let (sx, sy) = state.reconciler.overview_scroll_offset();
        let ov = state.core.overview();
        if (sx - ov.camera_x).abs() <= 0.5 && (sy - ov.camera_y).abs() <= 0.5 {
            break;
        }
    }
}

fn guarded_grid_scene() -> (Display<KylverState>, KylverState, WindowId, WindowId) {
    let (display, mut state) = test_state("kylver-overview-guard-grid", Size::new(1280, 720));
    state.dispatch(Action::SetTopInset(32));
    let browser = add_window(&mut state, "firefox", "Browser");
    state.dispatch(Action::SwitchWorkspace(2));
    let _ws2 = add_window(&mut state, "org.example.notes", "Notes");
    state.dispatch(Action::SwitchWorkspace(1));
    let music = add_window(&mut state, "music", "Music queue");
    state.dispatch(Action::StashWindow(music));
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSelectWindow(browser));
    step_overview_until_settled(&mut state);
    (display, state, browser, music)
}

fn guarded_filtered_scene() -> (Display<KylverState>, KylverState, WindowId, WindowId) {
    let (display, mut state) = test_state("kylver-overview-guard-filtered", Size::new(1280, 720));
    state.dispatch(Action::SetTopInset(32));
    let mut terms = Vec::new();
    for i in 1..=12 {
        terms.push(add_window(&mut state, "foot", &format!("Project {i}")));
    }
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSetFilter("foot".to_owned()));
    state.dispatch(Action::OverviewSelectWindow(terms[0]));
    step_overview_until_settled(&mut state);
    (display, state, terms[0], terms[11])
}

#[test]
fn guarded_grid_stash_reveals_ignores_repeats_and_stashes_fresh() {
    const EV_LEFTMETA: u32 = 125;
    const EV_S: u32 = 31;

    let (_d, mut state, browser, music) = guarded_grid_scene();
    state.handle_overview_scroll_axis(0.0, 600.0);
    step_overview_until_settled(&mut state);
    state.dispatch(Action::OverviewHoverWindow(Some(music)));
    assert_eq!(state.core.overview().selected, Some(browser));
    assert_eq!(state.core.overview().hovered, Some(music));
    assert!(!state.is_overview_selected_target_ready());

    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 10);
    state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Pressed, 11);
    assert!(!state.core.is_window_stashed(browser));
    assert!(state.core.is_window_stashed(music));
    assert_eq!(
        state.core.overview().reveal_action,
        Some(kylver_core::OverviewTargetAction::Stash)
    );

    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.016, true);
    state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Pressed, 20);
    assert!(!state.core.is_window_stashed(browser));
    assert!(state.core.is_window_stashed(music));

    step_overview_until_settled(&mut state);
    assert!(state.is_overview_selected_target_ready());
    state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Pressed, 30);
    assert!(!state.core.is_window_stashed(browser));
    assert!(state.core.is_window_stashed(music));

    state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Released, 35);
    state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Pressed, 40);
    state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Released, 41);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 42);
    assert!(state.core.is_window_stashed(browser));
    assert!(state.core.is_window_stashed(music));
}

#[test]
fn guarded_grid_delete_reveals_ignores_repeats_and_closes_fresh() {
    const EV_DELETE: u32 = 111;

    let (_d, mut del_state, browser, music) = guarded_grid_scene();
    del_state.handle_overview_scroll_axis(0.0, 600.0);
    step_overview_until_settled(&mut del_state);
    del_state.dispatch(Action::OverviewHoverWindow(Some(music)));
    assert!(del_state.recent_overview_close_requests.is_empty());

    del_state.handle_key_event(Keycode::new(EV_DELETE + 8), KeyState::Pressed, 50);
    assert!(del_state.recent_overview_close_requests.is_empty());
    assert_eq!(
        del_state.core.overview().reveal_action,
        Some(kylver_core::OverviewTargetAction::Close)
    );
    let _ = del_state
        .reconciler
        .reconcile_with_animations(&del_state.core, 0.016, true);
    del_state.handle_key_event(Keycode::new(EV_DELETE + 8), KeyState::Pressed, 55);
    assert!(del_state.recent_overview_close_requests.is_empty());
    step_overview_until_settled(&mut del_state);
    del_state.handle_key_event(Keycode::new(EV_DELETE + 8), KeyState::Pressed, 60);
    assert!(del_state.recent_overview_close_requests.is_empty());
    del_state.handle_key_event(Keycode::new(EV_DELETE + 8), KeyState::Released, 65);
    del_state.handle_key_event(Keycode::new(EV_DELETE + 8), KeyState::Pressed, 70);
    assert!(
        !del_state
            .recent_overview_close_requests
            .contains_key(&music)
    );
    assert_eq!(del_state.core.overview().selected, Some(browser));
    assert_eq!(del_state.core.overview().reveal_action, None);
    let raw_del = chord_outcome(&del_state, PLAIN, "Delete");
    assert!(matches!(
        del_state.guard_overview_target_outcome(raw_del, false),
        OverviewKeyOutcome::CloseWindow(id) if id == browser
    ));
}

#[test]
fn guarded_filtered_pan_blocks_mod_w_and_mod_s_until_reveal_settles_and_fresh_press() {
    const EV_LEFTMETA: u32 = 125;
    const EV_W: u32 = 17;
    const EV_S: u32 = 31;

    // 1. Filtered foot row: pan right, hover Project 12, press/hold Mod+W.
    let (_d, mut state, proj1, proj12) = guarded_filtered_scene();
    state.handle_overview_scroll_axis(1600.0, 0.0);
    step_overview_until_settled(&mut state);
    state.dispatch(Action::OverviewHoverWindow(Some(proj12)));
    assert_eq!(state.core.overview().selected, Some(proj1));
    assert_eq!(state.core.overview().hovered, Some(proj12));
    assert!(!state.is_overview_selected_target_ready());
    let cam_panned = state.core.overview().camera_x;
    assert!(cam_panned > 1000.0);

    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 10);
    state.handle_key_event(Keycode::new(EV_W + 8), KeyState::Pressed, 11);
    assert!(state.recent_overview_close_requests.is_empty());
    assert_eq!(
        state.core.overview().reveal_action,
        Some(kylver_core::OverviewTargetAction::Close)
    );
    assert!(state.core.overview().camera_x < cam_panned);

    // Mid-animation repeat must not close; after settle repeat must not close either.
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.016, true);
    state.handle_key_event(Keycode::new(EV_W + 8), KeyState::Pressed, 15);
    assert!(state.recent_overview_close_requests.is_empty());
    step_overview_until_settled(&mut state);
    state.handle_key_event(Keycode::new(EV_W + 8), KeyState::Pressed, 25);
    assert!(state.recent_overview_close_requests.is_empty());

    // Verify a fresh press now passes the guard directly to CloseWindow(proj1).
    state.handle_key_event(Keycode::new(EV_W + 8), KeyState::Released, 30);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 31);
    assert!(state.is_overview_selected_target_ready());
    let raw = chord_outcome(&state, MOD, "w");
    assert!(matches!(
        state.guard_overview_target_outcome(raw, false),
        OverviewKeyOutcome::CloseWindow(id) if id == proj1
    ));

    // 2. Filtered foot row: pan right, hover Project 12, press/hold Mod+S.
    let (_d, mut stash_state, proj1, proj12) = guarded_filtered_scene();
    stash_state.handle_overview_scroll_axis(1600.0, 0.0);
    step_overview_until_settled(&mut stash_state);
    stash_state.dispatch(Action::OverviewHoverWindow(Some(proj12)));
    stash_state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 10);
    stash_state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Pressed, 11);
    assert!(!stash_state.core.is_window_stashed(proj1));
    assert!(!stash_state.core.is_window_stashed(proj12));
    // Fresh press during reveal animation must remain guarded.
    let _ = stash_state
        .reconciler
        .reconcile_with_animations(&stash_state.core, 0.016, true);
    stash_state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Released, 12);
    stash_state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Pressed, 13);
    assert!(!stash_state.core.is_window_stashed(proj1));
    assert!(!stash_state.core.is_window_stashed(proj12));
    step_overview_until_settled(&mut stash_state);
    stash_state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Released, 20);
    stash_state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Pressed, 21);
    assert!(stash_state.core.is_window_stashed(proj1));
    assert!(!stash_state.core.is_window_stashed(proj12));
}
