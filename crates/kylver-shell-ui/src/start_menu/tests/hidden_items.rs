// SPDX-License-Identifier: MIT

use rune::rune_a11y::{Node, TreeUpdate};

use super::*;

fn a11y_tree(menu: &mut MenuPanel) -> TreeUpdate {
    menu.panel.cpu_runtime_mut().runtime_mut().settle_all();
    menu.frame(FRAME);
    menu.panel.cpu_runtime().runtime().accessibility_tree()
}

fn find_node<'a>(tree: &'a TreeUpdate, key: &str) -> &'a Node {
    tree.nodes
        .iter()
        .find(|(_, node)| node.author_id() == Some(key))
        .map(|(_, node)| node)
        .unwrap_or_else(|| panic!("missing a11y node `{key}`"))
}

fn assert_has_hide_action(node: &Node, expected_label: &str) {
    let labels: Vec<&str> = node
        .custom_actions()
        .iter()
        .map(|action| action.description.as_str())
        .collect();
    assert!(
        labels.contains(&expected_label),
        "expected a11y action {expected_label:?} in {labels:?}"
    );
}

#[test]
fn context_menu_hide_from_all_apps_excludes_from_browse_search_and_counts() {
    let mut menu = MenuPanel::default_visible();
    let initial_apps_count = menu
        .state()
        .tree_rows
        .iter()
        .find(|r| r.item_id == "apps")
        .expect("apps row")
        .child_count;
    assert_eq!(initial_apps_count, 4);

    menu.update(|s| {
        s.open_all_apps(None);
        s.open_context_menu(ContextMenuState {
            item_id: "apps.btop".to_owned(),
            label: "Btop Monitor".to_owned(),
            is_container: false,
            origin: ContextMenuOrigin::MenuItem,
            point: PointerPress { x: 420.0, y: 260.0 },
        });
    });
    menu.frame(FRAME);
    menu.click("ctx-hide", FRAME);

    assert_eq!(
        menu.actions(),
        vec![ShellAction::SetAppHidden {
            desktop_id: "btop".to_owned(),
            hidden: true,
        }]
    );
    assert!(menu.state().config.is_app_hidden("btop"));
    assert!(
        menu.state()
            .browse_rows
            .iter()
            .all(|r| r.item_id != "apps.btop")
    );
    assert_eq!(menu.state().browse_rows.len(), 3);

    menu.update(|s| s.set_query("btop"));
    assert!(
        menu.state()
            .search_rows
            .iter()
            .all(|entry| entry.row.item_id != "apps.btop")
    );

    menu.update(|s| {
        s.clear_query(None);
        s.return_home(None);
    });
    let updated_apps_count = menu
        .state()
        .tree_rows
        .iter()
        .find(|r| r.item_id == "apps")
        .expect("apps row")
        .child_count;
    assert_eq!(updated_apps_count, 3);
    let refreshed = menu.command("refresh", "");
    assert_eq!(refreshed["apps"], 3);
}

#[test]
fn hiding_pinned_tile_auto_unpins_and_sync_restore_brings_app_back() {
    let mut menu = MenuPanel::default_visible();
    assert!(
        menu.state()
            .pinned_tiles
            .iter()
            .any(|t| t.item_id == "apps.foot")
    );

    menu.update(|s| {
        s.open_context_menu(ContextMenuState {
            item_id: "apps.foot".to_owned(),
            label: "Foot Terminal".to_owned(),
            is_container: false,
            origin: ContextMenuOrigin::PinnedTile { index: 0 },
            point: PointerPress { x: 640.0, y: 260.0 },
        });
    });
    menu.frame(FRAME);
    menu.click("ctx-hide", FRAME);

    assert_eq!(
        menu.actions(),
        vec![ShellAction::SetAppHidden {
            desktop_id: "foot".to_owned(),
            hidden: true,
        }]
    );
    assert!(!menu.state().launcher.pins.is_pinned("apps.foot"));
    assert!(
        menu.state()
            .pinned_tiles
            .iter()
            .all(|t| t.item_id != "apps.foot")
    );
    assert!(menu.state().launcher.menu_tree.get("apps.foot").is_none());

    let mut restored_snap = ServiceHub::offline().snapshot();
    restored_snap.launcher = Arc::new(fixture_launcher());
    restored_snap.config.launcher.hidden_apps.clear();
    restored_snap
        .slices
        .bump(kylver_services::ServiceSlice::Config);
    menu.panel.cpu_runtime_mut().update_state(|s, tx| {
        s.apply_context_with_tx(&context(restored_snap.clone(), true), Some(tx));
        s.open_all_apps(Some(tx));
        true
    });
    assert!(
        menu.state()
            .browse_rows
            .iter()
            .any(|r| r.item_id == "apps.foot")
    );
    menu.update(|s| s.set_query("foot"));
    assert!(
        menu.state()
            .search_rows
            .iter()
            .any(|entry| entry.row.item_id == "apps.foot")
    );
}

#[test]
fn ctrl_shift_h_hides_selected_app_in_search_and_all_apps() {
    let mut menu = MenuPanel::default_visible();
    menu.update(|s| s.set_query("btop"));
    menu.frame(FRAME);
    assert!(
        menu.state()
            .search_rows
            .iter()
            .any(|entry| entry.row.item_id == "apps.btop")
    );

    menu.key(
        Key::Text("h".to_owned()),
        Mods {
            ctrl: true,
            shift: true,
            ..Mods::default()
        },
    );
    assert_eq!(
        menu.actions(),
        vec![ShellAction::SetAppHidden {
            desktop_id: "btop".to_owned(),
            hidden: true,
        }]
    );
    assert!(menu.state().search_rows.is_empty());
    assert!(
        menu.state()
            .status_hint
            .as_deref()
            .is_some_and(|hint| hint.contains("Hidden Btop Monitor"))
    );

    menu.update(|s| {
        s.clear_query(None);
        s.open_all_apps(None);
        s.select_browse_row(0);
    });
    let target_id = menu.state().browse_rows[0].app_id.trim().to_owned();
    menu.key(
        Key::Text("h".to_owned()),
        Mods {
            ctrl: true,
            shift: true,
            ..Mods::default()
        },
    );
    assert_eq!(
        menu.actions(),
        vec![ShellAction::SetAppHidden {
            desktop_id: target_id.clone(),
            hidden: true,
        }]
    );
    assert!(
        menu.state()
            .browse_rows
            .iter()
            .all(|r| r.app_id != target_id)
    );
}

#[test]
fn hide_a11y_actions_exist_on_pinned_tiles_all_apps_and_search_rows() {
    let mut menu = MenuPanel::default_visible();
    let home_tree = a11y_tree(&mut menu);
    assert_has_hide_action(
        find_node(&home_tree, &pinned_tile_key("apps.foot")),
        "Hide Foot Terminal from launcher",
    );

    menu.update(|s| s.open_all_apps(None));
    let btop_idx = menu
        .state()
        .browse_rows
        .iter()
        .position(|r| r.item_id == "apps.btop")
        .expect("btop row");
    let browse_tree = a11y_tree(&mut menu);
    assert_has_hide_action(
        find_node(&browse_tree, &row_element_key(btop_idx)),
        "Hide Btop Monitor from launcher",
    );

    menu.update(|s| s.set_query("btop"));
    let search_tree = a11y_tree(&mut menu);
    assert_has_hide_action(
        find_node(&search_tree, &row_element_key(0)),
        "Hide Btop Monitor from launcher",
    );
}
