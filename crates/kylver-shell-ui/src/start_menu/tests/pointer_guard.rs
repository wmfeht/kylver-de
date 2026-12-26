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
    pin_ids.extend((0..8).map(|i| format!("apps.app-{i:02}")));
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
    let state = StartMenuState::new(
        KylverLook::default(),
        scrollable_launcher(),
        default_test_config(),
    );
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
            desktop_id: Some(program.to_owned()),
        },
        ShellAction::HideLauncher,
    ]
}

fn action_for_kind(kind: &LauncherActionKind) -> Vec<ShellAction> {
    match kind {
        LauncherActionKind::LaunchApp {
            app_id,
            exec,
            terminal,
        } => {
            let mut argv = kylver_services::launcher::actions::parse_exec_argv(exec).into_iter();
            let program = argv.next().expect("non-empty exec");
            vec![
                ShellAction::LaunchApp {
                    program,
                    args: argv.collect(),
                    terminal: *terminal,
                    desktop_id: (!app_id.trim().is_empty()).then(|| app_id.clone()),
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
    Browse,
    Search,
}

impl PaneCase {
    fn open(self, menu: &mut MenuPanel) -> (String, String, Vec<ShellAction>, Vec<ShellAction>) {
        match self {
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
                menu.type_text("demo app");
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
        &state.list_bar
    }

    fn selected_index(self, state: &StartMenuState) -> usize {
        match self {
            Self::Browse => state.browse_selected,
            Self::Search => state.search_selected,
        }
    }

    fn assert_single_selected(self, state: &StartMenuState, expected_idx: usize) {
        let count = match self {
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
    let target_y = menu.center(&target_key).1;
    let post_scroll_delta = row0.1 - target_y;
    menu.panel.on_pointer_move(row0.0, row0.1);
    menu.frame(FRAME);
    pane.assert_single_selected(menu.state(), 0);

    menu.press(Key::Down);
    pane.assert_single_selected(menu.state(), 1);

    for x in [row0.0, row0.0 + 1.0, row0.0 + 1.0 + (1.0 / 256.0)] {
        menu.panel.on_pointer_move(x, row0.1);
        menu.frame(FRAME);
        pane.assert_single_selected(menu.state(), 1);
    }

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
    menu.panel.on_pointer_move(row0.0 + 12.0, row0.1);
    menu.frame(FRAME);
    assert!(
        pane.selected_index(menu.state()) > 1,
        "{pane:?} @ {scale}x post-scroll deliberate move must land past row 1"
    );

    let (mut menu, row0, first_action, _) = prepare_jittered_pane(pane, scale);
    settle_scroll(&mut menu, row0, SCROLL_BACK_DELTA);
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
fn scrollable_panes_keep_keyboard_target_across_scales() {
    for scale in [1.0, 1.25, 1.5, 1.75] {
        for pane in [PaneCase::Browse, PaneCase::Search] {
            verify_pane_at_scale(pane, scale);
        }
    }
}

#[test]
fn shelf_tiles_ignore_jitter_after_keyboard_navigation() {
    for scale in [1.0, 1.25, 1.5, 1.75] {
        let mut menu = menu_at_scale(scale);
        let tile0 = menu.center(&pinned_tile_key("apps.foot"));
        menu.panel.on_pointer_move(tile0.0, tile0.1);
        menu.frame(FRAME);
        assert_eq!(menu.state().pinned_selected, 0);

        menu.press(Key::Right);
        assert_eq!(menu.state().pinned_selected, 1);

        for x in [tile0.0, tile0.0 + 1.0, tile0.0 + 1.0 + (1.0 / 256.0)] {
            menu.panel.on_pointer_move(x, tile0.1);
            menu.frame(FRAME);
            assert_eq!(menu.state().pinned_selected, 1, "scale={scale} x={x}");
        }

        menu.press(Key::Enter);
        assert_eq!(
            menu.actions(),
            launch_action("firefox", &["--new-window"], false)
        );
    }
}

#[test]
fn unanchored_first_pointer_move_after_keyboard_nav_keeps_selection() {
    let mut menu = menu_at_scale(1.25);
    menu.press(Key::Right);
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

    assert!(!state.hover_search_row(0, PointerPress { x: 41.0, ..origin }));
    assert_eq!(state.search_selected, 1);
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
fn typing_and_clearing_query_protect_selection_from_resting_jitter() {
    let mut menu = menu_at_scale(1.5);
    menu.press(Key::Right);
    menu.type_text("app");
    menu.frame(FRAME);
    assert_eq!(menu.state().search_selected, 0);
    assert_unanchored_guard(&mut menu, PaneCase::Search, &row_element_key(2));
}
