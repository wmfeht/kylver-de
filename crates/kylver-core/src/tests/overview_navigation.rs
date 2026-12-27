// SPDX-License-Identifier: MIT

use super::*;

fn add(st: &mut CompositorState, ws: u32, title: &str) -> WindowId {
    let _ = reduce(st, Action::SwitchWorkspace(ws));
    let [id] = add_windows(st);
    let _ = reduce(st, metadata(id, "foot", title));
    id
}

fn section_grid() -> (CompositorState, [WindowId; 11]) {
    // 1920x1080 -> 5 columns per row.
    // WS 1: 4 windows (row 0: [w1, w2, w3, w4])
    // WS 2: empty origin workspace (still shown as empty placeholder with ACTIVE badge!)
    // WS 3: 1 window (row 0: [w5])
    // WS 4: 4 windows (row 0: [w6, w7, w8, w9])
    // STASH: 2 windows (row 0: [w10, w11])
    let mut state = CompositorState::new(Size::new(1920, 1080));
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
    assert_no_configure(&open_fx);
    (state, [w1, w2, w3, w4, w5, w6, w7, w8, w9, w10, w11])
}

#[test]
fn sections_keep_empty_active_workspace_and_put_stash_last() {
    let (state, _) = section_grid();
    let ov = state.overview();
    assert!(ov.active);
    let labels: Vec<_> = ov.sections.iter().map(|s| s.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "WORKSPACE 1",
            "WORKSPACE 2",
            "WORKSPACE 3",
            "WORKSPACE 4",
            "STASH"
        ]
    );
    assert!(!ov.sections[0].is_empty_placeholder);
    let origin = &ov.sections[1];
    assert_eq!(origin.badge.as_deref(), Some("ACTIVE"));
    assert!(origin.is_empty_placeholder);
    assert_eq!(ov.sections[4].badge.as_deref(), Some("2 windows"));
}

#[test]
fn overview_activation_and_return_distinguish_similar_terminal_titles() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let term_de = add(&mut state, 1, "~/kylver-de");
    let term_shell = add(&mut state, 1, "~/kylver-shell");

    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(term_shell));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert_eq!(state.focused_window(), Some(term_shell));

    let _ = reduce(&mut state, Action::OpenOverview);
    assert_eq!(state.overview().selected, Some(term_shell));
    let _ = reduce(&mut state, Action::OverviewSelectWindow(term_de));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert_eq!(state.focused_window(), Some(term_de));
    assert_ne!(term_de, term_shell);
}

#[test]
fn short_sections_and_stash_preserve_preferred_column_until_horizontal_move() {
    let (mut state, windows) = section_grid();
    let [w1, _, _, w4, w5, _, _, w8, w9, _, w11] = windows;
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
    for expected in [w9, w11] {
        let _ = reduce(
            &mut state,
            Action::OverviewMoveSelection(OverviewDirection::Down),
        );
        assert_eq!(state.overview().selected, Some(expected));
        assert_eq!(state.overview().preferred_col, Some(3));
    }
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
    for id in windows {
        assert!(state.window(id).is_some(), "{id:?}");
    }
}

fn wrapped_rows() -> (CompositorState, [WindowId; 5]) {
    // 1280x720 -> 4 columns per row.
    // WS 1: 6 windows (row 0: [w1..w4], row 1: [w5, w6])
    // WS 2: empty origin workspace!
    // WS 3: 6 windows (row 0: [w7..w10], row 1: [w11, w12])
    let mut state = CompositorState::new(Size::new(1280, 720));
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
    (state, [w1, w5, w6, w7, w11])
}

#[test]
fn directions_from_empty_origin_enter_nearest_row_or_card() {
    let (mut state, [_, w5, w6, w7, _]) = wrapped_rows();
    for (direction, expected) in [
        (OverviewDirection::Down, w7),
        (OverviewDirection::Up, w5),
        (OverviewDirection::Left, w6),
        (OverviewDirection::Right, w7),
    ] {
        let _ = reduce(&mut state, Action::OverviewMoveSelection(direction));
        assert_eq!(state.overview().selected, Some(expected), "{direction:?}");
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            },
        );
        let _ = reduce(&mut state, Action::OpenOverview);
    }
}

#[test]
fn filter_clear_recenters_empty_origin_and_boundary_jumps_keep_wrapped_row() {
    let (mut state, [w1, w5, _, w7, w11]) = wrapped_rows();
    let cam_y_empty_origin = state.overview().camera_y;
    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Right),
    );
    assert_eq!(state.overview().selected, Some(w7));

    // Clearing the filter re-centers the empty origin workspace.
    let _ = reduce(&mut state, Action::OverviewSetFilter("alpha".to_owned()));
    assert_eq!(state.overview().selected, Some(w1));
    let _ = reduce(&mut state, Action::OverviewFilterClear);
    assert_eq!(state.overview().selected_item, None);
    assert!(
        (state.overview().camera_y - cam_y_empty_origin).abs() < 1e-3,
        "clearing filter on empty origin_workspace must re-center empty WS 2"
    );

    // Jumping beyond either boundary must preserve the wrapped row.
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
fn select_delta_from_empty_origin_picks_ends_and_wraps() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = add(&mut state, 1, "One");
    let w2 = add(&mut state, 1, "Two");
    let w3 = add(&mut state, 3, "Three");

    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::OpenOverview);
    assert_eq!(state.overview().selected_item, None);

    for expected in [w1, w2, w3, w1] {
        let _ = reduce(&mut state, Action::OverviewSelectDelta(1));
        assert_eq!(state.overview().selected, Some(expected));
    }

    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    let _ = reduce(&mut state, Action::OpenOverview);
    assert_eq!(state.overview().selected_item, None);

    for expected in [w3, w2, w1, w3] {
        let _ = reduce(&mut state, Action::OverviewSelectDelta(-1));
        assert_eq!(state.overview().selected, Some(expected));
    }
}

fn section_for_workspace(
    state: &CompositorState,
    ws: u32,
) -> &crate::overview::OverviewSectionHeaderGeometry {
    state
        .overview()
        .sections
        .iter()
        .find(|s| {
            matches!(
                s.kind,
                crate::overview::OverviewSectionKind::Workspace { workspace, .. } if workspace == ws
            )
        })
        .expect("workspace section")
}

fn visit_3_then_1(state: &mut CompositorState) -> (WindowId, WindowId) {
    let w1 = add(state, 1, "WS1");
    let w3 = add(state, 3, "WS3");
    let _ = reduce(state, Action::SwitchWorkspace(1));
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.prev_workspace(), 3);
    assert_eq!(state.focused_window(), Some(w1));
    (w1, w3)
}

fn assert_ws_history(state: &CompositorState, active: u32, prev: u32, focused: Option<WindowId>) {
    assert_eq!(
        (
            state.active_workspace(),
            state.prev_workspace(),
            state.focused_window()
        ),
        (active, prev, focused)
    );
}

fn assert_output_ws(state: &CompositorState, out: OutputId, active: u32, prev: u32) {
    assert_eq!(
        (
            state.active_workspace_on(out),
            state.output(out).expect("output").prev_workspace
        ),
        (active, prev)
    );
}

fn preview_and_close(state: &mut CompositorState, previews: &[u32], mode: CloseOverviewMode) {
    let _ = reduce(state, Action::OpenOverview);
    for &ws in previews {
        let _ = reduce(state, Action::SwitchWorkspace(ws));
    }
    let _ = reduce(state, Action::CloseOverview { mode });
}

fn reset_history_3_then_1(state: &mut CompositorState) {
    let _ = reduce(state, Action::SwitchWorkspace(3));
    let _ = reduce(state, Action::SwitchWorkspace(1));
}

#[test]
fn cancelling_empty_or_populated_preview_preserves_history_and_marks_sections() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let (w1, _w3) = visit_3_then_1(&mut state);

    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let origin = section_for_workspace(&state, 1);
    let preview = section_for_workspace(&state, 2);
    assert_eq!(
        (
            state.prev_workspace(),
            origin.badge.as_deref(),
            origin.is_preview,
            preview.badge.as_deref(),
            preview.is_preview,
            preview.is_empty_placeholder,
        ),
        (3, Some("ORIGIN"), false, Some("PREVIEW"), true, true)
    );

    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    assert_eq!(state.focused_output(), OutputId::DEFAULT);
    assert_ws_history(&state, 1, 3, Some(w1));
    let _ = reduce(&mut state, Action::FocusWorkspacePrevious);
    assert_eq!(state.active_workspace(), 3);

    reset_history_3_then_1(&mut state);
    preview_and_close(&mut state, &[3], CloseOverviewMode::Cancel);
    assert_ws_history(&state, 1, 3, Some(w1));
}

#[test]
fn confirming_preview_updates_history_once_and_origin_or_pull_keeps_history() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let (w1, w3) = visit_3_then_1(&mut state);

    preview_and_close(&mut state, &[4, 2], CloseOverviewMode::Confirm);
    assert_ws_history(&state, 2, 1, None);
    let _ = reduce(&mut state, Action::FocusWorkspacePrevious);
    assert_eq!(state.active_workspace(), 1);

    reset_history_3_then_1(&mut state);
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w1));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert_ws_history(&state, 1, 3, Some(w1));

    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w3));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::PullToCurrent,
        },
    );
    assert_ws_history(&state, 1, 3, Some(w3));
}

fn two_output_preview_fixture() -> (CompositorState, OutputId, OutputId, WindowId, WindowId) {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let out1 = OutputId::DEFAULT;
    let out2 = OutputId(2);
    let _ = reduce(
        &mut state,
        Action::OutputAdded(make_output(
            2,
            "DP-2",
            Rect::new(1920.0, 0.0, 1920.0, 1080.0),
            2,
        )),
    );
    let (w1, _) = visit_3_then_1(&mut state);
    let _ = reduce(&mut state, Action::FocusOutput { id: out2 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(5));
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let w_remote = add(&mut state, 6, "Remote");
    let _ = reduce(&mut state, Action::SwitchWorkspace(5));
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::FocusOutput { id: out1 });
    (state, out1, out2, w1, w_remote)
}

#[test]
fn stash_restore_after_preview_tracks_history_from_origin() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = visit_3_then_1(&mut state);
    let w_here = add(&mut state, 4, "StashedHere");
    let w_origin = add(&mut state, 4, "StashedOrigin");
    let _ = reduce(&mut state, Action::StashWindow(w_here));
    let _ = reduce(&mut state, Action::StashWindow(w_origin));
    reset_history_3_then_1(&mut state);

    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w_here));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert_output_ws(&state, OutputId::DEFAULT, 1, 3);

    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w_origin));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::RestoreToOrigin,
        },
    );
    assert_output_ws(&state, OutputId::DEFAULT, 4, 1);
}

#[test]
fn independent_multi_output_preview_preserves_origin_output_history() {
    let (mut state, out1, out2, w1, w_remote) = two_output_preview_fixture();

    preview_and_close(&mut state, &[2], CloseOverviewMode::Cancel);
    assert_eq!(
        (state.focused_output(), state.focused_window()),
        (out1, Some(w1))
    );
    assert_output_ws(&state, out1, 1, 3);
    assert_output_ws(&state, out2, 2, 5);

    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w_remote));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert_eq!(
        (state.focused_output(), state.focused_window()),
        (out2, Some(w_remote))
    );
    assert_output_ws(&state, out1, 1, 3);
    assert_output_ws(&state, out2, 6, 2);
}

#[test]
fn overview_preview_history_works_with_linked_outputs() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let out1 = OutputId::DEFAULT;
    let out2 = OutputId(2);
    let _ = reduce(
        &mut state,
        Action::OutputAdded(make_output(
            2,
            "DP-2",
            Rect::new(1920.0, 0.0, 1920.0, 1080.0),
            1,
        )),
    );
    let _ = reduce(
        &mut state,
        Action::SetWorkspaceSwitching(kylver_tokens::WorkspaceSwitchingMode::Linked),
    );
    let (w1, _) = visit_3_then_1(&mut state);

    preview_and_close(&mut state, &[2], CloseOverviewMode::Cancel);
    assert_eq!(
        (state.focused_output(), state.focused_window()),
        (out1, Some(w1))
    );
    assert_output_ws(&state, out1, 1, 3);
    assert_output_ws(&state, out2, 1, 3);

    preview_and_close(&mut state, &[4, 2], CloseOverviewMode::Confirm);
    assert_eq!(state.focused_window(), None);
    assert_output_ws(&state, out1, 2, 1);
    assert_output_ws(&state, out2, 2, 1);
    let _ = reduce(&mut state, Action::FocusWorkspacePrevious);
    assert_output_ws(&state, out1, 1, 2);
    assert_output_ws(&state, out2, 1, 2);
}
