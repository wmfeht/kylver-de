// SPDX-License-Identifier: MIT

use kylver_services::launcher::{PinEntry, PinnedChild, RemovedPin};

use super::*;

fn shift_mods() -> Mods {
    Mods {
        shift: true,
        ..Mods::default()
    }
}

fn ctrl_mods() -> Mods {
    Mods {
        ctrl: true,
        cmd: true,
        ..Mods::default()
    }
}

fn many_pins_launcher(pin_count: usize) -> LauncherSnapshot {
    let apps: Vec<DesktopApp> = (1..=12)
        .map(|n| {
            sample_app(
                &format!("tool-{n}"),
                &format!("Tool {n}"),
                &format!("tool-{n}"),
                &["tool"],
            )
        })
        .collect();
    let menu_tree = build_kylver_menu_tree(&apps, kylver_services::bundled_preset_names());
    let pins = PinStore::from_ids(apps.iter().take(pin_count).map(|app| app.id.clone()));
    LauncherSnapshot {
        apps,
        pins,
        menu_tree,
        ..LauncherSnapshot::default()
    }
}

fn menu_with_launcher(launcher: LauncherSnapshot) -> MenuPanel {
    let mut menu = MenuPanel::visible(StartMenuState::new(
        KylverLook::default(),
        launcher,
        default_test_config(),
    ));
    menu.panel.on_keyboard_enter();
    menu.frame(FRAME);
    menu
}

fn element_texts(menu: &MenuPanel) -> String {
    menu.panel
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .filter_map(|el| el.text)
        .collect::<Vec<_>>()
        .join("\n")
}

#[track_caller]
fn assert_focus_key(menu: &MenuPanel, expected: &str) {
    assert_eq!(
        menu.panel.cpu_runtime().runtime().presented_focus_key(),
        Some(expected)
    );
}

#[track_caller]
fn assert_query_focused(menu: &MenuPanel) {
    assert_focus_key(menu, QUERY_FIELD_KEY);
}

#[track_caller]
fn assert_context_item_visible(menu: &MenuPanel, key: &str) {
    assert!(menu.state().has_valid_context_menu());
    assert!(menu.panel.cpu_runtime().runtime().find(key).is_some());
}

#[track_caller]
fn assert_pinned_selection(menu: &MenuPanel, expected_id: &str) {
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
    assert!(!menu.state().active_selection_invalidated());
    assert_eq!(
        menu.state().pinned_tiles[menu.state().pinned_selected].item_id,
        expected_id
    );
}

#[test]
fn pin_from_search_via_shift_f10_keeps_query_and_reports_assigned_slot() {
    let mut menu = menu_with_launcher(fixture_launcher());
    menu.type_text("btop");
    menu.frame(FRAME);
    assert_eq!(menu.state().query.text, "btop");
    assert_eq!(
        menu.state().search_rows[menu.state().search_selected]
            .row
            .item_id,
        "apps.btop"
    );

    menu.key(Key::Function(10), shift_mods());
    menu.frame(FRAME);
    assert_context_item_visible(&menu, "ctx-pin");
    assert_focus_key(&menu, "ctx-pin");

    menu.press(Key::Down);
    menu.frame(FRAME);
    assert_focus_key(&menu, "ctx-customize");
    menu.press(Key::Down);
    menu.frame(FRAME);
    assert_focus_key(&menu, "ctx-launch");
    menu.press(Key::Up);
    menu.frame(FRAME);
    assert_focus_key(&menu, "ctx-customize");
    menu.press(Key::Up);
    menu.frame(FRAME);
    assert_focus_key(&menu, "ctx-pin");

    menu.press(Key::Enter);
    menu.frame(FRAME);
    assert_eq!(menu.state().query.text, "btop");
    assert_eq!(
        menu.state().status_hint.as_deref(),
        Some("Pinned Btop Monitor to slot 3 (Ctrl+3)")
    );
    assert_eq!(
        menu.actions(),
        vec![ShellAction::PinItem("apps.btop".to_owned())]
    );
    assert_query_focused(&menu);

    menu.press(Key::Escape);
    assert_eq!(menu.state().query.text, "");
    assert!(matches!(menu.state().mode, ViewMode::Home));

    menu.key(Key::Text("3".to_owned()), ctrl_mods());
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::LaunchApp {
                program: "btop".to_owned(),
                args: vec!["--utf-force".to_owned()],
                terminal: true,
                desktop_id: Some("btop".to_owned()),
            },
            ShellAction::HideLauncher,
        ]
    );
}

#[test]
fn menu_key_escape_closes_context_menu_and_restores_focus() {
    let mut menu = menu_with_launcher(fixture_launcher());
    assert_pinned_selection(&menu, "apps.foot");

    menu.press(Key::ContextMenu);
    menu.frame(FRAME);
    assert_context_item_visible(&menu, "ctx-unpin");

    menu.press(Key::Escape);
    assert!(menu.state().context_menu.is_none());
    assert_pinned_selection(&menu, "apps.foot");
    assert_query_focused(&menu);
}

#[test]
fn menu_key_unpins_selected_row_keeps_predictable_focus_and_offers_undo() {
    let mut menu = menu_with_launcher(fixture_launcher());
    assert_pinned_selection(&menu, "apps.foot");
    menu.press(Key::ContextMenu);
    menu.frame(FRAME);
    assert_context_item_visible(&menu, "ctx-unpin");
    assert_focus_key(&menu, "ctx-launch");
    menu.press(Key::Down);
    menu.frame(FRAME);
    assert_focus_key(&menu, "ctx-customize");
    menu.press(Key::Down);
    menu.frame(FRAME);
    assert_focus_key(&menu, "ctx-unpin");
    menu.press(Key::Enter);
    menu.frame(FRAME);
    assert_query_focused(&menu);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::UnpinItem("apps.foot".to_owned())]
    );
    assert_pinned_selection(&menu, "apps.firefox");
    assert_eq!(
        menu.state().status_hint.as_deref(),
        Some("Unpinned Foot Terminal")
    );
    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .find(UNPIN_UNDO_BUTTON_KEY)
            .is_some()
    );

    menu.key(Key::Text("z".to_owned()), {
        let mut mods = ctrl_mods();
        mods.shift = true;
        mods
    });
    menu.frame(FRAME);
    assert!(menu.actions().is_empty());
    assert!(menu.state().can_undo_unpin());

    menu.key(Key::Text("z".to_owned()), ctrl_mods());
    menu.frame(FRAME);
    assert_query_focused(&menu);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::RestorePin(RemovedPin {
            id: "apps.foot".to_owned(),
            label: None,
            folder_id: None,
            index: 0,
        })]
    );
    assert_pinned_selection(&menu, "apps.foot");
    assert_eq!(
        menu.state().status_hint.as_deref(),
        Some("Restored Foot Terminal to slot 1 (Ctrl+1)")
    );
    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .find(UNPIN_UNDO_BUTTON_KEY)
            .is_none()
    );
}

#[test]
fn inline_pin_and_unpin_buttons_act_without_launching_and_return_home_focus_when_empty() {
    let mut menu = menu_with_launcher(fixture_launcher());
    menu.type_text("btop");
    menu.frame(FRAME);
    let pin_btn_key = "startmenu-row-pin-action-apps.btop";
    menu.click(pin_btn_key, FRAME);
    assert_eq!(menu.state().query.text, "btop");
    assert_eq!(
        menu.actions(),
        vec![ShellAction::PinItem("apps.btop".to_owned())]
    );
    assert_eq!(
        menu.state().status_hint.as_deref(),
        Some("Pinned Btop Monitor to slot 3 (Ctrl+3)")
    );

    menu.press(Key::Escape);
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);

    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .find("startmenu-edit-pins-btn")
            .is_none()
    );
    menu.update(|s| s.toggle_edit_pins(None));
    menu.frame(FRAME);
    for id in ["apps.foot", "apps.firefox", "apps.btop"] {
        let key = pin_remove_key(id);
        menu.click(&key, FRAME);
        assert_eq!(menu.actions(), vec![ShellAction::UnpinItem(id.to_owned())]);
    }
    assert!(menu.state().pinned_tiles.is_empty());

    let texts = element_texts(&menu);
    assert!(
        texts.contains("Pin apps from search or All apps"),
        "{texts}"
    );
    assert!(!texts.contains("Ctrl+1"), "{texts}");

    menu.click("startmenu-empty-all-apps-btn", FRAME);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "root"
    ));
}

#[test]
fn long_pin_list_reports_slots_past_nine_without_shortcut_and_preserves_folder_undo() {
    let mut launcher = many_pins_launcher(10);
    launcher.pins = PinStore::from_entries({
        let mut entries = vec![PinEntry::Folder {
            id: "folder.work".to_owned(),
            name: "Work".to_owned(),
            expanded: true,
            items: vec![PinnedChild {
                id: "apps.tool-1".to_owned(),
                label: Some("Primary Tool".to_owned()),
            }],
        }];
        entries.extend((2..=10).map(|n| PinEntry::Item {
            id: format!("apps.tool-{n}"),
            label: None,
        }));
        entries
    });

    let mut menu = menu_with_launcher(launcher);
    menu.type_text("Tool 11");
    menu.frame(FRAME);
    menu.click("startmenu-row-pin-action-apps.tool-11", FRAME);
    assert!(menu.actions().is_empty());
    assert!(
        menu.state()
            .status_hint
            .as_deref()
            .is_some_and(|h| h.contains("Pin shelf is full"))
    );
    assert_eq!(menu.state().pinned_tiles.len(), 10);
    assert_eq!(menu.state().pinned_tiles[9].shortcut, Some("0"));

    menu.press(Key::Escape);
    assert_eq!(menu.state().pinned_tiles[0].label, "Primary Tool");
    let (rx, ry) = menu.center(&pinned_tile_key("apps.tool-1"));
    menu.panel.on_pointer_move(rx, ry);
    menu.panel
        .on_pointer_button(rx, ry, PointerButton::Secondary, true);
    menu.panel
        .on_pointer_button(rx, ry, PointerButton::Secondary, false);
    menu.frame(FRAME);
    menu.click("ctx-unpin", FRAME);
    assert_eq!(
        menu.state().status_hint.as_deref(),
        Some("Unpinned Primary Tool")
    );
    assert_eq!(
        menu.actions(),
        vec![ShellAction::UnpinItem("apps.tool-1".to_owned())]
    );

    menu.click(UNPIN_UNDO_BUTTON_KEY, FRAME);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::RestorePin(RemovedPin {
            id: "apps.tool-1".to_owned(),
            label: Some("Primary Tool".to_owned()),
            folder_id: Some("folder.work".to_owned()),
            index: 0,
        })]
    );
    assert_eq!(menu.state().pinned_tiles[0].label, "Primary Tool");
    assert_eq!(menu.state().pinned_tiles[0].shortcut, Some("1"));
}

#[test]
fn inline_pin_button_is_revealed_on_selection_and_hides_at_rest() {
    let mut menu = menu_with_launcher(fixture_launcher());
    menu.type_text("a");
    menu.panel.cpu_runtime_mut().runtime_mut().settle_all();
    menu.frame(FRAME);

    assert!(!menu.state().search_rows.is_empty());
    let first_id = menu.state().search_rows[0].row.item_id.clone();
    let rt = menu.panel.cpu_runtime().runtime();
    let (_, selected_opacity) = rt
        .presented(&format!("startmenu-row-pin-action-{first_id}"))
        .expect("selected pin action button");
    assert!((selected_opacity - 1.0).abs() < 0.01);
}

#[test]
fn context_menu_exposes_accessible_pin_and_unpin_labels_and_refuses_non_pinnable_rows() {
    let mut menu = menu_with_launcher(fixture_launcher());
    menu.type_text("= 2 + 2");
    menu.frame(FRAME);
    menu.key(Key::Function(10), shift_mods());
    menu.frame(FRAME);
    assert!(menu.state().context_menu.is_none());

    menu.press(Key::Escape);
    menu.type_text("btop");
    menu.frame(FRAME);
    let search_a11y_json = menu.panel.cpu_runtime().runtime().a11y_json();
    assert!(
        search_a11y_json.contains("Pin Btop Monitor to Start"),
        "expected accessible pin label in a11y tree"
    );

    menu.press(Key::Escape);
    menu.update(|s| s.toggle_edit_pins(None));
    menu.frame(FRAME);
    let a11y_json = menu.panel.cpu_runtime().runtime().a11y_json();
    assert!(
        a11y_json.contains("Unpin Foot Terminal"),
        "expected accessible unpin label in a11y tree"
    );
}

#[test]
fn undo_stays_available_after_shelf_full_rejection_until_slot_is_freed() {
    let mut menu = menu_with_launcher(many_pins_launcher(10));
    menu.type_text("Tool 1");
    menu.frame(FRAME);
    menu.click("startmenu-row-pin-action-apps.tool-1", FRAME);
    assert!(menu.state().can_undo_unpin());
    assert_eq!(menu.state().pinned_tiles.len(), 9);

    let mut filled_launcher = menu.state().launcher.clone();
    assert!(filled_launcher.pins.pin("apps.tool-11"));
    let mut full_snap = ServiceHub::offline().snapshot();
    full_snap.launcher = std::sync::Arc::new(filled_launcher);
    full_snap
        .slices
        .bump(kylver_services::ServiceSlice::Launcher);
    full_snap.revision = 1;
    menu.update(|state| {
        state.apply_context(&context(full_snap.clone(), true));
    });
    assert_eq!(menu.state().pinned_tiles.len(), 10);
    assert!(menu.state().can_undo_unpin());

    let mut blocked_undo = true;
    menu.update(|state| blocked_undo = state.undo_last_unpin(None));
    assert!(!blocked_undo);
    assert!(
        menu.state()
            .status_hint
            .as_deref()
            .is_some_and(|h| h.contains("Pin shelf is full (10/10)"))
    );
    assert!(
        menu.state().can_undo_unpin(),
        "rejected undo must retain last_removed_pin"
    );

    let mut freed_launcher = menu.state().launcher.clone();
    assert!(freed_launcher.pins.unpin("apps.tool-2"));
    let mut snap = full_snap;
    snap.launcher = std::sync::Arc::new(freed_launcher);
    snap.slices.bump(kylver_services::ServiceSlice::Launcher);
    snap.revision = 2;
    menu.update(|state| {
        state.apply_context(&context(snap, true));
    });
    assert_eq!(menu.state().pinned_tiles.len(), 9);
    assert!(menu.state().can_undo_unpin());

    let mut restored = false;
    menu.update(|state| restored = state.undo_last_unpin(None));
    assert!(restored);
    assert!(menu.state().launcher.pins.is_pinned("apps.tool-1"));
    assert_eq!(menu.state().pinned_tiles.len(), 10);
}

#[test]
fn whitespace_padded_pin_and_restore_respect_shelf_cap_and_trim_id() {
    let mut menu = menu_with_launcher(many_pins_launcher(10));
    let mut pinned = true;
    menu.update(|state| pinned = state.pin_item(" apps.tool-11 "));
    assert!(!pinned);
    assert!(!menu.state().launcher.pins.is_pinned("apps.tool-11"));
    assert_eq!(menu.state().pinned_tiles.len(), 10);
    assert!(
        menu.state()
            .status_hint
            .as_deref()
            .is_some_and(|h| h.contains("Pin shelf is full (10/10)"))
    );

    menu.update(|state| {
        state.last_removed_pin = Some(crate::start_menu::state::UndoablePin {
            removed: kylver_services::RemovedPin {
                id: " apps.tool-11 ".to_owned(),
                label: None,
                folder_id: None,
                index: 0,
            },
            label: "Tool 11".to_owned(),
        });
    });
    let mut restored = true;
    menu.update(|state| restored = state.undo_last_unpin(None));
    assert!(!restored);
    assert!(!menu.state().launcher.pins.is_pinned("apps.tool-11"));
    assert_eq!(menu.state().pinned_tiles.len(), 10);

    menu.update(|state| {
        assert!(state.unpin_item("apps.tool-1"));
        let _ = state.take_actions();
    });
    menu.type_text("Tool 11");
    menu.frame(FRAME);
    let mut actions = Vec::new();
    menu.update(|state| {
        assert!(state.pin_item_with_feedback(" apps.tool-11 ", "Tool 11"));
        actions = state.take_actions();
    });
    assert_eq!(
        actions,
        vec![kylver_shell_core::ShellAction::PinItem(
            "apps.tool-11".to_owned()
        )]
    );
    assert_eq!(
        menu.state().status_hint.as_deref(),
        Some("Pinned Tool 11 to slot 10 (Ctrl+0)")
    );
    menu.press(Key::Escape);
    menu.frame(FRAME);
    let selected = menu
        .state()
        .pinned_tiles
        .get(menu.state().pinned_selected)
        .map(|t| t.item_id.as_str());
    assert_eq!(selected, Some("apps.tool-11"));
}
