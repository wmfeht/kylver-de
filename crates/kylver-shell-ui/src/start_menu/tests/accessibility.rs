// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_services::ServiceSlice;
use kylver_tokens::{SemanticTokens, kylver_light};
use rune::rune_a11y::{Live, Node, NodeId, Role, TreeUpdate};

use super::*;

struct A11ySnapshot {
    tree: TreeUpdate,
}

impl A11ySnapshot {
    fn capture(menu: &mut MenuPanel) -> Self {
        menu.panel.cpu_runtime_mut().runtime_mut().settle_all();
        menu.frame(FRAME);
        Self {
            tree: menu.panel.cpu_runtime().runtime().accessibility_tree(),
        }
    }

    fn node(&self, id: NodeId) -> Option<&Node> {
        self.tree
            .nodes
            .iter()
            .find(|(nid, _)| *nid == id)
            .map(|(_, node)| node)
    }

    fn by_key(&self, key: &str) -> &Node {
        self.find_by_key(key)
            .unwrap_or_else(|| panic!("missing a11y node with key `{key}`"))
    }

    fn find_by_key(&self, key: &str) -> Option<&Node> {
        self.tree
            .nodes
            .iter()
            .find(|(_, node)| node.author_id() == Some(key))
            .map(|(_, node)| node)
    }

    fn key_of(&self, id: NodeId) -> Option<&str> {
        self.node(id).and_then(Node::author_id)
    }

    fn focused_key(&self) -> Option<&str> {
        self.key_of(self.tree.focus)
    }

    fn active_descendant_key(&self, key: &str) -> Option<&str> {
        let id = self.by_key(key).active_descendant()?;
        self.key_of(id)
    }

    fn controls_keys(&self, key: &str) -> Vec<&str> {
        self.by_key(key)
            .controls()
            .iter()
            .filter_map(|id| self.key_of(*id))
            .collect()
    }

    fn selected_option_keys(&self) -> Vec<&str> {
        self.tree
            .nodes
            .iter()
            .filter(|(_, node)| {
                node.role() == Role::ListBoxOption && node.is_selected() == Some(true)
            })
            .filter_map(|(_, node)| node.author_id())
            .collect()
    }
}

fn a11y_menu() -> MenuPanel {
    let mut menu = MenuPanel::default_visible();
    menu.panel.on_keyboard_enter();
    menu.frame(FRAME);
    menu
}

fn assert_active_matches(snap: &A11ySnapshot, option_key: &str, listbox_key: &str) {
    assert_eq!(snap.focused_key(), Some(QUERY_FIELD_KEY));
    assert_eq!(
        snap.active_descendant_key(QUERY_FIELD_KEY),
        Some(option_key)
    );
    assert_eq!(snap.controls_keys(QUERY_FIELD_KEY), vec![listbox_key]);
    assert_eq!(snap.selected_option_keys(), vec![option_key]);
}

fn assert_position(
    snap: &A11ySnapshot,
    (listbox_key, option_key): (&str, &str),
    (one_based_pos, size): (usize, usize),
) {
    assert_eq!(
        snap.by_key(option_key).position_in_set(),
        Some(one_based_pos - 1)
    );
    assert_eq!(snap.by_key(listbox_key).size_of_set(), Some(size));
}

fn assert_count_status(snap: &A11ySnapshot, expected: &str) {
    let node = snap.by_key("startmenu-result-count");
    assert_eq!(node.role(), Role::Status);
    assert_eq!(node.live(), Some(Live::Polite));
    assert_eq!(node.label(), Some(expected));
}

fn assert_action_menu_roundtrip(menu: &mut MenuPanel) {
    menu.key(
        Key::Function(10),
        Mods {
            shift: true,
            ..Mods::default()
        },
    );
    let action_menu = A11ySnapshot::capture(menu);
    assert_eq!(action_menu.focused_key(), Some("ctx-pin"));
    assert!(action_menu.find_by_key(QUERY_FIELD_KEY).is_none());
    assert_eq!(menu.state().active_option_key(), None);
    assert_eq!(menu.state().active_listbox_key(), None);

    menu.press(Key::Escape);
    let after_menu = A11ySnapshot::capture(menu);
    assert_active_matches(&after_menu, &row_element_key(0), LIST_VIEWPORT_KEY);
}

#[test]
fn home_pinned_query_result_action_menu_and_back_preserve_a11y_contract() {
    let mut menu = a11y_menu();

    let home = A11ySnapshot::capture(&mut menu);
    let menu_len = menu.state().tree_rows.len();
    assert_active_matches(&home, &tree_row_key("apps"), MENU_VIEWPORT_KEY);
    assert_position(
        &home,
        (MENU_VIEWPORT_KEY, &tree_row_key("apps")),
        (1, menu_len),
    );
    assert_eq!(
        home.by_key(QUERY_FIELD_KEY).description(),
        Some("Browse menu pane. Tab switches to Pinned")
    );
    assert_count_status(&home, &format!("{menu_len} items"));

    menu.press(Key::Tab);
    let pinned = A11ySnapshot::capture(&mut menu);
    let pinned_len = menu.state().pinned_tiles.len();
    assert_active_matches(&pinned, &pinned_tile_key("apps.foot"), PINNED_VIEWPORT_KEY);
    assert_position(
        &pinned,
        (PINNED_VIEWPORT_KEY, &pinned_tile_key("apps.foot")),
        (1, pinned_len),
    );
    assert_eq!(
        pinned.by_key(QUERY_FIELD_KEY).description(),
        Some("Pinned pane. Tab switches to Browse menu")
    );

    menu.type_text("btop");
    let search = A11ySnapshot::capture(&mut menu);
    assert_eq!(menu.state().search_rows.len(), 1);
    assert_active_matches(&search, &row_element_key(0), LIST_VIEWPORT_KEY);
    assert_position(&search, (LIST_VIEWPORT_KEY, &row_element_key(0)), (1, 1));
    assert_eq!(
        search.by_key(QUERY_FIELD_KEY).description(),
        Some("Search results. Tab and Shift+Tab step through results")
    );
    assert_count_status(&search, "1 match");
    assert_eq!(
        search.by_key(&row_element_key(0)).label(),
        Some("Launch Btop Monitor")
    );

    assert_action_menu_roundtrip(&mut menu);

    menu.press(Key::Escape);
    let back_to_pinned = A11ySnapshot::capture(&mut menu);
    assert_active_matches(
        &back_to_pinned,
        &pinned_tile_key("apps.foot"),
        PINNED_VIEWPORT_KEY,
    );

    menu.type_text("btop");
    menu.press(Key::Enter);
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::LaunchApp {
                program: "btop".to_owned(),
                args: vec!["--utf-force".to_owned()],
                terminal: true,
            },
            ShellAction::HideLauncher,
        ]
    );
}

#[test]
fn recent_folder_exposes_expanded_state_and_updates_positions() {
    let mut menu = a11y_menu();
    let recent_idx = menu
        .state()
        .tree_rows
        .iter()
        .position(|r| r.item_id == RECENT_FOLDER_ID)
        .expect("Recent Files row");
    menu.update(|s| s.select_tree_row(recent_idx));

    let collapsed = A11ySnapshot::capture(&mut menu);
    let collapsed_len = menu.state().tree_rows.len();
    let recent_key = tree_row_key(RECENT_FOLDER_ID);
    assert_active_matches(&collapsed, &recent_key, MENU_VIEWPORT_KEY);
    assert_eq!(collapsed.by_key(&recent_key).is_expanded(), Some(false));
    assert_position(
        &collapsed,
        (MENU_VIEWPORT_KEY, &recent_key),
        (recent_idx + 1, collapsed_len),
    );

    menu.press(Key::Enter);
    let expanded = A11ySnapshot::capture(&mut menu);
    let expanded_len = menu.state().tree_rows.len();
    assert!(expanded_len > collapsed_len);
    assert_active_matches(&expanded, &recent_key, MENU_VIEWPORT_KEY);
    assert_eq!(expanded.by_key(&recent_key).is_expanded(), Some(true));
    assert_eq!(
        expanded.by_key("startmenu-result-count").label(),
        Some(format!("{expanded_len} items").as_str())
    );

    menu.press(Key::Backspace);
    let recollapsed = A11ySnapshot::capture(&mut menu);
    assert_eq!(recollapsed.by_key(&recent_key).is_expanded(), Some(false));
    assert_eq!(
        recollapsed.by_key("startmenu-result-count").label(),
        Some(format!("{collapsed_len} items").as_str())
    );
}

#[test]
fn empty_results_command_mode_and_empty_pins_expose_polite_status_and_tab_help() {
    let mut menu = a11y_menu();

    menu.type_text("zzznomatch");
    let empty = A11ySnapshot::capture(&mut menu);
    assert_eq!(empty.focused_key(), Some(QUERY_FIELD_KEY));
    assert_eq!(empty.active_descendant_key(QUERY_FIELD_KEY), None);
    assert!(empty.controls_keys(QUERY_FIELD_KEY).is_empty());
    let empty_count = empty.by_key("startmenu-result-count");
    assert_eq!(empty_count.role(), Role::Status);
    assert_eq!(empty_count.live(), Some(Live::Polite));
    assert_eq!(empty_count.label(), Some("0 matches"));
    let has_empty_status = empty.tree.nodes.iter().any(|(_, node)| {
        node.role() == Role::Status
            && node.live() == Some(Live::Polite)
            && node.label().is_some_and(|l| l.contains("No matching apps"))
    });
    assert!(
        has_empty_status,
        "expected polite empty-results status node"
    );

    menu.press(Key::Escape);
    menu.type_text("> foot");
    let cmd = A11ySnapshot::capture(&mut menu);
    assert_eq!(
        cmd.by_key(QUERY_FIELD_KEY).description(),
        Some(
            "Run a program mode. Enter launches directly with arguments; Shift+Enter runs in terminal; Tab inserts a completion without running; Shift+Tab steps back"
        )
    );
    assert_active_matches(&cmd, &row_element_key(0), LIST_VIEWPORT_KEY);

    let mut launcher = fixture_launcher();
    launcher.pins = PinStore::default();
    let mut no_pins = MenuPanel::visible(StartMenuState::new(
        KylverLook::default(),
        launcher,
        default_test_config(),
    ));
    no_pins.panel.on_keyboard_enter();
    let no_pins_snap = A11ySnapshot::capture(&mut no_pins);
    assert_eq!(
        no_pins_snap.by_key(QUERY_FIELD_KEY).description(),
        Some("Browse menu pane. Arrow keys navigate items")
    );
}

#[test]
fn calculator_row_and_scoped_empty_search_expose_position_and_status() {
    let mut menu = a11y_menu();
    menu.type_text("=2+2");
    let calc = A11ySnapshot::capture(&mut menu);
    assert_active_matches(&calc, &row_element_key(0), LIST_VIEWPORT_KEY);
    assert_position(&calc, (LIST_VIEWPORT_KEY, &row_element_key(0)), (1, 1));

    let _ = menu.command("show", "windows");
    menu.frame(FRAME);
    menu.type_text("zzznomatch");
    let scoped = A11ySnapshot::capture(&mut menu);
    assert_eq!(scoped.active_descendant_key(QUERY_FIELD_KEY), None);
    assert!(scoped.controls_keys(QUERY_FIELD_KEY).is_empty());
    let btn = scoped.by_key("startmenu-search-everywhere-btn");
    assert_eq!(btn.role(), Role::Button);
    assert_eq!(btn.label(), Some("Search everywhere"));
    let scoped_status = scoped.tree.nodes.iter().any(|(_, node)| {
        node.role() == Role::Status
            && node.live() == Some(Live::Polite)
            && node
                .label()
                .is_some_and(|l| l.contains("No matches in Open Windows"))
    });
    assert!(scoped_status, "expected polite scoped empty status node");
}

#[test]
fn active_descendant_survives_refresh_and_ime_composition_is_unintercepted() {
    let mut menu = a11y_menu();
    menu.type_text("firefox");
    let before = A11ySnapshot::capture(&mut menu);
    assert_active_matches(&before, &row_element_key(0), LIST_VIEWPORT_KEY);

    let mut refreshed = fixture_launcher();
    refreshed.open_windows.push(OpenWindowEntry {
        window_id: 99,
        app_id: "foot".to_owned(),
        title: "Build Log".to_owned(),
        workspace_id: 3,
        focused: false,
        floating: false,
        fullscreen: false,
    });
    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.config.launcher = default_test_config();
    snap.launcher = Arc::new(refreshed);
    snap.slices.bump(ServiceSlice::Launcher);
    snap.slices.bump(ServiceSlice::Compositor);
    menu.panel.on_context(&context(snap, true));

    let after = A11ySnapshot::capture(&mut menu);
    assert_active_matches(&after, &row_element_key(0), LIST_VIEWPORT_KEY);

    menu.panel.on_ime_preedit(Some("fi".to_owned()), 0, 2);
    menu.frame(FRAME);
    assert!(menu.state().query.is_composing());
    let preedit_key = KeyEvent {
        key: Key::Tab,
        mods: Mods::default(),
    };
    let mut handled = true;
    menu.panel.cpu_runtime_mut().update_state(|s, tx| {
        handled = s.handle_key(&preedit_key, tx);
        false
    });
    assert!(!handled, "IME composition must not be intercepted");
    menu.panel.on_ime_preedit(None, 0, 0);
    menu.frame(FRAME);
    assert!(!menu.state().query.is_composing());
}

#[test]
fn active_row_and_secondary_controls_are_exposed_in_dark_and_light_themes() {
    for tokens in [SemanticTokens::dark_default(), kylver_light()] {
        let mut state = fixture_state();
        state.look = KylverLook::from_tokens(&tokens);
        let mut menu = MenuPanel::visible(state);
        menu.panel.on_keyboard_enter();

        let snap = A11ySnapshot::capture(&mut menu);
        assert_active_matches(&snap, &tree_row_key("apps"), MENU_VIEWPORT_KEY);
        assert_eq!(snap.by_key(LOCK_BUTTON_KEY).role(), Role::Button);
        assert_eq!(snap.by_key(LOCK_BUTTON_KEY).label(), Some("Lock"));

        menu.type_text("btop");
        let search = A11ySnapshot::capture(&mut menu);
        assert_active_matches(&search, &row_element_key(0), LIST_VIEWPORT_KEY);
        assert_eq!(search.by_key("startmenu-clear-btn").role(), Role::Button);
        assert_eq!(
            search.by_key("startmenu-clear-btn").label(),
            Some("Clear search")
        );
    }
}
