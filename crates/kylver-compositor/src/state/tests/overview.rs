use super::*;

#[test]
fn overview_key_outcome_covers_command_chords_and_filter_typing() {
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-overview-keymap-unit".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let w1 = state.core.allocate_window_id();
    let w2 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    state.dispatch(Action::WindowMetadataChanged {
        id: w1,
        app_id: "org.mozilla.firefox".to_owned(),
        title: "Firefox".to_owned(),
    });
    state.dispatch(Action::WindowAdded { id: w2 });
    state.dispatch(Action::WindowMetadataChanged {
        id: w2,
        app_id: "code-oss".to_owned(),
        title: "Code".to_owned(),
    });
    state.dispatch(Action::OpenOverview);
    assert_eq!(state.core.overview().selected, Some(w2));

    let none = KeyModifiers::default();
    let ctrl = KeyModifiers {
        ctrl: true,
        ..KeyModifiers::default()
    };
    let mod_key = KeyModifiers {
        mod_key: true,
        ..KeyModifiers::default()
    };

    // Mod+W and Delete close the currently selected window.
    assert!(matches!(
        state.overview_key_outcome("w", mod_key, None),
        OverviewKeyOutcome::CloseWindow(id) if id == w2
    ));
    assert!(matches!(
        state.overview_key_outcome("Delete", none, None),
        OverviewKeyOutcome::CloseWindow(id) if id == w2
    ));
    // NumLock-OFF KP_Delete closes selected window; NumLock-ON KP_Decimal / printable '.'
    // appends '.' to the filter query instead of closing.
    assert!(matches!(
        state.overview_key_outcome("KP_Delete", none, None),
        OverviewKeyOutcome::CloseWindow(id) if id == w2
    ));
    assert!(matches!(
        state.overview_key_outcome("KP_Decimal", none, Some('.')),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewFilterAppend(".".to_owned())]
    ));
    assert!(matches!(
        state.overview_key_outcome("KP_Delete", none, Some('.')),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewFilterAppend(".".to_owned())]
    ));

    // Space is swallowed when filter_query is empty; printable 'w' appends instead of closing.
    assert!(matches!(
        state.overview_key_outcome("space", none, Some(' ')),
        OverviewKeyOutcome::Swallow
    ));
    assert!(matches!(
        state.overview_key_outcome("w", none, Some('w')),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewFilterAppend("w".to_owned())]
    ));

    // Ctrl+W / Ctrl+BackSpace pop word; Ctrl+U clears; BackSpace pops single char.
    assert!(matches!(
        state.overview_key_outcome("w", ctrl, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewFilterPopWord]
    ));
    assert!(matches!(
        state.overview_key_outcome("BackSpace", ctrl, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewFilterPopWord]
    ));
    assert!(matches!(
        state.overview_key_outcome("BackSpace", none, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewFilterPop]
    ));
    assert!(matches!(
        state.overview_key_outcome("u", ctrl, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewFilterClear]
    ));

    // 2D arrows, Ctrl+H/J/K/L, Ctrl+P/N, Mod+PageUp/PageDown/U/I, Home/End, Tab/Shift+Tab,
    // Mod+1..9, and Ctrl+1..9.
    assert!(matches!(
        state.overview_key_outcome("Left", none, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewMoveSelection(OverviewDirection::Left)]
    ));
    assert!(matches!(
        state.overview_key_outcome("Right", none, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewMoveSelection(OverviewDirection::Right)]
    ));
    assert!(matches!(
        state.overview_key_outcome("Up", none, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewMoveSelection(OverviewDirection::Up)]
    ));
    assert!(matches!(
        state.overview_key_outcome("Down", none, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewMoveSelection(OverviewDirection::Down)]
    ));
    assert!(matches!(
        state.overview_key_outcome("h", ctrl, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewMoveSelection(OverviewDirection::Left)]
    ));
    assert!(matches!(
        state.overview_key_outcome("p", ctrl, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewSelectDelta(-1)]
    ));
    assert!(matches!(
        state.overview_key_outcome("l", ctrl, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewMoveSelection(OverviewDirection::Right)]
    ));
    assert!(matches!(
        state.overview_key_outcome("n", ctrl, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewSelectDelta(1)]
    ));
    assert!(matches!(
        state.overview_key_outcome("k", ctrl, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewMoveSelection(OverviewDirection::Up)]
    ));
    assert!(matches!(
        state.overview_key_outcome("j", ctrl, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewMoveSelection(OverviewDirection::Down)]
    ));
    for up_key in ["Page_Up", "Prior", "u"] {
        assert!(matches!(
            state.overview_key_outcome(up_key, mod_key, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewJumpSection(-1)]
        ));
    }
    for down_key in ["Page_Down", "Next", "i"] {
        assert!(matches!(
            state.overview_key_outcome(down_key, mod_key, None),
            OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewJumpSection(1)]
        ));
    }
    assert!(matches!(
        state.overview_key_outcome("Page_Up", none, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewJumpSection(-1)]
    ));
    assert!(matches!(
        state.overview_key_outcome("Page_Down", none, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewJumpSection(1)]
    ));
    assert!(matches!(
        state.overview_key_outcome("Home", none, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewSelectItem(OverviewItemId::Window(w1))]
    ));
    assert!(matches!(
        state.overview_key_outcome("End", none, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewSelectItem(OverviewItemId::Window(w2))]
    ));
    assert!(matches!(
        state.overview_key_outcome("Tab", none, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewSelectDelta(1)]
    ));
    assert!(matches!(
        state.overview_key_outcome("ISO_Left_Tab", none, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewSelectDelta(-1)]
    ));
    assert!(matches!(
        state.overview_key_outcome("3", mod_key, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::SwitchWorkspace(3)]
    ));
    assert!(matches!(
        state.overview_key_outcome("0", mod_key, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::SwitchWorkspace(10)]
    ));
    assert!(matches!(
        state.overview_key_outcome("2", ctrl, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewSelectIndex(1)]
    ));
    assert!(matches!(
        state.overview_key_outcome("0", ctrl, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewSelectIndex(9)]
    ));

    let shift = KeyModifiers {
        shift: true,
        ..KeyModifiers::default()
    };
    assert!(matches!(
        state.overview_key_outcome("Tab", shift, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewSelectDelta(-1)]
    ));

    // Mod+O cancels overview; Mod+S toggles stash on selected card;
    // Return confirms in place while Shift+Return pulls into current workspace.
    assert!(matches!(
        state.overview_key_outcome("o", mod_key, None),
        OverviewKeyOutcome::Actions(ref a)
            if a == &[Action::CloseOverview { mode: CloseOverviewMode::Cancel }]
    ));
    assert!(matches!(
        state.overview_key_outcome("s", mod_key, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::ToggleStashSelectedInOverview]
    ));
    assert!(matches!(
        state.overview_key_outcome("Return", none, None),
        OverviewKeyOutcome::Actions(ref a)
            if a == &[Action::CloseOverview { mode: CloseOverviewMode::Confirm }]
    ));
    assert!(matches!(
        state.overview_key_outcome("Return", shift, None),
        OverviewKeyOutcome::Actions(ref a)
            if a == &[Action::CloseOverview { mode: CloseOverviewMode::PullToCurrent }]
    ));
    assert!(matches!(
        state.overview_key_outcome("KP_Enter", shift, None),
        OverviewKeyOutcome::Actions(ref a)
            if a == &[Action::CloseOverview { mode: CloseOverviewMode::PullToCurrent }]
    ));

    // While filtering (even with matches), Delete / KP_Delete are swallowed so reflex
    // text-editing taps never close a window, whereas Mod+W still closes anytime.
    state.dispatch(Action::OverviewSetFilter("code".to_owned()));
    assert_eq!(state.core.overview().selected, Some(w2));
    assert!(matches!(
        state.overview_key_outcome("Delete", none, None),
        OverviewKeyOutcome::Swallow
    ));
    assert!(matches!(
        state.overview_key_outcome("KP_Delete", none, None),
        OverviewKeyOutcome::Swallow
    ));
    assert!(matches!(
        state.overview_key_outcome("w", mod_key, None),
        OverviewKeyOutcome::CloseWindow(id) if id == w2
    ));

    // Ghost app items: Return/Shift+Return/Home/End operate on `filtered_items` /
    // `selected_item` even when `selected` (window-only) is None, while Mod+W/Delete swallow.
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
    assert!(matches!(
        state.overview_key_outcome("Return", none, None),
        OverviewKeyOutcome::Actions(ref a)
            if a == &[Action::CloseOverview { mode: CloseOverviewMode::Confirm }]
    ));
    assert!(matches!(
        state.overview_key_outcome("Return", shift, None),
        OverviewKeyOutcome::Actions(ref a)
            if a == &[Action::CloseOverview { mode: CloseOverviewMode::PullToCurrent }]
    ));
    assert!(matches!(
        state.overview_key_outcome("Home", none, None),
        OverviewKeyOutcome::Actions(ref a)
            if a == &[Action::OverviewSelectItem(OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()))]
    ));
    assert!(matches!(
        state.overview_key_outcome("End", none, None),
        OverviewKeyOutcome::Actions(ref a)
            if a == &[Action::OverviewSelectItem(OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()))]
    ));
    assert!(matches!(
        state.overview_key_outcome("w", mod_key, None),
        OverviewKeyOutcome::Swallow
    ));
    assert!(matches!(
        state.overview_key_outcome("Delete", none, None),
        OverviewKeyOutcome::Swallow
    ));

    // Non-empty filter with 0 matches: Space appends ' ', Escape clears filter first.
    state.dispatch(Action::OverviewSetFilter("zzznomatch".to_owned()));
    assert!(state.core.overview().items.is_empty());
    assert_eq!(state.core.overview().selected, None);
    assert!(matches!(
        state.overview_key_outcome("space", none, Some(' ')),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewFilterAppend(" ".to_owned())]
    ));
    assert!(matches!(
        state.overview_key_outcome("Escape", none, None),
        OverviewKeyOutcome::Actions(ref a) if a == &[Action::OverviewFilterClear]
    ));
    // On 0 matches: Return, End, Mod+W, Delete are all swallowed safely.
    assert!(matches!(
        state.overview_key_outcome("Return", none, None),
        OverviewKeyOutcome::Swallow
    ));
    assert!(matches!(
        state.overview_key_outcome("KP_Enter", none, None),
        OverviewKeyOutcome::Swallow
    ));
    assert!(matches!(
        state.overview_key_outcome("End", none, None),
        OverviewKeyOutcome::Swallow
    ));
    assert!(matches!(
        state.overview_key_outcome("w", mod_key, None),
        OverviewKeyOutcome::Swallow
    ));
    assert!(matches!(
        state.overview_key_outcome("Delete", none, None),
        OverviewKeyOutcome::Swallow
    ));

    // Phase 1 host stash/resume stub mirrors WaylandSuspended on stash and Active on unstash.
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
fn overview_pointer_scroll_hit_testing_shift_click_and_backdrop_cancel() {
    const BTN_LEFT: u32 = 0x110;

    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-overview-pointer-v2-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.dispatch(Action::SetTopInset(32));

    // Create windows across WS 1 and WS 2 so overview has multiple sections & vertical scroll.
    let mut ws1_wins = Vec::new();
    for i in 0..4 {
        let id = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id });
        state.dispatch(Action::WindowMetadataChanged {
            id,
            app_id: "foot".to_owned(),
            title: format!("Term {i}"),
        });
        ws1_wins.push(id);
    }
    state.dispatch(Action::SwitchWorkspace(2));
    let mut ws2_wins = Vec::new();
    for i in 0..4 {
        let id = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id });
        state.dispatch(Action::WindowMetadataChanged {
            id,
            app_id: "firefox".to_owned(),
            title: format!("Browser {i}"),
        });
        ws2_wins.push(id);
    }
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::OpenOverview);
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.016, false);

    // 1. Unfiltered mouse wheel scroll moves `camera_y` vertically (not `camera_x`).
    let cam_y_before = state.core.overview().camera_y;
    let cam_x_before = state.core.overview().camera_x;
    state.handle_overview_scroll_axis(0.0, 120.0);
    assert_eq!(state.core.overview().camera_x, cam_x_before);
    assert!(
        state.core.overview().camera_y > cam_y_before,
        "unfiltered vertical wheel must scroll overview vertically"
    );
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.016, false);

    // 2. Scrolled hit-testing hits square `cell_rect` and aligned `label_rect`, and rejects
    //    points above the top viewport clip (`top_inset`).
    let (sx, sy) = state.reconciler.overview_scroll_offset();
    let target_win = ws2_wins[0];
    let target_card = state
        .core
        .overview()
        .cards
        .iter()
        .find(|c| c.window_id() == Some(target_win))
        .expect("ws2 card present")
        .clone();
    let cell_cx = target_card.cell_rect.x - sx + target_card.cell_rect.width * 0.5;
    let cell_cy = target_card.cell_rect.y - sy + target_card.cell_rect.height * 0.5;
    let label_cx = target_card.label_rect.x - sx + target_card.label_rect.width * 0.5;
    let label_cy = target_card.label_rect.y - sy + target_card.label_rect.height * 0.5;
    assert_eq!(
        state.overview_item_at(cell_cx, cell_cy),
        Some(OverviewItemId::Window(target_win))
    );
    assert_eq!(
        state.overview_item_at(label_cx, label_cy),
        Some(OverviewItemId::Window(target_win))
    );
    assert_eq!(
        state.overview_item_at(cell_cx, 10.0),
        None,
        "pointer over top status bar clip band must not hit scrolled overview cards"
    );

    // 3. Pointer hover updates `overview.hovered_item`.
    state.handle_overview_pointer_motion(
        Point::from((f64::from(cell_cx), f64::from(cell_cy))),
        Point::from((0.0, 0.0)),
        100,
    );
    assert_eq!(
        state.core.overview().hovered_item,
        Some(OverviewItemId::Window(target_win))
    );

    // 4. Filtered mouse wheel scroll pans `camera_x` horizontally (not `camera_y`).
    state.dispatch(Action::OverviewSetFilter("e".to_owned()));
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.016, false);
    let f_cam_x_before = state.core.overview().camera_x;
    let f_cam_y_before = state.core.overview().camera_y;
    state.handle_overview_scroll_axis(0.0, 30.0);
    assert_eq!(state.core.overview().camera_y, f_cam_y_before);
    assert!(
        state.core.overview().camera_x > f_cam_x_before,
        "filtered wheel must pan centered single row horizontally"
    );
    state.dispatch(Action::OverviewFilterClear);
    state.dispatch(Action::OverviewJumpSection(1));
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.016, false);

    // 5. Shift+Left-Click pulls `ws2_wins[0]` from WS 2 into origin WS 1 and closes overview.
    let (sx2, sy2) = state.reconciler.overview_scroll_offset();
    let pull_card = state
        .core
        .overview()
        .cards
        .iter()
        .find(|c| c.window_id() == Some(target_win))
        .expect("ws2 card after jump")
        .clone();
    let pull_x = pull_card.cell_rect.x - sx2 + pull_card.cell_rect.width * 0.5;
    let pull_y = pull_card.cell_rect.y - sy2 + pull_card.cell_rect.height * 0.5;
    state.pointer_location = Point::from((f64::from(pull_x), f64::from(pull_y)));
    state.modifiers.shift = true;
    state.apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 200);
    state.modifiers.shift = false;
    assert!(!state.core.is_overview_active());
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(
        state.core.window(target_win).expect("pulled win").workspace,
        1
    );
    assert_eq!(state.core.focused_window(), Some(target_win));

    // 6. Re-open overview and left-click empty backdrop -> cancels back to origin.
    state.dispatch(Action::OpenOverview);
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.016, false);
    state.pointer_location = Point::from((4.0, 40.0));
    state.apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 300);
    assert!(!state.core.is_overview_active());
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(state.core.focused_window(), Some(target_win));
}

#[test]
fn overview_item_at_rejects_points_outside_focused_output_on_adjacent_monitors() {
    use kylver_core::OutputCoreState;

    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-overview-bounds-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    // Add an adjacent monitor to the right (x = 1280..2560) and one below (y = 720..1440).
    state.dispatch(Action::OutputAdded(OutputCoreState {
        id: OutputId(2),
        name: "DP-RIGHT".to_owned(),
        logical_rect: Rect::new(1280.0, 0.0, 1280.0, 720.0),
        scale_120: 120,
        transform: 0,
        insets: OutputInsets::default(),
        active_workspace: 2,
        prev_workspace: 2,
        mirror_of: None,
        enabled: true,
    }));
    state.dispatch(Action::OutputAdded(OutputCoreState {
        id: OutputId(3),
        name: "DP-BELOW".to_owned(),
        logical_rect: Rect::new(0.0, 720.0, 1280.0, 720.0),
        scale_120: 120,
        transform: 0,
        insets: OutputInsets::default(),
        active_workspace: 3,
        prev_workspace: 3,
        mirror_of: None,
        enabled: true,
    }));
    state.dispatch(Action::FocusOutput {
        id: OutputId::DEFAULT,
    });

    // Populate enough windows on WS 1 (3 rows) that cards overflow vertically below y=720
    // and horizontally beyond x=1280 when filtered.
    for i in 0..12 {
        let id = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id });
        state.dispatch(Action::WindowMetadataChanged {
            id,
            app_id: "foot".to_owned(),
            title: format!("Terminal {i}"),
        });
    }
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSelectIndex(0));
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.016, false);

    // Find a card whose scrolled rect extends beyond the focused output's bottom edge (y >= 720).
    let (sx, sy) = state.reconciler.overview_scroll_offset();
    let below_card = state
        .core
        .overview()
        .cards
        .iter()
        .find(|c| c.cell_rect.y - sy + c.cell_rect.height * 0.5 >= 720.0)
        .expect("expected card scrolled past focused output bottom edge");
    let below_x = below_card.cell_rect.x - sx + below_card.cell_rect.width * 0.5;
    let below_y = below_card.cell_rect.y - sy + below_card.cell_rect.height * 0.5;
    assert!(below_y >= 720.0);
    assert_eq!(
        state.overview_item_at(below_x, below_y),
        None,
        "click on monitor below focused output must NOT hit clipped-off overview card"
    );

    // Filter to a single horizontal row overflowing beyond x >= 1280 on the right monitor.
    state.dispatch(Action::OverviewSetFilter("terminal".to_owned()));
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.016, false);
    let (fsx, fsy) = state.reconciler.overview_scroll_offset();
    let right_card = state
        .core
        .overview()
        .cards
        .iter()
        .find(|c| c.cell_rect.x - fsx + c.cell_rect.width * 0.5 >= 1280.0)
        .expect("expected filtered card overflowing past focused output right edge");
    let right_x = right_card.cell_rect.x - fsx + right_card.cell_rect.width * 0.5;
    let right_y = right_card.cell_rect.y - fsy + right_card.cell_rect.height * 0.5;
    assert!(right_x >= 1280.0);
    assert_eq!(
        state.overview_item_at(right_x, right_y),
        None,
        "click on monitor right of focused output must NOT hit clipped-off filtered card"
    );
    // Also reject coordinates left of focused output.
    assert_eq!(state.overview_item_at(-10.0, 360.0), None);
}

#[test]
fn numlock_on_keypad_keys_type_into_overview_filter_instead_of_closing() {
    const EV_NUMLOCK: u32 = 69;
    const EV_KP1: u32 = 79;
    const EV_KPDOT: u32 = 83;

    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-overview-numlock-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let w1 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    state.dispatch(Action::WindowMetadataChanged {
        id: w1,
        app_id: "app.v1".to_owned(),
        title: "Release 1.0".to_owned(),
    });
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

#[test]
fn window_at_visual_does_not_phantom_hit_incoming_window_over_outgoing_region_mid_slide() {
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-slide-hit-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    // Place w1 on WS 1 and w2 on WS 2, both occupying the full viewport at rest.
    let w1 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    for _ in 0..80 {
        let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
    }
    state.dispatch(Action::SwitchWorkspace(2));
    let w2 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w2 });
    for _ in 0..100 {
        let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
    }
    state.dispatch(Action::SwitchWorkspace(1));
    for _ in 0..100 {
        let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
    }

    // Start slide WS 1 -> WS 2 and step briefly so w1 is still near the top (`y < 0..~500`)
    // while incoming w2 is near the bottom (`y > ~500`).
    state.dispatch(Action::SwitchWorkspace(2));
    assert!(state.reconciler.is_workspace_sliding());
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.02, true);

    let w2_desired = state.core.window(w2).expect("w2").desired_pose.rect;
    let w2_visual = state.visual_pose(w2).expect("w2 visual pose").rect;
    assert!(
        w2_visual.y > w2_desired.y + 100.0,
        "w2 must still be sliding up from below ({} vs {})",
        w2_visual.y,
        w2_desired.y
    );

    // Probe a point inside w2's un-offset `desired_pose` (which is currently occupied by
    // outgoing w1 near the top of the screen, strictly above incoming w2's live visual top).
    let probe_x = w2_desired.x + w2_desired.width * 0.5;
    let probe_y = w2_desired.y + 20.0;
    assert!(probe_y < w2_visual.y);
    assert!(
        state.core.window_at(probe_x, probe_y).is_some(),
        "sanity: un-offset core desired_pose contains probe point"
    );
    assert_eq!(
        state.window_at_visual(probe_x, probe_y),
        None,
        "window_at_visual must not fall back to un-offset core.window_at over outgoing region mid-slide"
    );

    // Probing inside incoming w2's live visual bounds still hits w2 accurately.
    let live_y = (w2_visual.y + 20.0).min(700.0);
    assert_eq!(
        state.window_at_visual(probe_x, live_y).map(|(id, _, _)| id),
        Some(w2)
    );
}

#[test]
fn overview_visual_pose_fallback_and_pose_ref_apply_scroll_offsets() {
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-ov-visual-pose-fallback".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let w1 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    state.dispatch(Action::SwitchWorkspace(2));
    let w2 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w2 });

    // Open overview on WS 2 (non-zero `camera_y` / `overview_scroll_offset().1`), then add
    // `w3` directly into `state.core` without reconciling so `reconciler.visual_pose(w3)` is
    // `None` and exercises the `KylverState::visual_pose` and `active_window_visual_pose_ref`
    // fallback paths!
    state.dispatch(Action::OpenOverview);
    let (sx, sy) = state.reconciler.overview_scroll_offset();
    assert!(sy.abs() > 10.0);

    let w3 = state.core.allocate_window_id();
    let _ = kylver_core::reduce(&mut state.core, Action::WindowAdded { id: w3 });
    assert!(state.reconciler.visual_pose(w3).is_none());

    let w3_desired = state.core.window(w3).expect("w3").desired_pose.clone();
    let w3_vis = state.visual_pose(w3).expect("fallback visual_pose");
    assert!((w3_vis.rect.x - (w3_desired.rect.x - sx)).abs() < 1e-4);
    assert!((w3_vis.rect.y - (w3_desired.rect.y - sy)).abs() < 1e-4);

    let w3_state = state.core.window(w3).expect("w3 state");
    let (pose_ref, ox, oy) = state
        .active_window_visual_pose_ref(w3_state, false)
        .expect("fallback pose ref");
    assert_eq!((ox, oy), (-sx, -sy));
    assert!((pose_ref.rect.x + ox - w3_vis.rect.x).abs() < 1e-4);
    assert!((pose_ref.rect.y + oy - w3_vis.rect.y).abs() < 1e-4);
}
