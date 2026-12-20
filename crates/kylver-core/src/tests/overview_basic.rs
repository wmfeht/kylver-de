// SPDX-License-Identifier: MIT

use super::*;

fn three_cards() -> (CompositorState, [WindowId; 3], [(f32, f32); 3]) {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce(&mut state, Action::SetTopInset(36));
    let windows @ [_, _, w3] = add_windows(&mut state);
    let sizes = window_sizes(&state, windows);
    // Enter overview: zero ConfigureWindow effects and exact rect widths/heights preserved.
    let open_fx = reduce(&mut state, Action::OpenOverview);
    assert!(state.is_overview_active());
    assert_no_configure(&open_fx);
    assert_eq!(state.overview().selected, Some(w3));
    assert_eq!(state.overview().cards.len(), 3);
    (state, windows, sizes)
}

#[test]
fn overview_scales_without_resizing_and_highlights_the_selection() {
    let (state, windows @ [_, w2, w3], before_sizes) = three_cards();
    assert_eq!(window_sizes(&state, windows), before_sizes);
    for id in windows {
        let pose = &state.window(id).expect("win").desired_pose;
        assert!(!pose.hidden);
        assert!(pose.scale < 1.0);
    }
    // Selected card has elevated z-index, full opacity, and scale lift relative to unselected
    // of matching dimensions.
    let sel_pose = &state.window(w3).expect("w3").desired_pose;
    let unsel_pose = &state.window(w2).expect("w2").desired_pose;
    assert_eq!((sel_pose.z_index, sel_pose.opacity), (50, 1.0));
    assert!((unsel_pose.opacity - 0.92).abs() < 1e-4);
    assert!((sel_pose.scale / unsel_pose.scale - 1.04).abs() < 1e-3);
}

#[test]
fn aligned_square_cards_and_their_labels_are_both_hit_targets() {
    let (state, _, _) = three_cards();
    // All cards on the same row share uniform square `cell_rect` height/top and identical `label_rect.y`.
    let cards = &state.overview().cards;
    let cell_side = cards[0].cell_rect.width;
    let label_y = cards[0].label_rect.y;
    for card in cards {
        assert!((card.cell_rect.width - cell_side).abs() < 1e-3);
        assert!((card.cell_rect.height - cell_side).abs() < 1e-3);
        assert!((card.label_rect.y - label_y).abs() < 1e-3);
    }
    // Hit-testing hits both card square/visual rect and label pill rect (at scrolled screen coords).
    let c1 = &cards[0];
    let sx = state.overview().camera_x;
    let sy = state.overview().camera_y;
    assert_eq!(
        state
            .overview()
            .hit_test_card_or_label(c1.visual_rect.x + 5.0 - sx, c1.visual_rect.y + 5.0 - sy),
        c1.window_id()
    );
    assert_eq!(
        state
            .overview()
            .hit_test_card_or_label(c1.label_rect.x + 5.0 - sx, c1.label_rect.y + 5.0 - sy),
        c1.window_id()
    );
}

fn assert_returned_to_origin(state: &CompositorState, windows: [WindowId; 3]) {
    assert!(!state.is_overview_active());
    assert_eq!(state.focused_window(), Some(windows[2]));
    assert_eq!(state.active_workspace_window_order(), windows);
}

#[test]
fn navigation_hover_scroll_cancel_and_in_place_confirm_avoid_reflow() {
    let (mut state, windows @ [w1, w2, w3], before_sizes) = three_cards();
    // Wrap selection forward (+1 wraps from w3 -> w1), hover, pan: still zero ConfigureWindow.
    let nav_fx = reduce(&mut state, Action::OverviewSelectDelta(1));
    assert_eq!(state.overview().selected, Some(w1));
    assert_no_configure(&nav_fx);
    let hover_fx = reduce(&mut state, Action::OverviewHoverWindow(Some(w2)));
    assert_eq!(state.overview().hovered, Some(w2));
    assert_no_configure(&hover_fx);
    // `manual_pan`, while `OverviewScrollY` sets `manual_scroll` with zero ConfigureWindow.
    let pan_unfiltered_fx = reduce(&mut state, Action::OverviewPanCamera(120.0));
    assert!(!state.overview().manual_pan);
    assert!(pan_unfiltered_fx.is_empty());
    let scroll_fx = reduce(&mut state, Action::OverviewScrollY(80.0));
    assert!(state.overview().manual_scroll);
    assert_no_configure(&scroll_fx);

    // Wrap backward (-1 from w1 -> w3) then close via ToggleOverview (Overview v2 cancels back
    // to origin window w3 in place without rearranging slot 0 or emitting ConfigureWindow).
    let _ = reduce(&mut state, Action::OverviewSelectDelta(-1));
    assert_eq!(state.overview().selected, Some(w3));
    let close_fx = reduce(&mut state, Action::ToggleOverview);
    assert_returned_to_origin(&state, windows);
    assert_eq!(state.window(w3).expect("w3").desired_pose.scale, 1.0);
    assert_eq!(window_sizes(&state, windows), before_sizes);
    assert_no_configure(&close_fx);
    // Re-opening and confirming w3 in place emits zero ConfigureWindow events on enter & exit.
    let reopen_fx = reduce(&mut state, Action::OpenOverview);
    assert_no_configure(&reopen_fx);
    let confirm_in_place_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert_returned_to_origin(&state, windows);
    assert_no_configure(&confirm_in_place_fx);
}

#[test]
fn overview_cancel_restores_origin_and_window_removal_leaves_empty_overview_open() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(w1));

    // Open overview on ws 1, preview ws 2, then cancel -> restores ws 1 & w1.
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    assert_eq!(state.overview().workspace, 2);
    assert_eq!(state.overview().selected, Some(w2));

    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    assert!(!state.is_overview_active());
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(w1));

    // Re-open on ws 1 and remove both windows -> overview stays open cleanly with 0 items.
    let _ = reduce(&mut state, Action::OpenOverview);
    assert!(state.is_overview_active());
    assert_eq!(state.overview().items, vec![w1, w2]);
    let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
    assert!(state.is_overview_active());
    assert_eq!(state.overview().items, vec![w2]);
    assert_eq!(state.overview().selected, Some(w2));
    let _ = reduce(&mut state, Action::WindowRemoved { id: w2 });
    assert!(state.is_overview_active());
    assert!(state.overview().items.is_empty());
    assert_eq!(state.overview().selected, None);
}

fn assert_synchronized(
    state: &CompositorState,
    workspace: u32,
    items: [WindowId; 2],
    selected: WindowId,
) {
    assert!(state.is_overview_active());
    assert_eq!(state.active_workspace(), workspace);
    let ov = state.overview();
    assert_eq!(ov.workspace, workspace);
    assert_eq!(ov.items, items);
    assert_eq!(ov.selected, Some(selected));
}

#[test]
fn switching_workspace_during_overview_keeps_overview_synchronized_without_cycling_layout() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let _ = reduce(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec!["kylver.master".to_owned(), "kylver.scroll".to_owned()],
            default_layout: "kylver.master".to_owned(),
        },
    );
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));

    let _ = reduce(&mut state, Action::OpenOverview);
    assert_synchronized(&state, 1, [w1, w2], w1);

    // Pressing SwitchWorkspace(1) while already on ws 1 in overview must NOT cycle layout.
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert_eq!(state.active_layout_id(), "kylver.master");

    // Direct SwitchWorkspace(2) while overview is active keeps all workspaces visible and
    // focuses ws 2's window in selection!
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    assert_synchronized(&state, 2, [w1, w2], w2);

    // FocusWorkspacePrevious while overview is active returns overview selection to ws 1!
    let _ = reduce(&mut state, Action::FocusWorkspacePrevious);
    assert_synchronized(&state, 1, [w1, w2], w1);
}

#[test]
fn removing_sole_remaining_output_does_not_panic_and_closes_overview() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::OpenOverview);
    assert!(state.is_overview_active());

    let _ = reduce(&mut state, Action::OutputRemoved { id: OutputId(1) });
    assert!(state.outputs().is_empty());
    assert!(!state.is_overview_active());

    // Subsequent actions with zero outputs remain safe and panic-free.
    let _ = reduce(&mut state, Action::Relayout);
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    assert_eq!(state.active_workspace(), 2);

    // Plugging in a fresh output cleanly adopts focus and restores focused window.
    let out2 = make_output(2, "DP-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1);
    let add_fx = reduce(&mut state, Action::OutputAdded(out2));
    assert!(add_fx.contains(&Effect::OutputFocusChanged {
        output: OutputId(2)
    }));
    assert_eq!(state.focused_output(), OutputId(2));
    assert_eq!(state.focused_window(), Some(w1));
}
