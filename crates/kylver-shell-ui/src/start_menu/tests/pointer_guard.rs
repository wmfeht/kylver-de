// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::launcher::{LauncherActionKind, MenuItem, MenuKind};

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
        LauncherActionKind::OpenModal { modal_id } => {
            vec![ShellAction::open_modal(modal_id), ShellAction::HideLauncher]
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
    fn open(self, menu: &mut MenuPanel) -> (String, String, Vec<ShellAction>, Vec<ShellAction>) {
        match self {
            Self::HomeMenu => {
                menu.update(|state| state.enter_menu_folder("apps", "apps", None));
                menu.frame(FRAME);
                let first = &menu.state().tree_rows[0];
                let second = &menu.state().tree_rows[1];
                let third = &menu.state().tree_rows[2];
                (
                    tree_row_key(&first.item_id),
                    tree_row_key(&third.item_id),
                    action_for_kind(&first.action_kind),
                    action_for_kind(&second.action_kind),
                )
            }
            Self::HomePinned => {
                menu.press(Key::Tab);
                assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
                let first = &menu.state().pinned_tiles[0];
                let second = &menu.state().pinned_tiles[1];
                let third = &menu.state().pinned_tiles[2];
                (
                    pinned_tile_key(&first.item_id),
                    pinned_tile_key(&third.item_id),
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
                    row_element_key(2),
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
                    row_element_key(2),
                    action_for_kind(&first.action_kind),
                    action_for_kind(&second.action_kind),
                )
            }
        }
    }

    fn scrollbar(self, state: &StartMenuState) -> &kylver_kit::scrollbar::ScrollBar {
        match self {
            Self::HomeMenu => &state.menu_bar,
            Self::HomePinned => &state.pinned_bar,
            Self::Browse | Self::Search => &state.list_bar,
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

const SCROLL_BACK_DELTA: f32 = 300.0;

fn settle_scroll(menu: &mut MenuPanel, at: (f32, f32), delta_y: f32) {
    menu.panel.on_pointer_scroll(at.0, at.1, 0.0, delta_y);
    menu.frame(FRAME);
    menu.panel.cpu_runtime_mut().runtime_mut().settle_all();
    menu.frame(FRAME);
}

fn prepare_jittered_pane(
    pane: PaneCase,
    scale: f32,
) -> (MenuPanel, (f32, f32), Vec<ShellAction>, Vec<ShellAction>) {
    let mut menu = menu_at_scale(scale);
    let (row0_key, target_key, first_action, second_action) = pane.open(&mut menu);
    let row0 = menu.center(&row0_key);
    // Scroll far enough that a row past index 1 (or the next row in a grid) lands under row0.
    let target_y = if matches!(pane, PaneCase::HomePinned) {
        row0.1 + 136.0
    } else {
        menu.center(&target_key).1
    };
    let post_scroll_delta = row0.1 - target_y;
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

    // Scroll content well past row 1 under the resting pointer, then emit stationary and 1px jitter.
    assert!(
        pane.scrollbar(menu.state()).overflows(),
        "{pane:?} @ {scale}x must overflow so scroll test is meaningful"
    );
    let scroll_before = pane.scrollbar(menu.state()).pos().offset[1];
    settle_scroll(&mut menu, row0, post_scroll_delta);
    assert!(
        pane.scrollbar(menu.state()).pos().offset[1] > scroll_before,
        "{pane:?} @ {scale}x scroll offset must advance"
    );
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

    let (mut menu, row0, _, _) = prepare_jittered_pane(pane, scale);
    // Confirm the scrolled resting coordinate hovers past row 1 so the guard check isn't vacuous.
    menu.panel.on_pointer_move(row0.0 + 12.0, row0.1);
    menu.frame(FRAME);
    assert!(
        pane.selected_index(menu.state()) > 1,
        "{pane:?} @ {scale}x post-scroll deliberate move must land past row 1"
    );

    let (mut menu, row0, first_action, _) = prepare_jittered_pane(pane, scale);
    settle_scroll(&mut menu, row0, SCROLL_BACK_DELTA);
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
    settle_scroll(&mut menu, row0, SCROLL_BACK_DELTA);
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

fn non_zero_home_rest_pos(menu: &MenuPanel) -> (usize, (f32, f32)) {
    let mut probe = menu_at_scale(1.5);
    probe.type_text("app");
    probe.frame(FRAME);
    for idx in 1..menu.state().tree_rows.len() {
        let pos = menu.center(&tree_row_key(&menu.state().tree_rows[idx].item_id));
        probe.panel.on_pointer_move(pos.0, pos.1);
        probe.frame(FRAME);
        if probe.state().search_selected > 0 {
            return (idx, pos);
        }
    }
    panic!("home fixture must have a non-zero row overlapping a non-zero search row");
}

#[test]
fn typing_and_clearing_query_protect_selection_from_resting_jitter() {
    let mut menu = menu_at_scale(1.5);
    let (rest_idx, rest_pos) = non_zero_home_rest_pos(&menu);
    menu.panel.on_pointer_move(rest_pos.0, rest_pos.1);
    menu.frame(FRAME);
    assert_eq!(menu.state().tree_selected, rest_idx);

    menu.type_text("app");
    menu.frame(FRAME);
    for x in [rest_pos.0, rest_pos.0 + 1.0] {
        menu.panel.on_pointer_move(x, rest_pos.1);
        menu.frame(FRAME);
        PaneCase::Search.assert_single_selected(menu.state(), 0);
    }
    menu.panel.on_pointer_move(rest_pos.0 + 12.0, rest_pos.1);
    menu.frame(FRAME);
    assert!(
        menu.state().search_selected > 0,
        "resting coordinate must overlap a non-zero Search row"
    );

    let mut menu = menu_at_scale(1.5);
    let (_, rest_pos) = non_zero_home_rest_pos(&menu);
    menu.type_text("app");
    menu.frame(FRAME);
    menu.panel.on_pointer_move(rest_pos.0, rest_pos.1);
    menu.frame(FRAME);
    assert!(
        menu.state().search_selected > 0,
        "pointer must hover a non-zero Search row before clearing query"
    );

    menu.press(Key::Escape);
    menu.frame(FRAME);
    assert!(!menu.state().is_searching());
    assert_eq!(menu.state().home_focus, HomeFocus::Menu);
    for x in [rest_pos.0, rest_pos.0 + 1.0] {
        menu.panel.on_pointer_move(x, rest_pos.1);
        menu.frame(FRAME);
        PaneCase::HomeMenu.assert_single_selected(menu.state(), 0);
    }
    menu.panel.on_pointer_move(rest_pos.0 + 12.0, rest_pos.1);
    menu.frame(FRAME);
    assert!(
        menu.state().tree_selected > 0,
        "resting coordinate must overlap a non-zero Home row"
    );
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

#[test]
fn home_submenu_enter_and_leave_guard_resting_pointer() {
    let mut menu = menu_at_scale(1.5);
    let folder_idx = menu
        .state()
        .tree_rows
        .iter()
        .position(|r| r.item_id == "appearance")
        .expect("appearance folder row");
    assert!(folder_idx > 0, "appearance folder must sit below row 0");

    // Rest pointer over row 0, then move keyboard to `appearance` and enter it.
    let root_row0 = menu.center(&tree_row_key(&menu.state().tree_rows[0].item_id));
    menu.panel.on_pointer_move(root_row0.0, root_row0.1);
    menu.frame(FRAME);
    for _ in 0..folder_idx {
        menu.press(Key::Down);
    }
    assert_eq!(menu.state().tree_selected, folder_idx);

    menu.press(Key::Right);
    menu.frame(FRAME);
    assert_eq!(menu.state().menu_folder, "appearance");
    assert_eq!(menu.state().tree_selected, 0);
    let first_child_action = action_for_kind(&menu.state().tree_rows[0].action_kind);

    // Stationary and 1px jitter at the resting pointer position must keep row 0 selected.
    for x in [root_row0.0, root_row0.0 + 1.0] {
        menu.panel.on_pointer_move(x, root_row0.1);
        menu.frame(FRAME);
        PaneCase::HomeMenu.assert_single_selected(menu.state(), 0);
    }
    menu.press(Key::Enter);
    assert_eq!(menu.actions(), first_child_action);

    // Re-enter from a fresh menu to verify leaving restores `appearance` despite resting pointer.
    let mut menu = menu_at_scale(1.5);
    let folder_idx = menu
        .state()
        .tree_rows
        .iter()
        .position(|r| r.item_id == "appearance")
        .expect("appearance folder row");
    let root_row0 = menu.center(&tree_row_key(&menu.state().tree_rows[0].item_id));
    menu.panel.on_pointer_move(root_row0.0, root_row0.1);
    menu.frame(FRAME);
    menu.update(|state| state.enter_menu_folder("appearance", "appearance", None));
    menu.frame(FRAME);

    menu.press(Key::Left);
    menu.frame(FRAME);
    assert_eq!(menu.state().menu_folder, "root");
    PaneCase::HomeMenu.assert_single_selected(menu.state(), folder_idx);

    for x in [root_row0.0, root_row0.0 + 1.0] {
        menu.panel.on_pointer_move(x, root_row0.1);
        menu.frame(FRAME);
        PaneCase::HomeMenu.assert_single_selected(menu.state(), folder_idx);
    }
    // Pressing Enter activates the restored `appearance` folder instead of the row under the pointer.
    menu.press(Key::Enter);
    menu.frame(FRAME);
    assert_eq!(menu.state().menu_folder, "appearance");
    assert_eq!(menu.state().tree_selected, 0);
}

fn nested_appearance_menu() -> MenuPanel {
    let mut launcher = scrollable_launcher();
    launcher.menu_tree.insert(MenuItem {
        id: "appearance.nested".to_owned(),
        parent: "appearance".to_owned(),
        kind: MenuKind::Menu,
        icon: "folder".to_owned(),
        label: "Nested".to_owned(),
        title: "Nested".to_owned(),
        action_kind: LauncherActionKind::Submenu {
            target: "appearance.nested".to_owned(),
        },
        order: 9_000,
        ..MenuItem::default()
    });
    for idx in 0..10 {
        launcher.menu_tree.insert(MenuItem {
            id: format!("appearance.nested.item-{idx:02}"),
            parent: "appearance.nested".to_owned(),
            kind: MenuKind::Action,
            icon: "terminal".to_owned(),
            label: format!("Nested App {idx:02}"),
            title: format!("Nested App {idx:02}"),
            action_kind: LauncherActionKind::LaunchApp {
                app_id: format!("apps.nested-{idx:02}"),
                exec: format!("nested-{idx:02}"),
                terminal: false,
            },
            order: 9_001 + idx,
            ..MenuItem::default()
        });
    }
    let state = StartMenuState::new(KylverLook::default(), launcher, default_test_config());
    let mut menu = MenuPanel::new(state);
    menu.panel.set_viewport((1280.0, 720.0), 1.5);
    menu.show();
    menu.panel.on_keyboard_enter();
    menu.frame(FRAME);
    menu
}

#[test]
fn clicking_browse_subfolder_guards_first_item_from_jitter() {
    let mut menu = nested_appearance_menu();

    let _ = menu.command("show", "appearance");
    menu.frame(FRAME);
    let subfolder_idx = menu
        .state()
        .browse_rows
        .iter()
        .position(|r| r.item_id == "appearance.nested")
        .expect("nested appearance submenu");
    assert!(subfolder_idx > 0, "nested folder must sit below row 0");
    let clicked = menu.center(&row_element_key(subfolder_idx));
    menu.click_at(clicked, FRAME);
    menu.frame(FRAME);
    assert!(
        subfolder_idx < menu.state().browse_rows.len(),
        "clicked row coordinate must overlap a non-zero child row in the opened folder"
    );
    assert_eq!(menu.state().browse_selected, 0);
    let first_row = menu.state().browse_rows[0].clone();

    for x in [clicked.0, clicked.0 + 1.0] {
        menu.panel.on_pointer_move(x, clicked.1);
        menu.frame(FRAME);
        PaneCase::Browse.assert_single_selected(menu.state(), 0);
    }

    menu.press(Key::Enter);
    assert_eq!(menu.actions(), action_for_kind(&first_row.action_kind));
}

#[test]
fn opening_builtin_browse_route_from_home_guards_resting_pointer() {
    let mut menu = menu_at_scale(1.5);
    let home_row0 = menu.center(&tree_row_key(&menu.state().tree_rows[0].item_id));
    menu.panel.on_pointer_move(home_row0.0, home_row0.1);
    menu.frame(FRAME);

    // Navigate via `open_route` while visible (same path as `All apps`, Home tree Enter, IPC).
    menu.update(|state| state.open_route("apps", None));
    menu.frame(FRAME);
    assert!(matches!(menu.state().mode, ViewMode::Browse { .. }));
    let first_action = action_for_kind(&menu.state().browse_rows[0].action_kind);

    for x in [home_row0.0, home_row0.0 + 1.0] {
        menu.panel.on_pointer_move(x, home_row0.1);
        menu.frame(FRAME);
        PaneCase::Browse.assert_single_selected(menu.state(), 0);
    }
    menu.press(Key::Enter);
    assert_eq!(menu.actions(), first_action);

    // Also test a resting pointer coordinate that overlaps a non-zero Browse row.
    let mut menu = menu_at_scale(1.5);
    let rest_idx = 3.min(menu.state().tree_rows.len() - 1);
    let rest_pos = menu.center(&tree_row_key(&menu.state().tree_rows[rest_idx].item_id));
    menu.panel.on_pointer_move(rest_pos.0, rest_pos.1);
    menu.frame(FRAME);
    menu.update(|state| state.open_route("apps", None));
    menu.frame(FRAME);
    let first_action = action_for_kind(&menu.state().browse_rows[0].action_kind);

    for x in [rest_pos.0, rest_pos.0 + 1.0] {
        menu.panel.on_pointer_move(x, rest_pos.1);
        menu.frame(FRAME);
        PaneCase::Browse.assert_single_selected(menu.state(), 0);
    }
    menu.press(Key::Enter);
    assert_eq!(menu.actions(), first_action);

    // Confirm a deliberate move at `rest_pos` hits a non-zero row so the guard isn't vacuous.
    menu.panel.on_pointer_move(rest_pos.0 + 12.0, rest_pos.1);
    menu.frame(FRAME);
    assert!(
        menu.state().browse_selected > 0,
        "resting coordinate must overlap a non-zero Browse row"
    );
}

fn assert_unanchored_guard(menu: &mut MenuPanel, pane: PaneCase, target_key: &str) {
    let expected_idx = pane.selected_index(menu.state());
    let target = menu.center(target_key);
    for x in [target.0, target.0 + 1.0] {
        menu.panel.on_pointer_move(x, target.1);
        menu.frame(FRAME);
        pane.assert_single_selected(menu.state(), expected_idx);
    }
    menu.panel.on_pointer_move(target.0 + 12.0, target.1);
    menu.frame(FRAME);
    assert_ne!(
        pane.selected_index(menu.state()),
        expected_idx,
        "{pane:?}: deliberate move after anchoring must hit a different row"
    );
}

#[test]
fn unanchored_route_and_recent_nav_preserve_first_move_guard() {
    let mut menu = menu_at_scale(1.5);
    menu.press(Key::Down);
    menu.update(|state| state.open_route("apps", None));
    menu.frame(FRAME);
    assert_eq!(menu.state().browse_selected, 0);
    assert_unanchored_guard(&mut menu, PaneCase::Browse, &row_element_key(2));

    let mut menu = menu_at_scale(1.5);
    menu.press(Key::Down);
    menu.update(|state| state.enter_menu_folder("appearance", "appearance", None));
    menu.frame(FRAME);
    assert_eq!(menu.state().tree_selected, 0);
    let target_key = tree_row_key(&menu.state().tree_rows[1].item_id);
    assert_unanchored_guard(&mut menu, PaneCase::HomeMenu, &target_key);

    let mut menu = menu_at_scale(1.5);
    menu.press(Key::Down);
    menu.update(|state| state.return_home(None));
    menu.frame(FRAME);
    assert_eq!(menu.state().tree_selected, 0);
    let target_key = tree_row_key(&menu.state().tree_rows[2].item_id);
    assert_unanchored_guard(&mut menu, PaneCase::HomeMenu, &target_key);

    let mut menu = menu_at_scale(1.5);
    let recent_idx = menu
        .state()
        .tree_rows
        .iter()
        .position(|r| matches!(r.row_kind, TreeRowKind::RecentFolder))
        .expect("recent folder row");
    for _ in 0..recent_idx {
        menu.press(Key::Down);
    }
    menu.press(Key::Left);
    menu.frame(FRAME);
    assert!(!menu.state().recent_expanded);
    assert_eq!(menu.state().tree_selected, recent_idx);
    let target_key = tree_row_key(&menu.state().tree_rows[0].item_id);
    assert_unanchored_guard(&mut menu, PaneCase::HomeMenu, &target_key);
}

#[test]
fn unanchored_query_edits_preserve_first_move_guard() {
    let mut menu = menu_at_scale(1.5);
    menu.press(Key::Down);
    menu.type_text("app");
    menu.frame(FRAME);
    assert_eq!(menu.state().search_selected, 0);
    assert_unanchored_guard(&mut menu, PaneCase::Search, &row_element_key(2));

    let mut menu = menu_at_scale(1.5);
    menu.type_text("app");
    menu.press(Key::Down);
    menu.press(Key::Escape);
    menu.frame(FRAME);
    assert!(!menu.state().is_searching());
    assert_eq!(menu.state().tree_selected, 0);
    let target_key = tree_row_key(&menu.state().tree_rows[2].item_id);
    assert_unanchored_guard(&mut menu, PaneCase::HomeMenu, &target_key);
}

#[test]
fn unanchored_browse_subfolder_enter_and_leave_preserve_first_move_guard() {
    let mut menu = nested_appearance_menu();
    menu.update(|state| state.open_route("appearance", None));
    menu.frame(FRAME);
    let subfolder_idx = menu
        .state()
        .browse_rows
        .iter()
        .position(|r| r.item_id == "appearance.nested")
        .expect("nested appearance submenu");
    assert!(subfolder_idx > 0);
    for _ in 0..subfolder_idx {
        menu.press(Key::Down);
    }
    menu.press(Key::Right);
    menu.frame(FRAME);
    assert_eq!(menu.state().browse_selected, 0);
    assert_unanchored_guard(&mut menu, PaneCase::Browse, &row_element_key(2));

    let mut menu = nested_appearance_menu();
    menu.update(|state| state.open_route("appearance", None));
    menu.frame(FRAME);
    let subfolder_idx = menu
        .state()
        .browse_rows
        .iter()
        .position(|r| r.item_id == "appearance.nested")
        .expect("nested appearance submenu");
    for _ in 0..subfolder_idx {
        menu.press(Key::Down);
    }
    menu.press(Key::Right);
    menu.press(Key::Left);
    menu.frame(FRAME);
    assert_eq!(menu.state().browse_selected, subfolder_idx);
    assert_unanchored_guard(&mut menu, PaneCase::Browse, &row_element_key(0));
}

#[test]
fn toggling_recent_folder_guards_resting_pointer() {
    let mut menu = menu_at_scale(1.5);
    let recent_idx = menu
        .state()
        .tree_rows
        .iter()
        .position(|r| matches!(r.row_kind, TreeRowKind::RecentFolder))
        .expect("recent folder row");
    let other_idx = usize::from(recent_idx == 0);
    let origin = PointerPress { x: 40.0, y: 60.0 };
    menu.update(|state| {
        // Hover Recent directly (keyboard_selection == false), then toggle it.
        state.hover_tree_row(recent_idx, origin);
        assert_eq!(state.tree_selected, recent_idx);
        let was_expanded = state.recent_expanded;
        state.activate_tree_row(recent_idx, None);
        assert_ne!(state.recent_expanded, was_expanded);

        // 1px jitter after reflow must not steal selection from Recent.
        assert!(!state.hover_tree_row(
            other_idx,
            PointerPress {
                x: origin.x + 1.0,
                y: origin.y,
            }
        ));
        PaneCase::HomeMenu.assert_single_selected(state, recent_idx);

        // Deliberate movement resumes pointer hover selection.
        assert!(state.hover_tree_row(
            other_idx,
            PointerPress {
                x: origin.x + 12.0,
                y: origin.y,
            }
        ));
        PaneCase::HomeMenu.assert_single_selected(state, other_idx);
    });
}
