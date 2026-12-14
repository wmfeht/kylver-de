use super::*;

#[test]
fn overview_multimonitor_confirm_pull_and_cancel_with_floating_clamp() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let _ = reduce(&mut state, Action::SetTopInset(32));
    let out1 = OutputId::DEFAULT;
    let out2 = OutputId(2);
    let mut out2_spec = make_output(2, "DP-2", Rect::new(1280.0, 0.0, 1920.0, 1080.0), 2);
    out2_spec.insets = OutputInsets::new(32, 0, 0, 0);
    let _ = reduce(&mut state, Action::OutputAdded(out2_spec));

    // Add w1 (ws 1 on out1), then add w2 & w3 + floating f2 on ws 2 (out2).
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

    let _ = reduce(&mut state, Action::FocusOutput { id: out2 });
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let f2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
    let _ = reduce(&mut state, Action::WindowAdded { id: f2 });
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: f2,
            // Placed near bottom-right of 1920x1080 out2 (well outside 1280x720 out1).
            rect: Rect::new(2600.0, 700.0, 600.0, 350.0),
        },
    );
    let _ = reduce(&mut state, Action::FocusOutput { id: out1 });
    assert_eq!(state.focused_output(), out1);
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(w1));

    // 1. Open overview on out1, preview ws 2 (out2), then Cancel -> stays on out1/ws 1/w1.
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    assert_eq!(state.overview().workspace, 2);
    assert_eq!(state.focused_output(), out1);
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    assert_eq!(state.focused_output(), out1);
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(w1));
    assert_eq!(state.workspace_window_order(2), vec![w2, w3, f2]);

    // 2. Open overview on out1, preview ws 2, select w3, and Confirm -> switches focus to
    // out2 / ws 2 and focuses w3 IN PLACE (w2 remains slot 0!).
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w3));
    let confirm_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(confirm_fx.contains(&Effect::OutputFocusChanged { output: out2 }));
    assert_eq!(state.focused_output(), out2);
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), Some(w3));
    assert_eq!(state.workspace_window_order(2), vec![w2, w3, f2]);

    // 3. Return to out1, open overview, preview ws 2, select floating f2, and PullToCurrent ->
    // pulls f2 to out1/ws 1, keeps floating == true, and clamps floating_rect into out1's
    // usable area (0..1280, 32..720).
    let _ = reduce(&mut state, Action::FocusOutput { id: out1 });
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    let _ = reduce(&mut state, Action::OverviewSelectWindow(f2));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::PullToCurrent,
        },
    );
    assert_eq!(state.focused_output(), out1);
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(f2));
    let f2_win = state.window(f2).expect("f2");
    assert_eq!(f2_win.workspace, 1);
    assert!(f2_win.floating);
    let rect = f2_win.floating_rect.expect("clamped floating rect");
    assert!(rect.x >= 0.0 && rect.x + rect.width <= 1280.0);
    assert!(rect.y >= 32.0 && rect.y + rect.height <= 720.0);

    // 4. Stashed windows are excluded from OutputRemoved workspace migration, and unstashing
    //    a stashed floating window after its origin output was removed clamps its floating
    //    rect (and pre_maximize_floating_rect) cleanly into the destination output's usable area.
    let _ = reduce(&mut state, Action::FocusOutput { id: out2 });
    let f_stash = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: f_stash });
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: f_stash,
            rect: Rect::new(2600.0, 700.0, 600.0, 350.0),
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: f_stash,
            maximized: true,
        },
    );
    let _ = reduce(&mut state, Action::StashWindow(f_stash));
    let _ = reduce(&mut state, Action::StashWindow(w2));
    let _ = reduce(&mut state, Action::OutputRemoved { id: out2 });
    assert!(state.is_window_stashed(w2));
    assert!(state.is_window_stashed(f_stash));
    assert!(!state.workspace_window_order(1).contains(&w2));
    assert!(!state.workspace_window_order(2).contains(&w2));

    // Now ws 2 was reassigned to out1 (`src_output == dest_output == out1`), yet f_stash's
    // saved rects still have out2's coordinates (x >= 1280). Unstashing onto ws 1 must clamp
    // both `floating_rect` and `pre_maximize_floating_rect` cleanly inside out1's usable area!
    let _ = reduce(
        &mut state,
        Action::UnstashWindow {
            id: f_stash,
            target_workspace: 1,
        },
    );
    let unstashed = state.window(f_stash).expect("f_stash");
    assert!(!unstashed.stashed);
    assert!(unstashed.floating);
    let f_rect = unstashed.floating_rect.expect("clamped floating rect");
    assert!(
        f_rect.x >= 0.0 && f_rect.x + f_rect.width <= 1280.0,
        "floating_rect X out of out1 usable bounds: {f_rect:?}"
    );
    assert!(
        f_rect.y >= 32.0 && f_rect.y + f_rect.height <= 720.0,
        "floating_rect Y out of out1 usable bounds: {f_rect:?}"
    );
    let pre_rect = unstashed
        .pre_maximize_floating_rect
        .expect("clamped pre_maximize_floating_rect");
    assert!(
        pre_rect.x >= 0.0 && pre_rect.x + pre_rect.width <= 1280.0,
        "pre_maximize_floating_rect X out of out1 usable bounds: {pre_rect:?}"
    );
    assert!(
        pre_rect.y >= 32.0 && pre_rect.y + pre_rect.height <= 720.0,
        "pre_maximize_floating_rect Y out of out1 usable bounds: {pre_rect:?}"
    );
}

#[test]
fn toggle_overview_cancels_without_rearranging_and_opens_on_empty_desktop() {
    let mut state = CompositorState::new(Size::new(1280, 720));

    // 0-window desktop: Mod+O opens cleanly and stays open until toggled/cancelled.
    let open_empty_fx = reduce(&mut state, Action::ToggleOverview);
    assert!(state.is_overview_active());
    assert!(state.overview().items.is_empty());
    assert_eq!(state.overview().selected, None);
    assert!(
        !open_empty_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
    let close_empty_fx = reduce(&mut state, Action::ToggleOverview);
    assert!(!state.is_overview_active());
    assert!(
        !close_empty_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );

    // With 3 windows: Mod+O opens, selecting w2 and pressing Mod+O again CANCELS back to
    // origin_window (w3) without rearranging slot 0 and with zero ConfigureWindow effects.
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
    assert_eq!(state.focused_window(), Some(w3));
    assert_eq!(state.workspace_window_order(1), vec![w1, w2, w3]);

    let _ = reduce(&mut state, Action::ToggleOverview);
    assert!(state.is_overview_active());
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w2));
    assert_eq!(state.overview().selected, Some(w2));
    let cancel_fx = reduce(&mut state, Action::ToggleOverview);
    assert!(!state.is_overview_active());
    assert_eq!(state.focused_window(), Some(w3));
    assert_eq!(state.workspace_window_order(1), vec![w1, w2, w3]);
    assert!(
        !cancel_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );

    // ToggleStashSelectedInOverview stashes and unstashes while staying in overview with zero
    // ConfigureWindow effects.
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w2));
    let stash_ov_fx = reduce(&mut state, Action::ToggleStashSelectedInOverview);
    assert!(state.is_overview_active());
    assert!(state.is_window_stashed(w2));
    assert!(stash_ov_fx.contains(&Effect::EvaluateWindowStashSuspend { id: w2 }));
    assert!(
        !stash_ov_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );

    let unstash_ov_fx = reduce(&mut state, Action::ToggleStashSelectedInOverview);
    assert!(state.is_overview_active());
    assert!(!state.is_window_stashed(w2));
    assert!(unstash_ov_fx.contains(&Effect::ResumeStashedWindow { id: w2 }));
    assert!(
        !unstash_ov_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
}

#[test]
fn global_overview_sections_order_empty_origin_and_2d_spatial_navigation_with_column_affinity() {
    // 1920x1080 -> 5 columns per row.
    // WS 1: 4 windows (row 0: [w1, w2, w3, w4])
    // WS 2: empty origin workspace (still shown as empty placeholder with ACTIVE badge!)
    // WS 3: 1 window (row 0: [w5])
    // WS 4: 4 windows (row 0: [w6, w7, w8, w9])
    // STASH: 2 windows (row 0: [w10, w11])
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let add = |st: &mut CompositorState, ws: u32, title: &str| {
        let _ = reduce(st, Action::SwitchWorkspace(ws));
        let id = st.allocate_window_id();
        let _ = reduce(st, Action::WindowAdded { id });
        let _ = reduce(
            st,
            Action::WindowMetadataChanged {
                id,
                app_id: "foot".to_owned(),
                title: title.to_owned(),
            },
        );
        id
    };

    let w1 = add(&mut state, 1, "W1");
    let w2 = add(&mut state, 1, "W2");
    let w3 = add(&mut state, 1, "W3");
    let w4 = add(&mut state, 1, "W4");
    let w5 = add(&mut state, 3, "W5");
    let w6 = add(&mut state, 4, "W6");
    let w7 = add(&mut state, 4, "W7");
    let w8 = add(&mut state, 4, "W8");
    let w9 = add(&mut state, 4, "W9");
    let w10 = add(&mut state, 5, "S1");
    let w11 = add(&mut state, 5, "S2");
    let _ = reduce(&mut state, Action::StashWindow(w10));
    let _ = reduce(&mut state, Action::StashWindow(w11));

    // Switch to empty WS 2 and open overview!
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let open_fx = reduce(&mut state, Action::OpenOverview);
    assert!(
        !open_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );

    let ov = state.overview();
    assert!(ov.active);
    // Sections: WS 1, WS 2 (empty ACTIVE), WS 3, WS 4, STASH (WS 5 omitted because empty & not origin!)
    assert_eq!(ov.sections.len(), 5);
    assert_eq!(ov.sections[0].label, "WORKSPACE 1");
    assert!(!ov.sections[0].is_empty_placeholder);
    assert_eq!(ov.sections[1].label, "WORKSPACE 2");
    assert_eq!(ov.sections[1].badge.as_deref(), Some("ACTIVE"));
    assert!(ov.sections[1].is_empty_placeholder);
    assert_eq!(ov.sections[2].label, "WORKSPACE 3");
    assert_eq!(ov.sections[3].label, "WORKSPACE 4");
    assert_eq!(ov.sections[4].label, "STASH");

    // Select w4 (WS 1, col 3), then press Down -> lands on w5 (WS 3, col 0), preserving
    // preferred_col = 3, then press Down again -> lands back on col 3 (w9 in WS 4)!
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w4));
    assert_eq!(state.overview().preferred_col, Some(3));
    let cam_ws1 = state.overview().camera_y;

    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Down),
    );
    assert_eq!(state.overview().selected, Some(w5));
    assert_eq!(state.overview().preferred_col, Some(3));
    assert!(state.overview().camera_y > cam_ws1);

    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Down),
    );
    assert_eq!(
        state.overview().selected,
        Some(w9),
        "preferred_col=3 must be preserved across the 1-item intermediate section"
    );
    assert_eq!(state.overview().preferred_col, Some(3));

    // Down into STASH (2 items -> clamped to col 1 = w11), preferred_col still 3!
    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Down),
    );
    assert_eq!(state.overview().selected, Some(w11));
    assert_eq!(state.overview().preferred_col, Some(3));

    // Manual vertical scroll sets `manual_scroll = true`; OverviewJumpSection(-1) jumps to
    // WS 4 col 3 (w9) and clears `manual_scroll = false`!
    let _ = reduce(&mut state, Action::OverviewScrollY(-200.0));
    assert!(state.overview().manual_scroll);
    let _ = reduce(&mut state, Action::OverviewJumpSection(-1));
    assert!(!state.overview().manual_scroll);
    assert_eq!(state.overview().selected, Some(w9));

    // Left/Right step linearly in reading order, updating preferred_col, and clamp at ends.
    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Left),
    );
    assert_eq!(state.overview().selected, Some(w8));
    assert_eq!(state.overview().preferred_col, Some(2));
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w1));
    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Left),
    );
    assert_eq!(state.overview().selected, Some(w1));
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w11));
    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Right),
    );
    assert_eq!(state.overview().selected, Some(w11));
    // Silence unused bindings check
    assert!(state.window(w2).is_some() && state.window(w3).is_some());
    assert!(state.window(w6).is_some() && state.window(w7).is_some());
    assert!(state.window(w10).is_some());
}

#[test]
fn ghost_app_cards_trigger_on_weak_or_empty_window_match_and_emit_launch_desktop_app() {
    let mut state = CompositorState::new(Size::new(1600, 900));
    let w_weak = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w_weak });
    let _ = reduce(
        &mut state,
        Action::WindowMetadataChanged {
            id: w_weak,
            app_id: "org.mozilla.firefox".to_owned(),
            title: "GitHub - issue merge pr".to_owned(),
        },
    );
    let w_stash = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w_stash });
    let _ = reduce(
        &mut state,
        Action::WindowMetadataChanged {
            id: w_stash,
            app_id: "foot".to_owned(),
            title: "Terminal".to_owned(),
        },
    );
    let _ = reduce(&mut state, Action::StashWindow(w_stash));

    let catalog = vec![
        AppCatalogEntry {
            desktop_id: "org.gimp.GIMP".to_owned(),
            name: "GIMP".to_owned(),
            generic_name: "Image Editor".to_owned(),
            app_id: "gimp".to_owned(),
            keywords: vec!["photo".to_owned()],
            exec_basename: "gimp".to_owned(),
            icon_name: "gimp".to_owned(),
            icon_path: None,
            pinned: false,
            recent_rank: 10,
        },
        AppCatalogEntry {
            desktop_id: "firefox".to_owned(),
            name: "Firefox".to_owned(),
            generic_name: "Web Browser".to_owned(),
            app_id: "org.mozilla.firefox".to_owned(),
            keywords: vec!["browser".to_owned()],
            exec_basename: "firefox".to_owned(),
            icon_name: "firefox".to_owned(),
            icon_path: None,
            pinned: true,
            recent_rank: 50,
        },
    ];
    let _ = reduce(&mut state, Action::SyncAppCatalog(catalog));
    assert_eq!(state.app_catalog().len(), 2);

    let _ = reduce(&mut state, Action::OpenOverview);
    assert!(!state.overview().sections.is_empty());

    // 1. Typing "gimp": w_weak is a weak match (< 300) -> ghost card prepended at index 0 &
    //    auto-selected, weak window placed at index 1, sections hidden!
    let filter_fx = reduce(&mut state, Action::OverviewSetFilter("gimp".to_owned()));
    assert!(
        !filter_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
    assert!(state.overview().sections.is_empty());
    assert_eq!(
        state.overview().filtered_items,
        vec![
            OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()),
            OverviewItemId::Window(w_weak),
        ]
    );
    assert_eq!(
        state.overview().selected_item,
        Some(OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()))
    );
    assert_eq!(state.overview().selected, None);

    // ToggleStashSelectedInOverview is a strict no-op on a ghost card.
    let stash_noop = reduce(&mut state, Action::ToggleStashSelectedInOverview);
    assert!(stash_noop.is_empty());

    // Right / Down steps to the weak window match, Left / Up steps back to ghost 0.
    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Down),
    );
    assert_eq!(state.overview().selected, Some(w_weak));
    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Up),
    );
    assert_eq!(
        state.overview().selected_item,
        Some(OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()))
    );

    // Strong window match ("firefox" >= 300) suppresses ghost cards completely!
    let _ = reduce(&mut state, Action::OverviewSetFilter("firefox".to_owned()));
    assert_eq!(
        state.overview().filtered_items,
        vec![OverviewItemId::Window(w_weak)]
    );
    assert_eq!(state.overview().selected, Some(w_weak));
    assert_eq!(
        state.overview().cards[0].origin_badge.as_deref(),
        Some("WS 1")
    );

    // Clearing filter restores multi-workspace vertical grid with dividers.
    let _ = reduce(&mut state, Action::OverviewFilterClear);
    assert_eq!(state.overview().sections.len(), 2); // WS 1 + STASH

    // Confirm on ghost card closes overview back to origin and emits LaunchDesktopApp!
    let _ = reduce(&mut state, Action::OverviewSetFilter("gimp".to_owned()));
    let launch_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(!state.is_overview_active());
    assert!(launch_fx.contains(&Effect::LaunchDesktopApp {
        desktop_id: "org.gimp.GIMP".to_owned(),
        target_workspace: 1,
        target_output: OutputId::DEFAULT,
    }));

    // PullToCurrent on ghost card also emits LaunchDesktopApp targeting origin!
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSetFilter("gimp".to_owned()));
    let pull_launch_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::PullToCurrent,
        },
    );
    assert!(!state.is_overview_active());
    assert!(pull_launch_fx.contains(&Effect::LaunchDesktopApp {
        desktop_id: "org.gimp.GIMP".to_owned(),
        target_workspace: 1,
        target_output: OutputId::DEFAULT,
    }));
}

#[test]
fn empty_origin_workspace_2d_nav_filter_clear_and_wrapped_section_jump_boundary() {
    // 1280x720 -> 4 columns per row.
    // WS 1: 6 windows (row 0: [w1..w4], row 1: [w5, w6])
    // WS 2: empty origin workspace!
    // WS 3: 6 windows (row 0: [w7..w10], row 1: [w11, w12])
    let mut state = CompositorState::new(Size::new(1280, 720));
    let add = |st: &mut CompositorState, ws: u32, title: &str| {
        let _ = reduce(st, Action::SwitchWorkspace(ws));
        let id = st.allocate_window_id();
        let _ = reduce(st, Action::WindowAdded { id });
        let _ = reduce(
            st,
            Action::WindowMetadataChanged {
                id,
                app_id: "foot".to_owned(),
                title: title.to_owned(),
            },
        );
        id
    };

    let w1 = add(&mut state, 1, "Alpha 1");
    let _w2 = add(&mut state, 1, "Alpha 2");
    let _w3 = add(&mut state, 1, "Alpha 3");
    let _w4 = add(&mut state, 1, "Alpha 4");
    let w5 = add(&mut state, 1, "Alpha 5");
    let w6 = add(&mut state, 1, "Alpha 6");
    let w7 = add(&mut state, 3, "Beta 1");
    let _w8 = add(&mut state, 3, "Beta 2");
    let _w9 = add(&mut state, 3, "Beta 3");
    let _w10 = add(&mut state, 3, "Beta 4");
    let w11 = add(&mut state, 3, "Beta 5");
    let _w12 = add(&mut state, 3, "Beta 6");

    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::OpenOverview);
    assert_eq!(state.overview().selected_item, None);
    let cam_y_empty_origin = state.overview().camera_y;

    // 1. From empty WS 2, `Down` must enter WS 3 (first section below), NOT WS 1!
    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Down),
    );
    assert_eq!(state.overview().selected, Some(w7));

    // 2. From empty WS 2, `Up` must enter the last row of WS 1 (w5, col 0)!
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Up),
    );
    assert_eq!(state.overview().selected, Some(w5));

    // 3. From empty WS 2, `Left` enters last card of WS 1 (w6); `Right` enters first card of WS 3 (w7).
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Left),
    );
    assert_eq!(state.overview().selected, Some(w6));

    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Right),
    );
    assert_eq!(state.overview().selected, Some(w7));

    // 4. Clearing filter on empty `origin_workspace` restores `selected_item = None` and
    //    re-centers empty WS 2!
    let _ = reduce(&mut state, Action::OverviewSetFilter("alpha".to_owned()));
    assert_eq!(state.overview().selected, Some(w1));
    let _ = reduce(&mut state, Action::OverviewFilterClear);
    assert_eq!(state.overview().selected_item, None);
    assert!(
        (state.overview().camera_y - cam_y_empty_origin).abs() < 1e-3,
        "clearing filter on empty origin_workspace must re-center empty WS 2"
    );

    // 5. `OverviewJumpSection` on wrapped `row_in_section > 0` at first/last populated section
    //    must be a clean no-op (must NOT snap back to row 0!).
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w5)); // WS 1, row 1
    let _ = reduce(&mut state, Action::OverviewJumpSection(-1));
    assert_eq!(
        state.overview().selected,
        Some(w5),
        "OverviewJumpSection(-1) at first populated section must not jump back to row 0"
    );
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w11)); // WS 3, row 1
    let _ = reduce(&mut state, Action::OverviewJumpSection(1));
    assert_eq!(
        state.overview().selected,
        Some(w11),
        "OverviewJumpSection(+1) at last populated section must not jump back to row 0"
    );
}

#[test]
fn sync_app_catalog_deduplicates_by_desktop_id_and_skips_empty_ids() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let entry = |id: &str, name: &str| AppCatalogEntry {
        desktop_id: id.to_owned(),
        name: name.to_owned(),
        generic_name: String::new(),
        app_id: id.to_owned(),
        keywords: Vec::new(),
        exec_basename: id.to_owned(),
        icon_name: id.to_owned(),
        icon_path: None,
        pinned: false,
        recent_rank: 0,
    };
    let _ = reduce(
        &mut state,
        Action::SyncAppCatalog(vec![
            entry("", "Blank"),
            entry("gimp", "GIMP Primary"),
            entry("gimp", "GIMP Duplicate"),
            entry("firefox", "Firefox"),
        ]),
    );
    assert_eq!(state.app_catalog().len(), 2);
    assert_eq!(state.app_catalog()[0].desktop_id, "gimp");
    assert_eq!(state.app_catalog()[0].name, "GIMP Primary");
    assert_eq!(state.app_catalog()[1].desktop_id, "firefox");
}

#[test]
fn overview_pull_promotes_selected_tiled_window_while_confirm_focuses_in_place() {
    for layout_id in [DEFAULT_LAYOUT_ID, DWINDLE_LAYOUT_ID] {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let _ = reduce(
            &mut state,
            Action::SetAvailableLayouts {
                layouts: vec![
                    DEFAULT_LAYOUT_ID.to_owned(),
                    DWINDLE_LAYOUT_ID.to_owned(),
                    "kylver.scroll".to_owned(),
                    FLOATING_LAYOUT_ID.to_owned(),
                ],
                default_layout: layout_id.to_owned(),
            },
        );
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let w3 = state.allocate_window_id();
        for id in [w1, w2, w3] {
            let _ = reduce(&mut state, Action::WindowAdded { id });
        }
        let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
        assert_eq!(state.active_workspace_window_order(), vec![w1, w2, w3]);
        let initial_primary_rect = state.window(w1).expect("w1").desired_pose.rect;
        let initial_w2_rect = state.window(w2).expect("w2").desired_pose.rect;
        let initial_w3_rect = state.window(w3).expect("w3").desired_pose.rect;
        assert_ne!(initial_primary_rect, initial_w3_rect);

        // Overview v2: Confirm (Enter) focuses w3 IN PLACE without rearranging slot 0.
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSelectWindow(w3));
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
        );
        assert!(!state.is_overview_active());
        assert_eq!(state.focused_window(), Some(w3), "{layout_id}");
        assert_eq!(
            state.active_workspace_window_order(),
            vec![w1, w2, w3],
            "{layout_id}: Confirm must focus w3 in place without promoting slot 0"
        );

        // PullToCurrent (Shift+Enter) inserts w3 at tiled[0], shifting old slot 0 (w1) -> slot 1
        // and preserving relative order of remaining tiled windows (w2 -> slot 2).
        let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSelectWindow(w3));
        let pull_fx = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::PullToCurrent,
            },
        );
        assert!(!state.is_overview_active());
        assert_eq!(state.focused_window(), Some(w3), "{layout_id}");
        assert_eq!(
            state.active_workspace_window_order(),
            vec![w3, w1, w2],
            "{layout_id}: PullToCurrent on w3 must insert it at tiled[0] shifting w1 -> slot 1"
        );
        assert_eq!(
            state.window(w3).expect("w3").desired_pose.rect,
            initial_primary_rect,
            "{layout_id}: promoted w3 must occupy primary rect"
        );
        assert_eq!(
            state.window(w1).expect("w1").desired_pose.rect,
            initial_w2_rect,
            "{layout_id}: shifted w1 must occupy former slot 1 rect"
        );
        assert_eq!(
            state.window(w2).expect("w2").desired_pose.rect,
            initial_w3_rect,
            "{layout_id}: shifted w2 must occupy former slot 2 rect"
        );
        assert!(
            pull_fx.iter().any(|e| matches!(
                e,
                Effect::ConfigureWindow {
                    id,
                    activated: true,
                    ..
                } if *id == w3
            )),
            "{layout_id}: promoted w3 must receive ConfigureWindow"
        );

        // Pulling a window that is ALREADY in tiled[0] is a no-op on order.
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSelectWindow(w3));
        let noop_fx = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::PullToCurrent,
            },
        );
        assert_eq!(
            state.active_workspace_window_order(),
            vec![w3, w1, w2],
            "{layout_id}: pulling already-primary window must not change order"
        );
        assert!(
            !noop_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. })),
            "{layout_id}: pulling already-primary focused window needs no ConfigureWindow"
        );

        // Cancelling overview (Cancel) after selecting w1 preserves order and focus.
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSelectWindow(w1));
        let cancel_fx = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            },
        );
        assert_eq!(state.focused_window(), Some(w3), "{layout_id}");
        assert_eq!(
            state.active_workspace_window_order(),
            vec![w3, w1, w2],
            "{layout_id}: cancelled overview must not reorder windows"
        );
        assert!(
            !cancel_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. })),
            "{layout_id}: cancelled overview must emit zero ConfigureWindow events"
        );

        // Cross-workspace Confirm focuses ws2_b in place without rearranging ws 2 or ws 1.
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let ws2_a = state.allocate_window_id();
        let ws2_b = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: ws2_a });
        let _ = reduce(&mut state, Action::WindowAdded { id: ws2_b });
        let _ = reduce(&mut state, Action::FocusWindow { id: ws2_a });
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));

        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
        let _ = reduce(&mut state, Action::OverviewSelectWindow(ws2_b));
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
        );
        assert_eq!(state.active_workspace(), 2, "{layout_id}");
        assert_eq!(state.focused_window(), Some(ws2_b), "{layout_id}");
        assert_eq!(
            state.workspace_window_order(2),
            vec![ws2_a, ws2_b],
            "{layout_id}: cross-workspace confirm must focus ws2_b in place on ws 2"
        );
        assert_eq!(
            state.workspace_window_order(1),
            vec![w3, w1, w2],
            "{layout_id}: origin workspace 1 order must remain untouched"
        );
    }

    // Verify spring reconciliation animates cleanly out of overview into the promoted slot.
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    let primary_rect = state.window(w1).expect("w1").desired_pose.rect;
    let stack_rect = state.window(w2).expect("w2").desired_pose.rect;

    let mut reconciler = SpringReconciler::new(SpringConfig::default());
    for _ in 0..240 {
        if !reconciler.reconcile(&state, 1.0 / 60.0) {
            break;
        }
    }
    let _ = reduce(&mut state, Action::OpenOverview);
    for _ in 0..240 {
        if !reconciler.reconcile(&state, 1.0 / 60.0) {
            break;
        }
    }
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w2));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::PullToCurrent,
        },
    );
    assert!(reconciler.reconcile(&state, 1.0 / 60.0));
    for _ in 0..240 {
        if !reconciler.reconcile(&state, 1.0 / 60.0) {
            break;
        }
    }
    assert!(!reconciler.is_animating());
    let w2_pose = reconciler.visual_pose(w2).expect("w2 pose");
    let w1_pose = reconciler.visual_pose(w1).expect("w1 pose");
    assert_eq!(w2_pose.rect, primary_rect);
    assert_eq!(w2_pose.scale, 1.0);
    assert_eq!(w1_pose.rect, stack_rect);
    assert_eq!(w1_pose.scale, 1.0);
}

#[test]
fn overview_confirm_and_pull_preserve_floating_and_scroll_semantics() {
    // 1. Floating windows confirmed from overview on master/dwindle raise to top of z-order
    //    without disturbing tiled order; PullToCurrent on tiled w2 inserts w2 at slot 0.
    for layout_id in [DEFAULT_LAYOUT_ID, DWINDLE_LAYOUT_ID] {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let _ = reduce(
            &mut state,
            Action::SetAvailableLayouts {
                layouts: vec![DEFAULT_LAYOUT_ID.to_owned(), DWINDLE_LAYOUT_ID.to_owned()],
                default_layout: layout_id.to_owned(),
            },
        );
        let f1 = state.allocate_window_id();
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        for id in [f1, w1, w2] {
            let _ = reduce(&mut state, Action::WindowAdded { id });
        }
        let _ = reduce(&mut state, Action::ToggleFloating { id: f1 });
        let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
        assert_eq!(state.active_workspace_window_order(), vec![f1, w1, w2]);

        // Confirming floating f1 keeps tiled order [w1, w2] intact.
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSelectWindow(f1));
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
        );
        assert_eq!(state.focused_window(), Some(f1), "{layout_id}");
        assert!(state.window(f1).expect("f1").floating, "{layout_id}");
        let tiled_after_float: Vec<WindowId> = state
            .active_workspace_window_order()
            .into_iter()
            .filter(|id| !state.window(*id).expect("w").floating)
            .collect();
        assert_eq!(
            tiled_after_float,
            vec![w1, w2],
            "{layout_id}: confirming floating window must not reorder tiled windows"
        );

        // Pulling tiled w2 inserts w2 before w1 in tiled order.
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSelectWindow(w2));
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::PullToCurrent,
            },
        );
        assert_eq!(state.focused_window(), Some(w2), "{layout_id}");
        let tiled_after_pull: Vec<WindowId> = state
            .active_workspace_window_order()
            .into_iter()
            .filter(|id| !state.window(*id).expect("w").floating)
            .collect();
        assert_eq!(
            tiled_after_pull,
            vec![w2, w1],
            "{layout_id}: PullToCurrent on tiled w2 must insert it ahead of w1"
        );
    }

    // 2. `kylver.scroll` preserves window order on Confirm and PullToCurrent.
    {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let _ = reduce(
            &mut state,
            Action::SetAvailableLayouts {
                layouts: vec![
                    DEFAULT_LAYOUT_ID.to_owned(),
                    "kylver.scroll".to_owned(),
                    FLOATING_LAYOUT_ID.to_owned(),
                ],
                default_layout: "kylver.scroll".to_owned(),
            },
        );
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let w3 = state.allocate_window_id();
        for id in [w1, w2, w3] {
            let _ = reduce(&mut state, Action::WindowAdded { id });
        }
        let _ = reduce(&mut state, Action::FocusWindow { id: w1 });

        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSelectWindow(w3));
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
        );
        assert_eq!(state.focused_window(), Some(w3));
        assert_eq!(
            state.active_workspace_window_order(),
            vec![w1, w2, w3],
            "kylver.scroll must preserve window order on confirm"
        );
    }

    // 3. Cross-workspace confirm from `kylver.master` (ws 1) to `kylver.scroll` (ws 2)
    //    respects the target workspace's layout and does not reorder ws 2.
    let mut state = CompositorState::new(Size::new(1280, 720));
    let _ = reduce(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec![DEFAULT_LAYOUT_ID.to_owned(), "kylver.scroll".to_owned()],
            default_layout: DEFAULT_LAYOUT_ID.to_owned(),
        },
    );
    let ws1_a = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: ws1_a });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(
        &mut state,
        Action::SetWorkspaceLayout("kylver.scroll".to_owned()),
    );
    let ws2_a = state.allocate_window_id();
    let ws2_b = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: ws2_a });
    let _ = reduce(&mut state, Action::WindowAdded { id: ws2_b });
    let _ = reduce(&mut state, Action::FocusWindow { id: ws2_a });
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));

    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    let _ = reduce(&mut state, Action::OverviewSelectWindow(ws2_b));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), Some(ws2_b));
    assert_eq!(state.workspace_window_order(2), vec![ws2_a, ws2_b]);
}
