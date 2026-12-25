// SPDX-License-Identifier: MIT

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kylver_protocol::automation::ControlState;
use kylver_services::launcher::{
    LauncherActionKind, MenuKind, PinEntry, PinStore, ProviderRegistry, RowSection, SearchContext,
    SearchProvider,
};

use super::*;

fn window_entry(window_id: u64, title: &str) -> OpenWindowEntry {
    OpenWindowEntry {
        window_id,
        app_id: "foot".to_owned(),
        title: title.to_owned(),
        workspace_id: 1,
        focused: false,
        floating: false,
        fullscreen: false,
    }
}

fn push_snapshot(menu: &mut MenuPanel, launcher: LauncherSnapshot) {
    static REV: AtomicU64 = AtomicU64::new(1);
    let rev = REV.fetch_add(1, Ordering::Relaxed);
    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.config.launcher = default_test_config();
    snap.launcher = Arc::new(launcher);
    for _ in 0..=rev {
        snap.slices.bump(ServiceSlice::Launcher);
        snap.slices.bump(ServiceSlice::Compositor);
    }
    let ctx = context(snap, menu.state().visible);
    menu.panel.on_context(&ctx);
    menu.panel.cpu_runtime_mut().runtime_mut().settle_all();
    menu.frame(FRAME);
}

fn report_launcher(windows: Vec<OpenWindowEntry>) -> LauncherSnapshot {
    let mut launcher = fixture_launcher();
    launcher.open_windows = windows;
    launcher
}

fn report_windows() -> Vec<OpenWindowEntry> {
    vec![
        window_entry(101, "Report 1"),
        window_entry(102, "Report 2"),
        window_entry(103, "Report 3"),
        window_entry(104, "Report 4"),
        window_entry(105, "Report 5"),
    ]
}

fn start_menu_with_launcher(launcher: LauncherSnapshot) -> MenuPanel {
    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.config.launcher = default_test_config();
    snap.launcher = Arc::new(launcher);
    let state = StartMenuState::from_snapshot(&snap);
    let mut menu = MenuPanel::visible(state);
    menu.panel.on_keyboard_enter();
    menu
}

#[track_caller]
fn selected_nodes_bounds(menu: &mut MenuPanel) -> Vec<[f64; 4]> {
    menu.panel.cpu_runtime_mut().runtime_mut().settle_all();
    menu.panel.observe_next_frame(1);
    menu.frame(FRAME);
    let runtime = menu.panel.cpu_runtime();
    let tree = menu
        .panel
        .panel_tree(1, runtime.frame_seq())
        .expect("launcher observation");
    tree.nodes
        .iter()
        .filter(|node| node.states.contains(&ControlState::Selected))
        .map(|node| node.bounds_logical)
        .collect()
}

#[track_caller]
fn assert_selected_key_matches_a11y(menu: &mut MenuPanel, key: &str) {
    let selected = selected_nodes_bounds(menu);
    assert_eq!(selected.len(), 1, "expected exactly one selected node");
    let (bounds, _) = menu
        .panel
        .cpu_runtime()
        .runtime()
        .presented(key)
        .expect("selected element presented");
    assert_eq!(selected[0], bounds.map(f64::from));
}

#[track_caller]
fn assert_no_selected_a11y(menu: &mut MenuPanel) {
    let selected = selected_nodes_bounds(menu);
    assert!(
        selected.is_empty(),
        "expected no selected nodes after target disappeared, got {selected:?}"
    );
}

#[track_caller]
fn assert_inside_viewport(menu: &MenuPanel, viewport_key: &str, item_key: &str) {
    let rt = menu.panel.cpu_runtime().runtime();
    let (vp, _) = rt.presented(viewport_key).expect("viewport presented");
    let (item, _) = rt.presented(item_key).expect("item presented");
    assert!(
        item[1] >= vp[1] - 0.5 && item[1] + item[3] <= vp[1] + vp[3] + 0.5,
        "selected item {item_key} ({item:?}) outside viewport {viewport_key} ({vp:?})"
    );
}

fn selected_item_id(menu: &MenuPanel) -> &str {
    &menu
        .state()
        .selected_search_row()
        .expect("expected selected search row")
        .row
        .item_id
}

fn rename_window(windows: &mut [OpenWindowEntry], window_id: u64, title: &str) {
    windows
        .iter_mut()
        .find(|w| w.window_id == window_id)
        .expect("window present")
        .title = title.to_owned();
}

fn find_search_index(menu: &MenuPanel, item_id: &str) -> usize {
    menu.state()
        .search_rows
        .iter()
        .position(|entry| entry.row.item_id == item_id)
        .unwrap_or_else(|| panic!("missing search row {item_id}"))
}

fn app_launcher_with(extra: Vec<DesktopApp>) -> LauncherSnapshot {
    let mut apps = fixture_apps();
    apps.extend(extra);
    let menu_tree = build_kylver_menu_tree(&apps, kylver_services::bundled_preset_names());
    let pins = PinStore::from_ids([
        "apps.foot".to_owned(),
        "apps.firefox".to_owned(),
        "apps.btop".to_owned(),
    ]);
    LauncherSnapshot {
        apps,
        open_windows: report_windows(),
        pins,
        menu_tree,
        ..LauncherSnapshot::default()
    }
}

fn renamed_pin_launcher(ids_and_labels: &[(&str, &str)]) -> LauncherSnapshot {
    let mut launcher = app_launcher_with(Vec::new());
    launcher.pins = PinStore::from_entries(
        ids_and_labels
            .iter()
            .map(|(id, label)| PinEntry::Item {
                id: (*id).to_owned(),
                label: Some((*label).to_owned()),
            })
            .collect(),
    );
    launcher
}

#[test]
fn window_search_preserves_selected_id_across_shifts_and_renames() {
    let mut menu = start_menu_with_launcher(report_launcher(report_windows()));
    menu.type_text("report");
    menu.press(Key::Down);
    assert_eq!(menu.state().search_selected, 1);
    assert_eq!(selected_item_id(&menu), "window.102");
    assert_selected_key_matches_a11y(&mut menu, &row_element_key(1));

    let mut removed_above = report_windows();
    removed_above.retain(|w| w.window_id != 101);
    push_snapshot(&mut menu, report_launcher(removed_above));
    assert_eq!(menu.state().search_selected, 0);
    assert_eq!(selected_item_id(&menu), "window.102");
    assert_selected_key_matches_a11y(&mut menu, &row_element_key(0));

    let mut inserted_above = report_windows();
    inserted_above.retain(|w| w.window_id != 101);
    inserted_above.insert(0, window_entry(100, "Report 0"));
    push_snapshot(&mut menu, report_launcher(inserted_above));
    assert_eq!(menu.state().search_selected, 1);
    assert_eq!(selected_item_id(&menu), "window.102");
    assert_selected_key_matches_a11y(&mut menu, &row_element_key(1));

    let mut renamed_above = report_windows();
    renamed_above.retain(|w| w.window_id != 101);
    renamed_above.insert(0, window_entry(100, "Report 0"));
    rename_window(&mut renamed_above, 105, "Report");
    rename_window(&mut renamed_above, 102, "Report 2 Renamed");
    push_snapshot(&mut menu, report_launcher(renamed_above));
    let expected_idx = find_search_index(&menu, "window.102");
    assert_eq!(expected_idx, 2);
    assert_eq!(menu.state().search_selected, expected_idx);
    assert_selected_key_matches_a11y(&mut menu, &row_element_key(expected_idx));

    menu.press(Key::Enter);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::FocusWindow(102), ShellAction::HideLauncher]
    );
}

#[test]
fn removing_selected_window_announces_requires_choice_and_query_edit_reselects() {
    let mut menu = start_menu_with_launcher(report_launcher(report_windows()));
    menu.type_text("report");
    menu.press(Key::Down);
    assert_eq!(selected_item_id(&menu), "window.102");

    let mut without_selected = report_windows();
    without_selected.retain(|w| w.window_id != 102);
    push_snapshot(&mut menu, report_launcher(without_selected.clone()));

    assert!(menu.state().active_selection_invalidated());
    assert!(menu.state().selected_search_row().is_none());
    let hint = menu.state().status_hint.clone().expect("announcement hint");
    assert!(hint.contains("Report 2") && hint.contains("no longer available"));
    let a11y = menu.panel.cpu_runtime().runtime().a11y_json();
    assert!(a11y.contains("no longer available"));
    assert!(a11y.contains("status"));
    assert_no_selected_a11y(&mut menu);

    menu.press(Key::Enter);
    assert!(menu.actions().is_empty());
    assert!(menu.state().visible);
    assert_eq!(menu.state().status_hint.as_deref(), Some(hint.as_str()));

    let mut returning = without_selected;
    returning.push(window_entry(102, "Report 2"));
    push_snapshot(&mut menu, report_launcher(returning));
    assert!(menu.state().active_selection_invalidated());
    menu.press(Key::Enter);
    assert!(menu.actions().is_empty());

    menu.press(Key::Down);
    assert!(!menu.state().active_selection_invalidated());
    assert!(menu.state().status_hint.is_none());
    assert_eq!(menu.state().search_selected, 0);
    assert_selected_key_matches_a11y(&mut menu, &row_element_key(0));

    let mut without_first = report_windows();
    without_first.retain(|w| w.window_id != 101);
    push_snapshot(&mut menu, report_launcher(without_first));
    assert!(menu.state().active_selection_invalidated());
    menu.press(Key::Enter);
    assert!(menu.actions().is_empty());

    menu.press(Key::Backspace);
    assert!(!menu.state().active_selection_invalidated());
    assert_eq!(menu.state().search_selected, 0);
    assert_eq!(selected_item_id(&menu), "window.102");
    assert_selected_key_matches_a11y(&mut menu, &row_element_key(0));
    menu.press(Key::Enter);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::FocusWindow(102), ShellAction::HideLauncher]
    );
}

#[test]
fn surviving_window_selection_scrolls_into_view_after_insertions_and_removals() {
    let initial: Vec<OpenWindowEntry> = (1..=20)
        .map(|i| window_entry(100 + i, &format!("Report {i:02}")))
        .collect();
    let mut menu = start_menu_with_launcher(report_launcher(initial));
    menu.type_text("report");
    for _ in 0..14 {
        menu.press(Key::Down);
    }
    assert_eq!(selected_item_id(&menu), "window.115");
    let idx = menu.state().search_selected;
    assert_inside_viewport(&menu, LIST_VIEWPORT_KEY, &row_element_key(idx));

    let mut inserted: Vec<OpenWindowEntry> = (1..=8)
        .map(|i| window_entry(200 + i, &format!("Report 00{i}")))
        .collect();
    inserted.extend((1..=20).map(|i| window_entry(100 + i, &format!("Report {i:02}"))));
    push_snapshot(&mut menu, report_launcher(inserted));
    let new_idx = menu.state().search_selected;
    assert_eq!(new_idx, 22);
    assert_eq!(selected_item_id(&menu), "window.115");
    assert_selected_key_matches_a11y(&mut menu, &row_element_key(new_idx));
    assert_inside_viewport(&menu, LIST_VIEWPORT_KEY, &row_element_key(new_idx));

    let shrunk: Vec<OpenWindowEntry> = (13..=20)
        .map(|i| window_entry(100 + i, &format!("Report {i:02}")))
        .collect();
    push_snapshot(&mut menu, report_launcher(shrunk));
    let final_idx = menu.state().search_selected;
    assert_eq!(final_idx, 2);
    assert_eq!(selected_item_id(&menu), "window.115");
    assert_selected_key_matches_a11y(&mut menu, &row_element_key(final_idx));
    assert_inside_viewport(&menu, LIST_VIEWPORT_KEY, &row_element_key(final_idx));
    menu.press(Key::Enter);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::FocusWindow(115), ShellAction::HideLauncher]
    );
}

struct DuplicateIdProvider {
    id: &'static str,
    window_id: u64,
    label: &'static str,
    score: i64,
}

impl SearchProvider for DuplicateIdProvider {
    fn id(&self) -> &str {
        self.id
    }

    fn priority(&self) -> u16 {
        40
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        ctx.trimmed_query == "dup"
    }

    fn query(&self, _ctx: &SearchContext<'_>) -> Vec<kylver_services::launcher::DisplayRow> {
        vec![kylver_services::launcher::DisplayRow {
            provider_id: String::new(),
            item_id: "shared.id".to_owned(),
            kind: MenuKind::Window,
            badge: AppBadge::None,
            icon: "app-window".to_owned(),
            app_icon: String::new(),
            icon_path: None,
            app_id: "foot".to_owned(),
            label: self.label.to_owned(),
            target: String::new(),
            detail: String::new(),
            path: String::new(),
            child_count: 0,
            action_kind: LauncherActionKind::FocusWindow {
                window_id: self.window_id,
            },
            pinned: false,
            score: self.score,
            section: RowSection::Windows,
        }]
    }
}

#[test]
fn selection_distinguishes_identical_item_ids_by_provider_id() {
    let mut registry = ProviderRegistry::new();
    registry.register(Arc::new(DuplicateIdProvider {
        id: "ext.alpha",
        window_id: 901,
        label: "Alpha",
        score: 10,
    }));
    registry.register(Arc::new(DuplicateIdProvider {
        id: "ext.beta",
        window_id: 902,
        label: "Beta",
        score: 20,
    }));
    let state = fixture_state().with_provider_registry(registry);
    let mut menu = MenuPanel::visible(state);
    menu.panel.on_keyboard_enter();
    menu.type_text("dup");
    menu.press(Key::Down);
    assert_eq!(
        menu.state()
            .selected_search_row()
            .expect("expected selected search row")
            .row
            .provider_id,
        "ext.beta"
    );

    let mut only_alpha = ProviderRegistry::new();
    only_alpha.register(Arc::new(DuplicateIdProvider {
        id: "ext.alpha",
        window_id: 901,
        label: "Alpha",
        score: 10,
    }));
    menu.update(|s| s.set_provider_registry(only_alpha));
    menu.frame(FRAME);

    assert!(menu.state().active_selection_invalidated());
    assert!(menu.state().selected_search_row().is_none());
    assert!(
        menu.state()
            .status_hint
            .as_deref()
            .is_some_and(|h| h.contains("Beta"))
    );
    assert_no_selected_a11y(&mut menu);
    menu.press(Key::Enter);
    assert!(menu.actions().is_empty());
}

#[test]
fn pinned_list_preserves_and_invalidates_selection_across_pin_updates() {
    let mut menu = start_menu_with_launcher(app_launcher_with(Vec::new()));
    menu.press(Key::Tab);
    menu.press(Key::Down);
    assert_eq!(menu.state().pinned_selected, 1);
    assert_eq!(
        menu.state().pinned_tiles[menu.state().pinned_selected].item_id,
        "apps.firefox"
    );
    assert_selected_key_matches_a11y(&mut menu, &pinned_tile_key("apps.firefox"));

    let mut inserted = app_launcher_with(Vec::new());
    inserted.pins = PinStore::from_ids([
        "apps.custom-app".to_owned(),
        "apps.foot".to_owned(),
        "apps.firefox".to_owned(),
        "apps.btop".to_owned(),
    ]);
    push_snapshot(&mut menu, inserted);
    assert_eq!(menu.state().pinned_selected, 2);
    assert_selected_key_matches_a11y(&mut menu, &pinned_tile_key("apps.firefox"));

    let mut removed = app_launcher_with(Vec::new());
    removed.pins = PinStore::from_ids(["apps.firefox".to_owned(), "apps.btop".to_owned()]);
    push_snapshot(&mut menu, removed);
    assert_eq!(menu.state().pinned_selected, 0);
    assert_selected_key_matches_a11y(&mut menu, &pinned_tile_key("apps.firefox"));

    push_snapshot(
        &mut menu,
        renamed_pin_launcher(&[
            ("apps.foot", "Aaa Renamed Pin"),
            ("apps.firefox", "Firefox Pin"),
        ]),
    );
    assert_eq!(menu.state().pinned_selected, 1);
    assert_selected_key_matches_a11y(&mut menu, &pinned_tile_key("apps.firefox"));

    menu.press(Key::Enter);
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::LaunchApp {
                program: "firefox".to_owned(),
                args: vec!["--new-window".to_owned()],
                terminal: false,
            },
            ShellAction::HideLauncher,
        ]
    );
    menu.show();
    assert_eq!(menu.state().pinned_selected, 1);
    assert_eq!(
        menu.state().pinned_tiles[menu.state().pinned_selected].item_id,
        "apps.firefox"
    );

    let mut without_firefox = app_launcher_with(Vec::new());
    without_firefox.pins = PinStore::from_ids(["apps.foot".to_owned()]);
    push_snapshot(&mut menu, without_firefox);
    assert!(menu.state().active_selection_invalidated());
    assert!(menu.state().previewed_pin().is_none());
    assert_no_selected_a11y(&mut menu);
    menu.press(Key::Enter);
    assert!(menu.actions().is_empty());

    let mut empty_pins = app_launcher_with(Vec::new());
    empty_pins.pins = PinStore::default();
    menu.press(Key::Down);
    assert_eq!(menu.state().pinned_tiles[0].item_id, "apps.foot");
    push_snapshot(&mut menu, empty_pins);
    assert!(menu.state().active_selection_invalidated());
    menu.press(Key::Enter);
    assert!(menu.actions().is_empty());
}

#[test]
fn search_keeps_selected_app_when_pinned_status_changes_and_handles_app_updates() {
    let base_apps = vec![
        sample_app("alpha-tool", "Tool Alpha", "alpha-tool", &["tool"]),
        sample_app("beta-tool", "Tool Beta", "beta-tool", &["tool"]),
        sample_app("gamma-tool", "Tool Gamma", "gamma-tool", &["tool"]),
    ];
    let mut launcher = app_launcher_with(base_apps.clone());
    launcher.pins = PinStore::from_ids(["apps.beta-tool".to_owned()]);
    let mut menu = start_menu_with_launcher(launcher);
    menu.type_text("tool");
    assert_eq!(selected_item_id(&menu), "apps.beta-tool");

    let mut unpinned = app_launcher_with(base_apps.clone());
    unpinned.pins = PinStore::default();
    push_snapshot(&mut menu, unpinned);
    let idx = menu.state().search_selected;
    assert_eq!(selected_item_id(&menu), "apps.beta-tool");
    assert_selected_key_matches_a11y(&mut menu, &row_element_key(idx));

    let mut with_prefix = base_apps.clone();
    with_prefix.push(sample_app("aaa-tool", "Tool Aaa", "aaa-tool", &["tool"]));
    let mut inserted = app_launcher_with(with_prefix);
    inserted.pins = PinStore::default();
    push_snapshot(&mut menu, inserted);
    let idx = menu.state().search_selected;
    assert_eq!(selected_item_id(&menu), "apps.beta-tool");
    assert_selected_key_matches_a11y(&mut menu, &row_element_key(idx));

    let mut renamed = base_apps.clone();
    renamed[2].name = "Tool A0 Gamma".to_owned();
    let mut renamed_launcher = app_launcher_with(renamed);
    renamed_launcher.pins = PinStore::default();
    push_snapshot(&mut menu, renamed_launcher);
    let idx = menu.state().search_selected;
    assert_eq!(selected_item_id(&menu), "apps.beta-tool");
    assert_selected_key_matches_a11y(&mut menu, &row_element_key(idx));

    let mut removed_above = base_apps.clone();
    removed_above.retain(|a| a.id != "apps.alpha-tool");
    let mut removed_above_launcher = app_launcher_with(removed_above);
    removed_above_launcher.pins = PinStore::default();
    push_snapshot(&mut menu, removed_above_launcher);
    let idx = menu.state().search_selected;
    assert_eq!(selected_item_id(&menu), "apps.beta-tool");
    assert_selected_key_matches_a11y(&mut menu, &row_element_key(idx));

    menu.press(Key::Enter);
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::LaunchApp {
                program: "beta-tool".to_owned(),
                args: Vec::new(),
                terminal: false,
            },
            ShellAction::HideLauncher,
        ]
    );
}

#[test]
fn browse_apps_and_windows_preserve_selection_and_block_enter_when_removed() {
    let mut menu = start_menu_with_launcher(app_launcher_with(Vec::new()));
    let _ = menu.command("show", "apps");
    menu.frame(FRAME);
    menu.press(Key::Down);
    let original_id = menu.state().browse_rows[menu.state().browse_selected]
        .item_id
        .clone();
    assert_eq!(original_id, "apps.firefox");

    let mut added = app_launcher_with(vec![sample_app("aardvark", "Aardvark", "aardvark", &[])]);
    added.open_windows = report_windows();
    push_snapshot(&mut menu, added);
    let idx = menu.state().browse_selected;
    assert_eq!(menu.state().browse_rows[idx].item_id, original_id);
    assert_selected_key_matches_a11y(&mut menu, &row_element_key(idx));

    let mut removed = app_launcher_with(Vec::new());
    removed.apps.retain(|a| a.id != original_id);
    removed.menu_tree =
        build_kylver_menu_tree(&removed.apps, kylver_services::bundled_preset_names());
    push_snapshot(&mut menu, removed);
    assert!(menu.state().active_selection_invalidated());
    assert_no_selected_a11y(&mut menu);
    menu.press(Key::Enter);
    assert!(menu.actions().is_empty());

    let _ = menu.command("show", "windows");
    menu.frame(FRAME);
    menu.press(Key::Down);
    assert_eq!(
        menu.state().browse_rows[menu.state().browse_selected].item_id,
        "window.102"
    );
    let mut win_removed_above = report_windows();
    win_removed_above.retain(|w| w.window_id != 101);
    push_snapshot(&mut menu, report_launcher(win_removed_above));
    assert_eq!(menu.state().browse_selected, 0);
    assert_eq!(
        menu.state().browse_rows[menu.state().browse_selected].item_id,
        "window.102"
    );
    menu.press(Key::Enter);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::FocusWindow(102), ShellAction::HideLauncher]
    );
}

#[test]
fn escaping_search_restores_invalidated_underlying_pane_announcement() {
    let mut menu = start_menu_with_launcher(app_launcher_with(Vec::new()));
    menu.press(Key::Tab);
    menu.press(Key::Down);
    assert_eq!(
        menu.state().pinned_tiles[menu.state().pinned_selected].item_id,
        "apps.firefox"
    );

    menu.type_text("report");
    let mut without_firefox = app_launcher_with(Vec::new());
    without_firefox.pins = PinStore::from_ids(["apps.foot".to_owned(), "apps.btop".to_owned()]);
    push_snapshot(&mut menu, without_firefox);
    assert!(!menu.state().active_selection_invalidated());

    menu.press(Key::Escape);
    assert!(!menu.state().is_searching());
    assert!(menu.state().active_selection_invalidated());
    assert!(menu.state().previewed_pin().is_none());
    let hint = menu.state().status_hint.as_deref().expect("pin hint");
    assert!(hint.contains("Firefox") && hint.contains("no longer available"));
    assert_no_selected_a11y(&mut menu);
    menu.press(Key::Enter);
    assert!(menu.actions().is_empty());

    menu.press(Key::Down);
    assert!(!menu.state().active_selection_invalidated());
    assert_eq!(menu.state().pinned_tiles[0].item_id, "apps.foot");
    menu.type_text("report");
    let mut empty_pins = app_launcher_with(Vec::new());
    empty_pins.pins = PinStore::default();
    push_snapshot(&mut menu, empty_pins);
    menu.press(Key::Escape);
    assert!(menu.state().active_selection_invalidated());
    let hint = menu.state().status_hint.as_deref().expect("empty pin hint");
    assert!(hint.contains("Foot") && hint.contains("no longer available"));
    menu.press(Key::Enter);
    assert!(menu.actions().is_empty());

    let mut browse_menu = start_menu_with_launcher(app_launcher_with(Vec::new()));
    let _ = browse_menu.command("show", "apps");
    browse_menu.frame(FRAME);
    browse_menu.press(Key::Down);
    assert_eq!(
        browse_menu.state().browse_rows[browse_menu.state().browse_selected].item_id,
        "apps.firefox"
    );
    browse_menu.type_text("report");
    let mut without_firefox_app = app_launcher_with(Vec::new());
    without_firefox_app.apps.retain(|a| a.id != "apps.firefox");
    without_firefox_app.menu_tree = build_kylver_menu_tree(
        &without_firefox_app.apps,
        kylver_services::bundled_preset_names(),
    );
    push_snapshot(&mut browse_menu, without_firefox_app);
    browse_menu.press(Key::Escape);
    assert!(browse_menu.state().active_selection_invalidated());
    let hint = browse_menu
        .state()
        .status_hint
        .as_deref()
        .expect("browse hint");
    assert!(hint.contains("Firefox") && hint.contains("no longer available"));
    assert_no_selected_a11y(&mut browse_menu);
    browse_menu.press(Key::Enter);
    assert!(browse_menu.actions().is_empty());
}

#[test]
fn clearing_search_with_backspace_restores_invalidated_underlying_pane_announcement() {
    let mut menu = start_menu_with_launcher(app_launcher_with(Vec::new()));
    menu.press(Key::Tab);
    menu.press(Key::Down);
    assert_eq!(
        menu.state().pinned_tiles[menu.state().pinned_selected].item_id,
        "apps.firefox"
    );

    menu.type_text("r");
    let mut without_firefox = app_launcher_with(Vec::new());
    without_firefox.pins = PinStore::from_ids(["apps.foot".to_owned(), "apps.btop".to_owned()]);
    push_snapshot(&mut menu, without_firefox);

    menu.press(Key::Backspace);
    assert!(!menu.state().is_searching());
    assert!(menu.state().active_selection_invalidated());
    let hint = menu.state().status_hint.as_deref().expect("pin hint");
    assert!(hint.contains("Firefox") && hint.contains("no longer available"));
    menu.press(Key::Enter);
    assert!(menu.actions().is_empty());
}

#[track_caller]
fn assert_pinned_ready(menu: &mut MenuPanel, idx: usize, item_id: &str) {
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
    assert!(!menu.state().active_selection_invalidated());
    assert!(menu.state().status_hint.is_none());
    assert_eq!(menu.state().pinned_selected, idx);
    assert_eq!(menu.state().pinned_tiles[idx].item_id, item_id);
    assert_selected_key_matches_a11y(menu, &pinned_tile_key(item_id));
}

#[track_caller]
fn assert_invalidated_hint(menu: &MenuPanel, expected_label: &str) {
    assert!(menu.state().active_selection_invalidated());
    assert!(
        menu.state()
            .status_hint
            .as_deref()
            .is_some_and(|h| h.contains(expected_label) && h.contains("no longer available"))
    );
}

#[track_caller]
fn assert_home_menu_clean(menu: &MenuPanel) {
    assert!(matches!(menu.state().mode, ViewMode::Home));
    assert_eq!(menu.state().home_focus, HomeFocus::Menu);
    assert!(!menu.state().active_selection_invalidated());
    assert!(menu.state().status_hint.is_none());
}

#[test]
fn untouched_pinned_pane_is_not_invalidated_before_first_visit() {
    let mut menu = start_menu_with_launcher(app_launcher_with(Vec::new()));
    assert_eq!(menu.state().home_focus, HomeFocus::Menu);

    menu.update(|state| {
        assert!(state.unpin_item("apps.foot"));
    });
    menu.frame(FRAME);
    let _ = menu.actions();

    let mut without_firefox = app_launcher_with(Vec::new());
    without_firefox.pins = PinStore::from_ids(["apps.btop".to_owned()]);
    push_snapshot(&mut menu, without_firefox);

    menu.press(Key::Tab);
    assert_pinned_ready(&mut menu, 0, "apps.btop");
}

#[test]
fn returning_from_pinned_to_menu_does_not_leave_stale_invalidation_when_unpinned() {
    let mut menu = start_menu_with_launcher(app_launcher_with(Vec::new()));
    menu.press(Key::Tab);
    menu.press(Key::Down);
    assert_eq!(
        menu.state().pinned_tiles[menu.state().pinned_selected].item_id,
        "apps.firefox"
    );

    menu.press(Key::Tab);
    assert_eq!(menu.state().home_focus, HomeFocus::Menu);

    menu.update(|state| {
        assert!(state.unpin_item("apps.firefox"));
    });
    menu.frame(FRAME);
    let _ = menu.actions();

    menu.press(Key::Tab);
    assert_pinned_ready(&mut menu, 1, "apps.btop");
}

#[test]
fn leaving_invalidated_browse_route_to_home_clears_status_hint() {
    let mut menu = start_menu_with_launcher(app_launcher_with(Vec::new()));
    let _ = menu.command("show", "apps");
    menu.frame(FRAME);
    menu.press(Key::Down);
    assert_eq!(
        menu.state().browse_rows[menu.state().browse_selected].item_id,
        "apps.firefox"
    );

    let mut without_firefox = app_launcher_with(Vec::new());
    without_firefox.apps.retain(|a| a.id != "apps.firefox");
    without_firefox.menu_tree = build_kylver_menu_tree(
        &without_firefox.apps,
        kylver_services::bundled_preset_names(),
    );
    push_snapshot(&mut menu, without_firefox);
    assert_invalidated_hint(&menu, "Firefox");

    menu.press(Key::Backspace);
    assert_home_menu_clean(&menu);
    assert_eq!(menu.state().tree_selected, 0);

    let _ = menu.command("show", "windows");
    menu.frame(FRAME);
    menu.press(Key::Down);
    assert_eq!(
        menu.state().browse_rows[menu.state().browse_selected].item_id,
        "window.102"
    );
    let mut without_report_2 = report_windows();
    without_report_2.retain(|w| w.window_id != 102);
    push_snapshot(&mut menu, report_launcher(without_report_2));
    assert_invalidated_hint(&menu, "Report 2");

    menu.update(|state| state.return_home(None));
    menu.frame(FRAME);
    assert_home_menu_clean(&menu);
}

#[test]
fn returning_home_or_opening_menu_folder_clears_pinned_hint_without_clearing_pinned_invalidation() {
    let mut menu = start_menu_with_launcher(app_launcher_with(Vec::new()));
    menu.press(Key::Tab);
    menu.press(Key::Down);
    assert_eq!(
        menu.state().pinned_tiles[menu.state().pinned_selected].item_id,
        "apps.firefox"
    );

    let mut without_firefox = app_launcher_with(Vec::new());
    without_firefox.pins = PinStore::from_ids(["apps.foot".to_owned(), "apps.btop".to_owned()]);
    push_snapshot(&mut menu, without_firefox);
    assert_invalidated_hint(&menu, "Firefox");

    menu.update(|state| state.enter_menu_folder("utilities", "utilities", None));
    menu.frame(FRAME);
    assert_home_menu_clean(&menu);

    menu.press(Key::Tab);
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
    assert_invalidated_hint(&menu, "Firefox");

    menu.update(|state| state.return_home(None));
    menu.frame(FRAME);
    assert_home_menu_clean(&menu);

    menu.press(Key::Tab);
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
    assert_invalidated_hint(&menu, "Firefox");
}

#[test]
fn removing_last_pin_does_not_leave_stale_invalidation_when_pins_reappear() {
    let mut single_pin = app_launcher_with(Vec::new());
    single_pin.pins = PinStore::from_ids(["apps.foot".to_owned()]);
    let mut menu = start_menu_with_launcher(single_pin);

    menu.press(Key::Tab);
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
    assert_eq!(menu.state().pinned_tiles[0].item_id, "apps.foot");

    let mut empty_pins = app_launcher_with(Vec::new());
    empty_pins.pins = PinStore::default();
    push_snapshot(&mut menu, empty_pins);
    assert_eq!(menu.state().home_focus, HomeFocus::Menu);
    assert_invalidated_hint(&menu, "Foot");
    menu.press(Key::Enter);
    assert!(menu.actions().is_empty());

    menu.press(Key::Down);
    assert_home_menu_clean(&menu);

    let mut new_pin = app_launcher_with(Vec::new());
    new_pin.pins = PinStore::from_ids(["apps.firefox".to_owned()]);
    push_snapshot(&mut menu, new_pin);

    menu.press(Key::Tab);
    assert_pinned_ready(&mut menu, 0, "apps.firefox");
}

fn invalidated_pinned_pane() -> MenuPanel {
    let mut menu = start_menu_with_launcher(app_launcher_with(Vec::new()));
    menu.press(Key::Tab);
    menu.press(Key::Down);
    assert_eq!(
        menu.state().pinned_tiles[menu.state().pinned_selected].item_id,
        "apps.firefox"
    );

    let mut without_firefox = app_launcher_with(Vec::new());
    without_firefox.pins = PinStore::from_ids(["apps.foot".to_owned(), "apps.btop".to_owned()]);
    push_snapshot(&mut menu, without_firefox);
    assert_invalidated_hint(&menu, "Firefox");
    menu
}

fn invalidated_menu_pane() -> (MenuPanel, String) {
    let mut menu = start_menu_with_launcher(app_launcher_with(Vec::new()));
    let selected = menu.state().tree_rows[0].clone();
    let mut without_row = app_launcher_with(Vec::new());
    without_row.menu_tree.items.remove(&selected.item_id);
    without_row
        .menu_tree
        .order
        .retain(|id| id != &selected.item_id);
    push_snapshot(&mut menu, without_row);
    assert_eq!(menu.state().home_focus, HomeFocus::Menu);
    assert_invalidated_hint(&menu, &selected.label);
    (menu, selected.label)
}

#[test]
fn hovering_opposite_home_pane_clears_stale_hint_and_preserves_invalidation() {
    let mut menu = invalidated_pinned_pane();
    let mut hovered = false;
    menu.update(|state| {
        let _ = state.hover_tree_row(0, PointerPress { x: 30.0, y: 80.0 });
        hovered = state.hover_tree_row(0, PointerPress { x: 40.0, y: 80.0 });
    });
    assert!(hovered);
    assert_home_menu_clean(&menu);
    menu.press(Key::Tab);
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
    assert_invalidated_hint(&menu, "Firefox");

    let (mut menu, label) = invalidated_menu_pane();
    let mut hovered = false;
    menu.update(|state| {
        hovered = state.hover_pinned_tile(0, PointerPress { x: 400.0, y: 80.0 });
    });
    assert!(hovered);
    assert_pinned_ready(&mut menu, 0, "apps.foot");
    menu.press(Key::Tab);
    assert_eq!(menu.state().home_focus, HomeFocus::Menu);
    assert_invalidated_hint(&menu, &label);
}

#[test]
fn selecting_opposite_home_pane_clears_stale_hint_and_preserves_invalidation() {
    let mut menu = invalidated_pinned_pane();
    menu.update(|state| state.select_tree_row(0));
    menu.frame(FRAME);
    assert_home_menu_clean(&menu);
    menu.press(Key::Tab);
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
    assert_invalidated_hint(&menu, "Firefox");

    let (mut menu, label) = invalidated_menu_pane();
    menu.update(|state| state.select_pinned_tile(0));
    menu.frame(FRAME);
    assert_pinned_ready(&mut menu, 0, "apps.foot");
    menu.press(Key::Tab);
    assert_eq!(menu.state().home_focus, HomeFocus::Menu);
    assert_invalidated_hint(&menu, &label);
}
