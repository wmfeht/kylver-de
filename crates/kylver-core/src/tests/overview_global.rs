// SPDX-License-Identifier: MIT

use super::*;

fn two_outputs() -> (CompositorState, [WindowId; 4]) {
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
    let [w2, w3, f2] = add_windows(&mut state);
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: f2,
            // Placed near bottom-right of 1920x1080 out2 (well outside 1280x720 out1).
            rect: Rect::new(2600.0, 700.0, 600.0, 350.0),
        },
    );
    let _ = reduce(&mut state, Action::FocusOutput { id: out1 });
    assert_origin(&state, w1);
    (state, [w1, w2, w3, f2])
}

fn assert_origin(state: &CompositorState, focused: WindowId) {
    assert_eq!(state.focused_output(), OutputId::DEFAULT);
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(focused));
}

fn assert_inside_primary(rect: Rect) {
    assert!(rect.x >= 0.0 && rect.x + rect.width <= 1280.0, "{rect:?}");
    assert!(rect.y >= 32.0 && rect.y + rect.height <= 720.0, "{rect:?}");
}

#[test]
fn cancelling_remote_selection_restores_origin_and_keeps_order() {
    let (mut state, [w1, w2, w3, f2]) = two_outputs();
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    assert_eq!(state.overview().workspace, 2);
    assert_eq!(state.focused_output(), OutputId::DEFAULT);
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    assert_origin(&state, w1);
    assert_eq!(
        state.workspace_window_order_on(OutputId(2), 2),
        vec![w2, w3, f2]
    );
}

fn confirmed_remote_tile() -> (CompositorState, [WindowId; 4]) {
    let (mut state, windows @ [_, _, w3, _]) = two_outputs();
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w3));
    let confirm_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    super::multi_output::assert_output_focus(&state, &confirm_fx, OutputId(2));
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), Some(w3));
    (state, windows)
}

#[test]
fn confirming_remote_tile_changes_output_without_reordering() {
    let (state, [_, w2, w3, f2]) = confirmed_remote_tile();
    assert_eq!(state.workspace_window_order(2), vec![w2, w3, f2]);
}

#[test]
fn pulling_remote_float_clamps_to_smaller_origin_output() {
    let (mut state, [w1, _, _, f2]) = confirmed_remote_tile();
    let _ = reduce(
        &mut state,
        Action::FocusOutput {
            id: OutputId::DEFAULT,
        },
    );
    assert_origin(&state, w1);
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    let _ = reduce(&mut state, Action::OverviewSelectWindow(f2));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::PullToCurrent,
        },
    );
    assert_origin(&state, f2);
    let f2_win = state.window(f2).expect("f2");
    assert_eq!(f2_win.workspace, 1);
    assert!(f2_win.floating);
    let rect = f2_win.floating_rect.expect("clamped floating rect");
    assert_inside_primary(rect);
}

#[test]
fn unplugging_stash_origin_preserves_stash_and_clamps_both_restore_rects() {
    let (mut state, [_, w2, _, _]) = two_outputs();
    let out2 = OutputId(2);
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
    let _ = maximize_window(&mut state, f_stash);
    let _ = reduce(&mut state, Action::StashWindow(f_stash));
    let _ = reduce(&mut state, Action::StashWindow(w2));
    let _ = reduce(&mut state, Action::OutputRemoved { id: out2 });
    assert!(state.is_window_stashed(w2));
    assert!(state.is_window_stashed(f_stash));
    for ws in [1, 2] {
        assert!(!state.workspace_window_order(ws).contains(&w2));
    }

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
    assert_inside_primary(f_rect);
    let pre_rect = unstashed
        .pre_maximize_floating_rect
        .expect("clamped pre_maximize_floating_rect");
    assert_inside_primary(pre_rect);
}

#[test]
fn toggle_overview_cancels_without_rearranging_and_opens_on_empty_desktop() {
    let mut state = CompositorState::new(Size::new(1280, 720));

    // 0-window desktop: Mod+O opens cleanly and stays open until toggled/cancelled.
    let open_empty_fx = reduce(&mut state, Action::ToggleOverview);
    assert!(state.is_overview_active());
    assert!(state.overview().items.is_empty());
    assert_eq!(state.overview().selected, None);
    assert_no_configure(&open_empty_fx);
    let close_empty_fx = reduce(&mut state, Action::ToggleOverview);
    assert!(!state.is_overview_active());
    assert_no_configure(&close_empty_fx);
    let [w1, w2, w3] = add_windows(&mut state);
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
    assert_no_configure(&cancel_fx);
}

#[test]
fn toggling_stash_keeps_overview_active_without_configures() {
    let (mut state, [_, w2, _]) = desktop(Size::new(1280, 720));
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w2));
    let stash_ov_fx = reduce(&mut state, Action::ToggleStashSelectedInOverview);
    assert!(state.is_overview_active());
    assert!(state.is_window_stashed(w2));
    assert!(stash_ov_fx.contains(&Effect::EvaluateWindowStashSuspend { id: w2 }));
    assert_no_configure(&stash_ov_fx);
    let unstash_ov_fx = reduce(&mut state, Action::ToggleStashSelectedInOverview);
    assert!(state.is_overview_active());
    assert!(!state.is_window_stashed(w2));
    assert!(unstash_ov_fx.contains(&Effect::ResumeStashedWindow { id: w2 }));
    assert_no_configure(&unstash_ov_fx);
}

fn add_named_window(state: &mut CompositorState, ws: u32, app: &str, title: &str) -> WindowId {
    let id = state.allocate_window_id();
    let _ = reduce(state, Action::WindowAddedOnWorkspace { id, workspace: ws });
    let _ = reduce(
        state,
        Action::WindowMetadataChanged {
            id,
            app_id: app.to_owned(),
            title: title.to_owned(),
        },
    );
    id
}

fn assert_reveal_then_stash(state: &mut CompositorState, target: WindowId, hovered: WindowId) {
    assert_eq!(
        (state.overview().selected, state.overview().hovered),
        (Some(target), Some(hovered))
    );
    assert_eq!(
        state.overview_offscreen_selected_window((
            state.overview().camera_x,
            state.overview().camera_y
        )),
        Some(target)
    );
    let guard_fx = reduce(state, Action::ToggleStashSelectedInOverview);
    assert!(guard_fx.is_empty(), "{guard_fx:?}");
    assert!(!state.is_window_stashed(target));
    assert_eq!(
        state.overview().reveal_action,
        Some(OverviewTargetAction::Stash)
    );
    assert!(state.is_overview_selected_window_in_viewport((
        state.overview().camera_x,
        state.overview().camera_y
    )));

    let stash_fx = reduce(state, Action::ToggleStashSelectedInOverview);
    assert!(stash_fx.contains(&Effect::EvaluateWindowStashSuspend { id: target }));
    assert!(state.is_window_stashed(target));
    assert_eq!(state.overview().reveal_action, None);
}

#[test]
fn offscreen_grid_stash_reveals_first_and_keeps_hover_independent() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let browser = add_named_window(&mut state, 1, "firefox", "Browser");
    let _ws2 = add_named_window(&mut state, 2, "org.example.doc", "Notes");
    let music = add_named_window(&mut state, 1, "music", "Music queue");
    let _ = reduce(&mut state, Action::StashWindow(music));
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(browser));

    let _ = reduce(&mut state, Action::OverviewScrollY(1200.0));
    let _ = reduce(&mut state, Action::OverviewHoverWindow(Some(music)));
    assert_reveal_then_stash(&mut state, browser, music);
    assert!(state.is_window_stashed(music));
}

#[test]
fn offscreen_filtered_stash_reveals_first_and_keeps_hover_independent() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let terms: Vec<WindowId> = (1..=12)
        .map(|i| add_named_window(&mut state, 1, "foot", &format!("Project {i}")))
        .collect();
    let (proj1, proj12) = (terms[0], terms[11]);
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSetFilter("foot".to_owned()));
    let _ = reduce(&mut state, Action::OverviewSelectWindow(proj1));
    let _ = reduce(&mut state, Action::OverviewPanCamera(4000.0));
    let _ = reduce(&mut state, Action::OverviewHoverWindow(Some(proj12)));
    assert_reveal_then_stash(&mut state, proj1, proj12);
    assert!(!state.is_window_stashed(proj12));
}

#[test]
fn removing_revealed_window_clears_reveal_action_on_fallback_selection() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let _first = add_named_window(&mut state, 1, "firefox", "First");
    let second = add_named_window(&mut state, 1, "foot", "Second");
    let notes = add_named_window(&mut state, 2, "org.example.doc", "Notes");
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(second));
    let _ = reduce(&mut state, Action::OverviewScrollY(1200.0));

    let guard_fx = reduce(&mut state, Action::ToggleStashSelectedInOverview);
    assert!(guard_fx.is_empty(), "{guard_fx:?}");
    assert_eq!(
        state.overview().reveal_action,
        Some(OverviewTargetAction::Stash)
    );

    let _ = reduce(&mut state, Action::WindowRemoved { id: second });
    assert_eq!(state.overview().selected, Some(notes));
    assert_eq!(state.overview().reveal_action, None);
}

#[test]
fn filter_reflow_clearing_revealed_selection_clears_reveal_action() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let terms: Vec<WindowId> = (1..=12)
        .map(|i| add_named_window(&mut state, 1, "foot", &format!("Project {i}")))
        .collect();
    let (proj1, proj2) = (terms[0], terms[1]);
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSetFilter("foot".to_owned()));
    let _ = reduce(&mut state, Action::OverviewSelectWindow(proj1));
    let _ = reduce(&mut state, Action::OverviewPanCamera(4000.0));

    let guard_fx = reduce(&mut state, Action::ToggleStashSelectedInOverview);
    assert!(guard_fx.is_empty(), "{guard_fx:?}");
    assert_eq!(
        state.overview().reveal_action,
        Some(OverviewTargetAction::Stash)
    );

    let _ = reduce(
        &mut state,
        Action::WindowMetadataChanged {
            id: proj1,
            app_id: "org.example.other".to_owned(),
            title: "Renamed".to_owned(),
        },
    );
    assert_eq!(state.overview().selected, Some(proj2));
    assert_eq!(state.overview().reveal_action, None);
}

#[test]
fn viewport_check_falls_back_to_midpoint_when_card_exceeds_small_viewport() {
    let card = OverviewCardGeometry {
        item: OverviewItemId::Window(WindowId(1)),
        cell_rect: Rect::new(10.0, 20.0, 260.0, 260.0),
        visual_rect: Rect::new(10.0, 20.0, 260.0, 260.0),
        label_rect: Rect::new(10.0, 292.0, 260.0, 56.0),
        section_idx: 0,
        row_in_section: 0,
        col_in_row: 0,
        selected: true,
        hovered: false,
        stashed: false,
        suspend_state: StashSuspendState::Active,
        origin_badge: None,
    };
    let tiny_vp = Rect::new(0.0, 36.0, 200.0, 180.0);
    assert!(is_overview_card_in_viewport(
        &card,
        (0.0, 0.0),
        (40.0, 58.0),
        tiny_vp
    ));
    assert!(!is_overview_card_in_viewport(
        &card,
        (0.0, 0.0),
        (400.0, 58.0),
        tiny_vp
    ));
    assert!(!is_overview_card_in_viewport(
        &card,
        (0.0, 0.0),
        (f32::NAN, 0.0),
        tiny_vp
    ));
}
