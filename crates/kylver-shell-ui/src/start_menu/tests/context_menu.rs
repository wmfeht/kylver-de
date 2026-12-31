// SPDX-License-Identifier: MIT

use super::*;

fn open_btop(state: &mut StartMenuState, at: PointerPress) {
    state.open_context_menu(ContextMenuState {
        item_id: "apps.btop".to_owned(),
        label: "Btop Monitor".to_owned(),
        is_container: false,
        origin: ContextMenuOrigin::MenuItem,
        point: at,
    });
}

fn open_pinned_foot(state: &mut StartMenuState) {
    state.open_context_menu(ContextMenuState {
        item_id: "apps.foot".to_owned(),
        label: "Foot Terminal".to_owned(),
        is_container: false,
        origin: ContextMenuOrigin::PinnedTile { index: 0 },
        point: PointerPress { x: 640.0, y: 260.0 },
    });
}

fn assert_pin_change(reply: &serde_json::Value, pinned: bool) {
    assert_eq!(reply["pinned"], pinned);
    assert_eq!(reply["changed"], true);
}

#[test]
fn context_menu_and_commands_dispatch_pin_and_unpin_actions() {
    let mut menu = MenuPanel::default_visible();

    // Right-click opens context menu on an unpinned app in Browse Apps, then pinning emits PinItem.
    menu.update(|s| {
        s.open_all_apps(None);
        open_btop(s, PointerPress { x: 120.0, y: 220.0 });
    });
    menu.frame(0.0);
    assert!(menu.state().context_menu.is_some());

    // Pin via state/command dispatches ShellAction::PinItem and updates pinned tiles.
    let pin_res = menu.command("pin", "apps.btop");
    assert_pin_change(&pin_res, true);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::PinItem("apps.btop".to_owned())]
    );
    assert!(
        menu.state()
            .pinned_tiles
            .iter()
            .any(|t| t.item_id == "apps.btop")
    );

    // Unpin dispatches ShellAction::UnpinItem and removes the tile.
    let unpin_res = menu.command("unpin", "apps.btop");
    assert_pin_change(&unpin_res, false);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::UnpinItem("apps.btop".to_owned())]
    );
    assert!(
        !menu
            .state()
            .pinned_tiles
            .iter()
            .any(|t| t.item_id == "apps.btop")
    );
}

#[test]
fn context_menu_click_dispatches_pin_and_unpin_via_rune_pointer_events() {
    let mut menu = MenuPanel::default_visible();

    // Open context menu on unpinned `apps.btop` in Browse Apps, render it, locate `ctx-pin`,
    // and click it.
    menu.update(|s| {
        s.open_all_apps(None);
        open_btop(s, PointerPress { x: 420.0, y: 260.0 });
    });
    menu.frame(0.0);
    menu.click("ctx-pin", 0.0);

    assert_eq!(
        menu.actions(),
        vec![ShellAction::PinItem("apps.btop".to_owned())]
    );
    assert!(menu.state().context_menu.is_none());

    // Re-open context menu on now-pinned `apps.btop`, locate `ctx-unpin`, and click it.
    menu.update(|s| {
        open_btop(s, PointerPress { x: 420.0, y: 260.0 });
    });
    menu.frame(0.0);
    menu.click("ctx-unpin", 0.0);

    assert_eq!(
        menu.actions(),
        vec![ShellAction::UnpinItem("apps.btop".to_owned())]
    );
}

#[test]
fn pinned_tile_context_menu_closes_on_pin_and_unpin_mutations() {
    let mut menu = MenuPanel::default_visible();

    // Open context menu on pinned tile 0 ("apps.foot") and confirm it lays out `ctx-unpin`.
    menu.update(open_pinned_foot);
    menu.frame(0.0);
    assert!(menu.state().context_menu.is_some());
    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .find("ctx-unpin")
            .is_some(),
        "valid pinned tile context menu must render ctx-unpin"
    );

    // Unpinning via IPC command (`unpin_item`) must close the stale context menu.
    let unpin_res = menu.command("unpin", "apps.foot");
    assert_eq!(unpin_res["changed"], true);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::UnpinItem("apps.foot".to_owned())]
    );
    assert!(
        menu.state().context_menu.is_none(),
        "unpinning the targeted pinned tile must close its stale context menu"
    );
    menu.frame(FRAME);
    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .find("ctx-unpin")
            .is_none(),
        "closed context menu must no longer render ctx-unpin"
    );
}

#[test]
fn shifted_tiles_and_new_pins_close_the_menu_but_a_no_op_preserves_it() {
    let mut state = fixture_state();
    state.visible = true;
    state.open_context_menu(ContextMenuState {
        item_id: "apps.firefox".to_owned(),
        label: "Firefox".to_owned(),
        is_container: false,
        origin: ContextMenuOrigin::PinnedTile { index: 1 },
        point: PointerPress { x: 720.0, y: 260.0 },
    });
    assert!(state.unpin_item("apps.foot"));
    assert!(
        state.context_menu.is_none(),
        "unpinning an earlier tile must close a shifted/out-of-bounds PinnedTile context menu"
    );

    state.open_context_menu(ContextMenuState {
        item_id: "apps.firefox".to_owned(),
        label: "Firefox".to_owned(),
        is_container: false,
        origin: ContextMenuOrigin::PinnedTile { index: 0 },
        point: PointerPress { x: 640.0, y: 260.0 },
    });
    assert!(
        !state.pin_item("apps.firefox"),
        "pinning an already-pinned item is a no-op"
    );
    assert!(
        state.context_menu.is_some(),
        "no-op pin_item must not dismiss an open context menu"
    );
    pin_btop_and_check_dismissal(&mut state);
}

fn pin_btop_and_check_dismissal(state: &mut StartMenuState) {
    assert!(state.pin_item("apps.btop"));
    assert!(
        state.context_menu.is_none(),
        "mutating pins via pin_item must close an open PinnedTile context menu"
    );
}

#[test]
fn context_menu_reconciles_on_apply_context_pin_mutations_and_survives_unrelated_ticks() {
    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.launcher = Arc::new(fixture_launcher());

    let mut state = StartMenuState::from_snapshot(&snap);
    state.visible = true;

    open_pinned_foot(&mut state);
    check_unrelated_ticks(&mut state, &mut snap);
    check_pin_changes(&mut state, &mut snap);
    check_layout_and_visibility(&mut state, &mut snap);

    // Direct `rebuild_all` reconciles a stale context menu even if `launcher.pins` was
    //    mutated directly.
    state.visible = true;
    open_pinned_foot(&mut state);
    assert!(state.launcher.pins.unpin("apps.foot"));
    state.rebuild_all();
    assert!(
        state.context_menu.is_none(),
        "rebuild_all must reconcile and close stale pinned tile context menus"
    );
}

#[test]
fn menu_item_context_menu_validates_active_view_layout_shifts_and_reload_theme_activation() {
    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.launcher = Arc::new(fixture_launcher());

    let mut state = StartMenuState::from_snapshot(&snap);
    state.visible = true;

    check_unlisted_home_item(&mut state);
    check_window_matches(&mut state, &mut snap);
    remove_btop_search_aliases(&mut state, &mut snap);
    reparent_reload_theme(&mut state);
    check_recent_layout_shifts(&mut state, &mut snap);
    hide_open_windows(&mut state);
    activate_pinned_reload_theme(&mut state);
}

fn check_unrelated_ticks(state: &mut StartMenuState, snap: &mut ShellSnapshot) {
    // Unrelated clock tick (no subscribed slice changed) preserves the context menu.
    snap.slices.bump(ServiceSlice::Clock);
    assert!(!state.apply_context(&context(snap.clone(), true)));
    assert!(
        state.context_menu.is_some(),
        "clock tick must not dismiss an open context menu"
    );

    // Unrelated compositor open-window update (pins & apps unchanged) preserves it.
    Arc::make_mut(&mut snap.launcher)
        .open_windows
        .push(OpenWindowEntry {
            window_id: 99,
            app_id: "btop".to_owned(),
            title: "System Monitor".to_owned(),
            workspace_id: 3,
            focused: false,
            floating: false,
            fullscreen: false,
            icon_name: None,
            icon_path: None,
        });
    snap.slices.bump(ServiceSlice::Compositor);
    assert!(state.apply_context(&context(snap.clone(), true)));
    assert!(
        state.context_menu.as_ref().is_some_and(|m| {
            m.item_id == "apps.foot" && m.origin == ContextMenuOrigin::PinnedTile { index: 0 }
        }),
        "unrelated compositor update must preserve an unchanged PinnedTile context menu"
    );
}

fn check_pin_changes(state: &mut StartMenuState, snap: &mut ShellSnapshot) {
    // Reordering pins via `apply_context` (e.g. Settings / pins.toml reload) closes it.
    Arc::make_mut(&mut snap.launcher).pins =
        PinStore::from_ids(["apps.firefox".to_owned(), "apps.foot".to_owned()]);
    snap.slices.bump(ServiceSlice::Launcher);
    assert!(state.apply_context(&context(snap.clone(), true)));
    assert!(
        state.context_menu.is_none(),
        "reordering pins via apply_context must close stale PinnedTile context menu"
    );

    // Removing the targeted pin via `apply_context` closes it.
    state.open_context_menu(ContextMenuState {
        item_id: "apps.firefox".to_owned(),
        label: "Firefox".to_owned(),
        is_container: false,
        origin: ContextMenuOrigin::PinnedTile { index: 0 },
        point: PointerPress { x: 640.0, y: 260.0 },
    });
    Arc::make_mut(&mut snap.launcher).pins = PinStore::from_ids(["apps.foot".to_owned()]);
    snap.slices.bump(ServiceSlice::Launcher);
    assert!(state.apply_context(&context(snap.clone(), true)));
    assert!(
        state.context_menu.is_none(),
        "removing the targeted pin via apply_context must close stale PinnedTile context menu"
    );

    // Appending a new pin via `apply_context` closes an open PinnedTile context menu.
    open_pinned_foot(state);
    Arc::make_mut(&mut snap.launcher).pins =
        PinStore::from_ids(["apps.foot".to_owned(), "apps.btop".to_owned()]);
    snap.slices.bump(ServiceSlice::Launcher);
    assert!(state.apply_context(&context(snap.clone(), true)));
    assert!(
        state.context_menu.is_none(),
        "mutating pins via apply_context must close an open PinnedTile context menu"
    );

    // Flipping pin state of a MenuItem target via `apply_context` closes its context menu.
    state.open_all_apps(None);
    state.open_context_menu(ContextMenuState {
        item_id: "apps.firefox".to_owned(),
        label: "Firefox".to_owned(),
        is_container: false,
        origin: ContextMenuOrigin::MenuItem,
        point: PointerPress { x: 240.0, y: 260.0 },
    });
    assert!(
        state
            .context_menu
            .as_ref()
            .is_some_and(|ctx| state.is_context_menu_valid(ctx)),
        "MenuItem context menu for an item in Browse Apps must be valid"
    );
    Arc::make_mut(&mut snap.launcher).pins.pin("apps.firefox");
    snap.slices.bump(ServiceSlice::Launcher);
    assert!(state.apply_context(&context(snap.clone(), true)));
    assert!(
        state.context_menu.is_none(),
        "pinning a MenuItem target via apply_context must close its stale context menu"
    );
}

fn check_layout_and_visibility(state: &mut StartMenuState, snap: &mut ShellSnapshot) {
    // Hiding via `apply_context` closes an open context menu.
    state.return_home(None);
    open_pinned_foot(state);
    assert!(state.apply_context(&context(snap.clone(), false)));
    assert!(
        state.context_menu.is_none(),
        "hiding via apply_context must close an open context menu"
    );
}

fn check_unlisted_home_item(state: &mut StartMenuState) {
    // A MenuItem that exists in `menu_tree` but is NOT displayed in the current Home root
    //    view (`apps.btop` lives under `apps`) must be rejected by `is_context_menu_valid`.
    open_btop(state, PointerPress { x: 160.0, y: 220.0 });
    assert!(
        !state
            .context_menu
            .as_ref()
            .is_some_and(|ctx| state.is_context_menu_valid(ctx)),
        "MenuItem not rendered in current Home root tree_rows must not be valid"
    );
    state.rebuild_all();
    assert!(state.context_menu.is_none());
}

fn check_window_matches(state: &mut StartMenuState, snap: &mut ShellSnapshot) {
    // Search mode: target in search_rows stays valid across unrelated non-matching window
    //    updates, closes when matching search_rows shift, and closes if target stops matching.
    state.set_query("cpu");
    assert!(
        state
            .search_rows
            .iter()
            .any(|entry| entry.row.item_id == "apps.btop"),
        "query 'cpu' must match apps.btop via keyword"
    );
    open_btop(state, PointerPress { x: 240.0, y: 200.0 });
    assert!(
        state
            .context_menu
            .as_ref()
            .is_some_and(|ctx| state.is_context_menu_valid(ctx))
    );

    // Unrelated open window that does not match "cpu" leaves search_rows unchanged.
    Arc::make_mut(&mut snap.launcher)
        .open_windows
        .push(OpenWindowEntry {
            window_id: 201,
            app_id: "foot".to_owned(),
            title: "Unrelated Terminal".to_owned(),
            workspace_id: 2,
            focused: false,
            floating: false,
            fullscreen: false,
            icon_name: None,
            icon_path: None,
        });
    snap.slices.bump(ServiceSlice::Compositor);
    assert!(state.apply_context(&context(snap.clone(), true)));
    assert!(
        state.context_menu.is_some(),
        "non-matching open window update must preserve an unchanged search context menu"
    );

    // Matching open window changes search_rows and must invalidate the open context menu.
    Arc::make_mut(&mut snap.launcher)
        .open_windows
        .push(OpenWindowEntry {
            window_id: 202,
            app_id: "foot".to_owned(),
            title: "CPU Profiler".to_owned(),
            workspace_id: 2,
            focused: false,
            floating: false,
            fullscreen: false,
            icon_name: None,
            icon_path: None,
        });
    snap.slices.bump(ServiceSlice::Compositor);
    assert!(state.apply_context(&context(snap.clone(), true)));
    assert!(
        state.context_menu.is_none(),
        "matching search_rows change via apply_context must close open search context menu"
    );
}

fn remove_btop_search_aliases(state: &mut StartMenuState, snap: &mut ShellSnapshot) {
    // Re-open in search mode, then mutate menu_tree entry aliases so apps.btop stays in
    // menu_tree with the same label/kind but no longer matches query "cpu".
    open_btop(state, PointerPress { x: 240.0, y: 200.0 });
    let search_ctx = state.context_menu.clone().expect("open search menu");
    if let Some(entry) = Arc::make_mut(&mut snap.launcher)
        .menu_tree
        .items
        .get_mut("apps.btop")
    {
        entry.aliases.clear();
        entry.description.clear();
    }
    snap.slices.bump(ServiceSlice::Launcher);
    assert!(state.apply_context(&context(snap.clone(), true)));
    assert!(state.launcher.menu_tree.get("apps.btop").is_some());
    assert!(
        state
            .search_rows
            .iter()
            .all(|entry| entry.row.item_id != "apps.btop"),
        "apps.btop must no longer match query 'cpu'"
    );
    assert!(!state.is_context_menu_valid(&search_ctx));
    assert!(
        state.context_menu.is_none(),
        "search result disappearing from search_rows must close its MenuItem context menu"
    );
}

fn reparent_reload_theme(state: &mut StartMenuState) {
    // Browse reparenting: item remains in menu_tree with identical label/kind but moves
    //    out of the active Browse route.
    state.open_route("appearance", None);
    assert!(
        state
            .browse_rows
            .iter()
            .any(|row| row.item_id == RELOAD_THEME_ITEM_ID)
    );
    state.open_context_menu(ContextMenuState {
        item_id: RELOAD_THEME_ITEM_ID.to_owned(),
        label: "Reload Theme".to_owned(),
        is_container: false,
        origin: ContextMenuOrigin::MenuItem,
        point: PointerPress { x: 240.0, y: 240.0 },
    });
    let browse_ctx = state.context_menu.clone().expect("open browse menu");
    assert!(state.is_context_menu_valid(&browse_ctx));
    state
        .launcher
        .menu_tree
        .items
        .entry(RELOAD_THEME_ITEM_ID.to_owned())
        .and_modify(|item| {
            item.parent = "session".to_owned();
        });
    state.rebuild_all();
    assert!(state.launcher.menu_tree.get(RELOAD_THEME_ITEM_ID).is_some());
    assert!(
        state
            .browse_rows
            .iter()
            .all(|row| row.item_id != RELOAD_THEME_ITEM_ID)
    );
    assert!(!state.is_context_menu_valid(&browse_ctx));
    assert!(
        state.context_menu.is_none(),
        "reparenting an item out of the active Browse route must close its context menu"
    );
}

fn check_recent_layout_shifts(state: &mut StartMenuState, snap: &mut ShellSnapshot) {
    // Home root `recent_expanded` shift invalidates Home MenuItem context menu while
    //    preserving PinnedTile and non-expanded Home MenuItem context menus.
    state.return_home(None);
    state.recent_expanded = true;
    state.rebuild_all();
    state.open_context_menu(ContextMenuState {
        item_id: "settings".to_owned(),
        label: "Settings".to_owned(),
        is_container: false,
        origin: ContextMenuOrigin::MenuItem,
        point: PointerPress { x: 160.0, y: 360.0 },
    });
    add_recent_note(state, snap, "roadmap.md", 1_700_000_100);
    assert!(
        state.context_menu.is_none(),
        "recent_files change while recent_expanded must close Home MenuItem context menu"
    );

    // With recent_expanded still true, a right-column PinnedTile menu survives a recent_files
    // update because left-column inline rows do not shift the pinned grid.
    open_pinned_foot(state);
    add_recent_note(state, snap, "todo.md", 1_700_000_200);
    assert!(
        state.context_menu.is_some(),
        "recent_files change must not dismiss an unchanged right-column PinnedTile menu"
    );

    // With recent_expanded == false, a Home root MenuItem menu survives recent_files updates.
    state.recent_expanded = false;
    state.rebuild_all();
    state.open_context_menu(ContextMenuState {
        item_id: "settings".to_owned(),
        label: "Settings".to_owned(),
        is_container: false,
        origin: ContextMenuOrigin::MenuItem,
        point: PointerPress { x: 160.0, y: 320.0 },
    });
    add_recent_note(state, snap, "changelog.md", 1_700_000_300);
    assert!(
        state.context_menu.is_some(),
        "recent_files update when Recent is collapsed must preserve Home MenuItem context menu"
    );
}

fn hide_open_windows(state: &mut StartMenuState) {
    // Home root `show_open_windows = false` invalidates `"windows"` MenuItem context menu.
    state.open_context_menu(ContextMenuState {
        item_id: "windows".to_owned(),
        label: "Open Windows".to_owned(),
        is_container: true,
        origin: ContextMenuOrigin::MenuItem,
        point: PointerPress { x: 160.0, y: 200.0 },
    });
    assert!(
        state
            .context_menu
            .as_ref()
            .is_some_and(|ctx| state.is_context_menu_valid(ctx))
    );
    state.config.show_open_windows = false;
    state.rebuild_all();
    assert!(
        state.context_menu.is_none(),
        "hiding Open Windows from tree_rows must invalidate its MenuItem context menu"
    );
}

fn activate_pinned_reload_theme(state: &mut StartMenuState) {
    // Activating RELOAD_THEME_ITEM_ID via `activate_item_by_id` (e.g. pinned Ctrl+1..9)
    //    must close any open context menu before the early return.
    assert!(state.pin_item(RELOAD_THEME_ITEM_ID));
    let reload_pin_idx = state
        .pinned_tiles
        .iter()
        .position(|tile| tile.item_id == RELOAD_THEME_ITEM_ID)
        .expect("reload theme tile pinned");
    open_pinned_foot(state);
    let _ = state.take_actions();
    state.activate_pinned_tile(reload_pin_idx, None);
    assert!(
        state.context_menu.is_none(),
        "activating pinned RELOAD_THEME_ITEM_ID must clear any open context menu"
    );
    assert_eq!(state.take_actions(), vec![ShellAction::ReloadTheme]);
}

fn add_recent_note(
    state: &mut StartMenuState,
    snap: &mut ShellSnapshot,
    name: &str,
    modified_unix: i64,
) {
    Arc::make_mut(&mut snap.launcher)
        .recent_files
        .push(RecentFile {
            path: PathBuf::from("/home/tester/notes").join(name),
            name: name.to_owned(),
            parent_display: "~/notes".to_owned(),
            is_dir: false,
            modified_unix,
            relative_time: "just now".to_owned(),
        });
    snap.slices.bump(ServiceSlice::Launcher);
    assert!(state.apply_context(&context(snap.clone(), true)));
}

#[test]
fn context_menu_gates_discrete_gpu_launch_on_multi_gpu() {
    use kylver_protocol::ipc::{GpuDeviceClass, GpuRole, GpuSummary};

    let igpu = GpuSummary {
        card_path: "/dev/dri/card0".to_owned(),
        render_path: Some("/dev/dri/renderD128".to_owned()),
        pci_bus_id: Some("0000:00:02.0".to_owned()),
        driver: "i915".to_owned(),
        adapter_name: Some("Intel Iris Xe".to_owned()),
        role: GpuRole::PrimaryRender,
        device_class: GpuDeviceClass::Integrated,
        presentation_tier: Some("local".to_owned()),
        explicit_sync: true,
        connected_outputs: vec!["eDP-1".to_owned()],
    };
    let dgpu = GpuSummary {
        card_path: "/dev/dri/card1".to_owned(),
        render_path: Some("/dev/dri/renderD129".to_owned()),
        pci_bus_id: Some("0000:01:00.0".to_owned()),
        driver: "nvidia-drm".to_owned(),
        adapter_name: Some("NVIDIA GeForce RTX 4060".to_owned()),
        role: GpuRole::Dormant,
        device_class: GpuDeviceClass::Discrete,
        presentation_tier: None,
        explicit_sync: false,
        connected_outputs: Vec::new(),
    };

    let mut single = MenuPanel::default_visible();
    single.frame(FRAME);
    single.update(open_pinned_foot);
    single.frame(FRAME);
    assert!(!single.state().has_discrete_gpu());
    assert!(
        single
            .panel
            .cpu_runtime()
            .runtime()
            .find("ctx-launch-dgpu")
            .is_none()
    );

    let mut multi = MenuPanel::default_visible();
    multi.update(|s| s.gpus = vec![igpu, dgpu]);
    multi.frame(FRAME);
    multi.update(open_pinned_foot);
    multi.frame(FRAME);
    assert!(multi.state().has_discrete_gpu());
    assert!(
        multi
            .panel
            .cpu_runtime()
            .runtime()
            .find("ctx-launch-dgpu")
            .is_some()
    );

    let mut actions = Vec::new();
    multi.update(|state| {
        let _ = state.take_actions();
        state.launch_item_on_discrete_gpu("apps.foot", None);
        actions = state.take_actions();
    });
    assert!(actions.iter().any(|a| matches!(
        a,
        ShellAction::LaunchAppOnDiscreteGpu { desktop_id: Some(id), .. } if id == "foot"
    )));
    assert!(actions.contains(&ShellAction::HideLauncher));
}
