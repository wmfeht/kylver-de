// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::launcher::LauncherActionKind;

fn extra_apps() -> Vec<DesktopApp> {
    (0..16)
        .map(|i| {
            let id = format!("app-{i:02}");
            let name = format!("Demo App {i:02}");
            let exec = format!("demo-app-{i:02}");
            sample_app(&id, &name, &exec, &["demo", "app"])
        })
        .collect()
}

fn scrollable_launcher() -> LauncherSnapshot {
    let mut apps = fixture_apps();
    apps.extend(extra_apps());
    let menu_tree = build_kylver_menu_tree(&apps, kylver_services::bundled_preset_names());
    let mut pin_ids = vec!["apps.foot".to_owned(), "apps.firefox".to_owned()];
    pin_ids.extend((0..14).map(|i| format!("apps.app-{i:02}")));
    let pins = PinStore::from_ids(pin_ids);
    let recent_files = (0..14)
        .map(|i| RecentFile {
            path: PathBuf::from(format!("/home/tester/notes/file-{i:02}.md")),
            name: format!("file-{i:02}.md"),
            parent_display: "~/notes".to_owned(),
            is_dir: false,
            modified_unix: 1_700_000_000 + i,
            relative_time: "5 min ago".to_owned(),
        })
        .collect();
    LauncherSnapshot {
        apps,
        open_windows: fixture_launcher().open_windows,
        recent_files,
        pins,
        menu_tree,
        ..LauncherSnapshot::default()
    }
}

fn menu_at_scale(scale: f32) -> MenuPanel {
    let mut state = StartMenuState::new(
        KylverLook::default(),
        scrollable_launcher(),
        default_test_config(),
    );
    state.recent_expanded = true;
    let mut menu = MenuPanel::new(state);
    menu.panel.set_viewport((1280.0, 720.0), scale);
    menu.show();
    menu.panel.on_keyboard_enter();
    menu.frame(FRAME);
    menu
}

fn launch_action(program: &str, args: &[&str], terminal: bool) -> Vec<ShellAction> {
    vec![
        ShellAction::LaunchApp {
            program: program.to_owned(),
            args: args.iter().map(|s| (*s).to_owned()).collect(),
            terminal,
        },
        ShellAction::HideLauncher,
    ]
}

fn action_for_kind(kind: &LauncherActionKind) -> Vec<ShellAction> {
    match kind {
        LauncherActionKind::LaunchApp { exec, terminal, .. } => {
            let mut argv = kylver_services::launcher::actions::parse_exec_argv(exec).into_iter();
            let program = argv.next().expect("non-empty exec");
            vec![
                ShellAction::LaunchApp {
                    program,
                    args: argv.collect(),
                    terminal: *terminal,
                },
                ShellAction::HideLauncher,
            ]
        }
        LauncherActionKind::FocusWindow { window_id } => {
            vec![
                ShellAction::FocusWindow(*window_id),
                ShellAction::HideLauncher,
            ]
        }
        LauncherActionKind::OpenFile { path } => {
            vec![
                ShellAction::OpenFile(path.to_string_lossy().into_owned()),
                ShellAction::HideLauncher,
            ]
        }
        other => panic!("unexpected action kind in test fixture: {other:?}"),
    }
}

#[derive(Clone, Copy, Debug)]
enum PaneCase {
    HomeMenu,
    HomePinned,
    Browse,
    Search,
}

impl PaneCase {
    fn open(self, menu: &mut MenuPanel) -> (String, Vec<ShellAction>, Vec<ShellAction>) {
        match self {
            Self::HomeMenu => {
                menu.update(|state| state.enter_menu_folder("apps", "apps", None));
                menu.frame(FRAME);
                let first = &menu.state().tree_rows[0];
                let second = &menu.state().tree_rows[1];
                (
                    tree_row_key(&first.item_id),
                    action_for_kind(&first.action_kind),
                    action_for_kind(&second.action_kind),
                )
            }
            Self::HomePinned => {
                menu.press(Key::Tab);
                assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
                let first = &menu.state().pinned_tiles[0];
                let second = &menu.state().pinned_tiles[1];
                (
                    pinned_tile_key(&first.item_id),
                    action_for_kind(&first.action_kind),
                    action_for_kind(&second.action_kind),
                )
            }
            Self::Browse => {
                let _ = menu.command("show", "apps");
                menu.frame(FRAME);
                let first = &menu.state().browse_rows[0];
                let second = &menu.state().browse_rows[1];
                (
                    row_element_key(0),
                    action_for_kind(&first.action_kind),
                    action_for_kind(&second.action_kind),
                )
            }
            Self::Search => {
                menu.type_text("app");
                menu.frame(FRAME);
                let first = &menu.state().search_rows[0].row;
                let second = &menu.state().search_rows[1].row;
                (
                    row_element_key(0),
                    action_for_kind(&first.action_kind),
                    action_for_kind(&second.action_kind),
                )
            }
        }
    }

    fn selected_index(self, state: &StartMenuState) -> usize {
        match self {
            Self::HomeMenu => {
                assert_eq!(state.home_focus, HomeFocus::Menu);
                state.tree_selected
            }
            Self::HomePinned => {
                assert_eq!(state.home_focus, HomeFocus::Pinned);
                state.pinned_selected
            }
            Self::Browse => state.browse_selected,
            Self::Search => state.search_selected,
        }
    }

    fn assert_single_selected(self, state: &StartMenuState, expected_idx: usize) {
        let count = match self {
            Self::HomeMenu => (0..state.tree_rows.len())
                .filter(|&i| state.is_tree_row_selected(i))
                .count(),
            Self::HomePinned => (0..state.pinned_tiles.len())
                .filter(|&i| state.is_pinned_tile_selected(i))
                .count(),
            Self::Browse => (0..state.browse_rows.len())
                .filter(|&i| state.is_browse_row_selected(i))
                .count(),
            Self::Search => (0..state.search_rows.len())
                .filter(|&i| state.is_search_row_selected(i))
                .count(),
        };
        assert_eq!(count, 1, "{self:?} must keep a single selected target");
        assert_eq!(self.selected_index(state), expected_idx, "{self:?}");
    }
}

fn prepare_jittered_pane(
    pane: PaneCase,
    scale: f32,
) -> (MenuPanel, (f32, f32), Vec<ShellAction>, Vec<ShellAction>) {
    let mut menu = menu_at_scale(scale);
    let (row0_key, first_action, second_action) = pane.open(&mut menu);
    let row0 = menu.center(&row0_key);
    menu.panel.on_pointer_move(row0.0, row0.1);
    menu.frame(FRAME);
    pane.assert_single_selected(menu.state(), 0);

    menu.press(Key::Down);
    pane.assert_single_selected(menu.state(), 1);

    // Stationary event, 1 logical px jitter, and wl_fixed_t rounding overshoot.
    for x in [row0.0, row0.0 + 1.0, row0.0 + 1.0 + (1.0 / 256.0)] {
        menu.panel.on_pointer_move(x, row0.1);
        menu.frame(FRAME);
        pane.assert_single_selected(menu.state(), 1);
    }

    // Scroll content under the resting pointer, then emit stationary and 1px jitter.
    menu.panel.on_pointer_scroll(row0.0, row0.1, 0.0, -40.0);
    menu.frame(FRAME);
    for x in [row0.0, row0.0 + 1.0] {
        menu.panel.on_pointer_move(x, row0.1);
        menu.frame(FRAME);
        pane.assert_single_selected(menu.state(), 1);
    }

    (menu, row0, first_action, second_action)
}

fn verify_pane_at_scale(pane: PaneCase, scale: f32) {
    let (mut menu, _, _, second_action) = prepare_jittered_pane(pane, scale);
    menu.press(Key::Enter);
    assert_eq!(menu.actions(), second_action, "{pane:?} @ {scale}x Enter");

    let (mut menu, row0, first_action, _) = prepare_jittered_pane(pane, scale);
    menu.panel.on_pointer_scroll(row0.0, row0.1, 0.0, 40.0);
    menu.frame(FRAME);
    // Deliberate movement switches back to pointer selection.
    menu.panel.on_pointer_move(row0.0 + 12.0, row0.1);
    menu.frame(FRAME);
    pane.assert_single_selected(menu.state(), 0);
    menu.press(Key::Enter);
    assert_eq!(
        menu.actions(),
        first_action,
        "{pane:?} @ {scale}x deliberate motion"
    );

    let (mut menu, row0, first_action, _) = prepare_jittered_pane(pane, scale);
    menu.panel.on_pointer_scroll(row0.0, row0.1, 0.0, 40.0);
    menu.frame(FRAME);
    menu.click_at(row0, FRAME);
    assert_eq!(menu.actions(), first_action, "{pane:?} @ {scale}x click");
}

#[test]
fn all_panes_keep_keyboard_target_across_scales() {
    for scale in [1.0, 1.25, 1.5, 1.75] {
        for pane in [
            PaneCase::HomeMenu,
            PaneCase::HomePinned,
            PaneCase::Browse,
            PaneCase::Search,
        ] {
            verify_pane_at_scale(pane, scale);
        }
    }
}

#[test]
fn tab_switch_ignores_jitter_over_previous_home_pane() {
    let mut menu = menu_at_scale(1.5);
    let menu_row0 = menu.center(&tree_row_key(&menu.state().tree_rows[0].item_id));
    menu.panel.on_pointer_move(menu_row0.0, menu_row0.1);
    menu.frame(FRAME);
    assert_eq!(menu.state().home_focus, HomeFocus::Menu);

    menu.press(Key::Tab);
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);

    menu.panel.on_pointer_move(menu_row0.0 + 1.0, menu_row0.1);
    menu.frame(FRAME);
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);

    menu.press(Key::Enter);
    assert_eq!(
        menu.actions(),
        launch_action("foot", &["--title", "Shell"], false)
    );
}

#[test]
fn unanchored_first_pointer_move_after_keyboard_nav_keeps_selection() {
    let mut menu = menu_at_scale(1.25);
    menu.press(Key::Tab);
    menu.press(Key::Down);
    assert_eq!(menu.state().pinned_selected, 1);

    let pin0 = menu.center(&pinned_tile_key("apps.foot"));
    menu.panel.on_pointer_move(pin0.0, pin0.1);
    menu.frame(FRAME);
    assert_eq!(menu.state().pinned_selected, 1);

    menu.press(Key::Enter);
    assert_eq!(
        menu.actions(),
        launch_action("firefox", &["--new-window"], false)
    );
}

#[test]
fn typing_and_clearing_query_protect_selection_from_resting_jitter() {
    let mut menu = menu_at_scale(1.5);
    let menu_row0 = menu.center(&tree_row_key(&menu.state().tree_rows[0].item_id));
    menu.panel.on_pointer_move(menu_row0.0, menu_row0.1);
    menu.frame(FRAME);

    menu.type_text("fire");
    assert_eq!(menu.state().search_selected, 0);
    menu.panel.on_pointer_move(menu_row0.0 + 1.0, menu_row0.1);
    menu.frame(FRAME);
    assert_eq!(menu.state().search_selected, 0);

    menu.press(Key::Escape);
    assert!(!menu.state().is_searching());
    menu.panel.on_pointer_move(menu_row0.0 + 1.0, menu_row0.1);
    menu.frame(FRAME);
    assert_eq!(menu.state().home_focus, HomeFocus::Menu);
    assert_eq!(menu.state().tree_selected, 0);
}

#[test]
fn non_finite_and_out_of_bounds_hover_preserve_keyboard_selection() {
    let mut state = fixture_state();
    state.set_query("r");
    assert!(state.search_rows.len() > 1);
    let origin = PointerPress { x: 40.0, y: 60.0 };
    state.hover_search_row(0, origin);
    state.step_selection(1, None);
    assert_eq!(state.search_selected, 1);

    assert!(!state.hover_search_row(
        0,
        PointerPress {
            x: f32::NAN,
            y: 60.0
        }
    ));
    assert!(!state.hover_search_row(
        0,
        PointerPress {
            x: 40.0,
            y: f32::INFINITY,
        }
    ));
    assert!(!state.hover_search_row(999, PointerPress { x: 100.0, y: 200.0 }));
    assert_eq!(state.search_selected, 1);

    // Out-of-bounds hover must not clear keyboard dead-zone protection.
    assert!(!state.hover_search_row(0, PointerPress { x: 41.0, ..origin }));
    assert_eq!(state.search_selected, 1);
}
