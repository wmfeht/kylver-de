// SPDX-License-Identifier: MIT

use super::*;

fn two_outputs_for_stash(
    remote_ws: u32,
) -> (CompositorState, OutputId, WindowId, WindowId, WindowId) {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let out_a = OutputId::DEFAULT;
    let out_dp2 = OutputId(2);
    let _ = reduce(
        &mut state,
        Action::OutputUpdated(make_output(
            out_a.0,
            "A",
            Rect::new(0.0, 0.0, 1280.0, 720.0),
            1,
        )),
    );
    let _ = reduce(
        &mut state,
        Action::OutputAdded(make_output(
            out_dp2.0,
            "DP-2",
            Rect::new(1280.0, 0.0, 1920.0, 1080.0),
            remote_ws,
        )),
    );
    let term = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: term });
    let _ = reduce(&mut state, metadata(term, "foot", "Terminal"));

    let _ = reduce(&mut state, Action::FocusOutput { id: out_dp2 });
    let peer = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: peer });
    let doc = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: doc });
    let _ = reduce(&mut state, metadata(doc, "org.example.doc", "Report"));

    let _ = reduce(&mut state, Action::FocusOutput { id: out_a });
    (state, out_dp2, term, peer, doc)
}

fn card_origin_badge(state: &CompositorState, id: WindowId) -> Option<&str> {
    state
        .overview()
        .cards
        .iter()
        .find(|c| c.window_id() == Some(id))
        .and_then(|c| c.origin_badge.as_deref())
}

fn assert_plan_labels(
    state: &CompositorState,
    doc: WindowId,
    expected: (&str, &str, Option<&str>),
) {
    let plan = state.stash_restore_plan(doc).expect("stash plan");
    assert_eq!(plan.source_label(), expected.0);
    assert_eq!(plan.here_label().as_deref(), Some(expected.1));
    assert_eq!(plan.fallback_note().as_deref(), expected.2);
}

fn assert_focus_and_order(
    state: &CompositorState,
    (output, ws): (OutputId, u32),
    focused: WindowId,
    order: &[WindowId],
) {
    assert_eq!(
        (
            state.focused_output(),
            state.active_workspace(),
            state.focused_window()
        ),
        (output, ws, Some(focused))
    );
    assert_eq!(state.workspace_window_order_on(output, ws), order);
}

#[test]
fn stash_toggle_twice_restores_here_and_escape_returns_terminal_focus() {
    let (mut state, _out_dp2, term, _peer, doc) = two_outputs_for_stash(2);
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(doc));
    let _ = reduce(&mut state, Action::ToggleStashSelectedInOverview);

    assert_plan_labels(
        &state,
        doc,
        ("From DP-2 · WS 2", "Restore here · A · WS 1", None),
    );
    assert_eq!(card_origin_badge(&state, doc), Some("From DP-2 · WS 2"));

    let _ = reduce(&mut state, Action::ToggleStashSelectedInOverview);
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    assert_focus_and_order(&state, (OutputId::DEFAULT, 1), term, &[doc, term]);
}

#[test]
fn stash_enter_restores_here_and_restore_to_origin_returns_to_source() {
    let (mut state, out_dp2, term, peer, doc) = two_outputs_for_stash(2);
    let _ = reduce(&mut state, Action::StashWindow(doc));
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(doc));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert_focus_and_order(&state, (OutputId::DEFAULT, 1), doc, &[doc, term]);

    let _ = reduce(
        &mut state,
        Action::MoveWindowToOutput {
            window: doc,
            output: out_dp2,
        },
    );
    let _ = reduce(&mut state, Action::FocusOutput { id: out_dp2 });
    let _ = reduce(&mut state, Action::StashWindow(doc));
    let _ = reduce(
        &mut state,
        Action::FocusOutput {
            id: OutputId::DEFAULT,
        },
    );
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(doc));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::RestoreToOrigin,
        },
    );
    assert_focus_and_order(&state, (out_dp2, 2), doc, &[doc, peer]);
}

#[test]
fn stash_restore_distinguishes_matching_ws_numbers_across_displays() {
    let (mut state, out_dp2, term, peer, doc) = two_outputs_for_stash(1);
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(doc));
    let _ = reduce(&mut state, Action::ToggleStashSelectedInOverview);

    assert_plan_labels(
        &state,
        doc,
        ("From DP-2 · WS 1", "Restore here · A · WS 1", None),
    );
    assert!(!state.stash_restore_plan(doc).expect("plan").matches_here());

    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::RestoreToOrigin,
        },
    );
    assert_focus_and_order(&state, (out_dp2, 1), doc, &[doc, peer]);
    assert_eq!(
        state.workspace_window_order_on(OutputId::DEFAULT, 1),
        vec![term]
    );
}

#[test]
fn stash_restore_handles_different_ws_numbers_on_single_display() {
    let mut single = CompositorState::new(Size::new(1280, 720));
    let s_ws1 = single.allocate_window_id();
    let _ = reduce(&mut single, Action::WindowAdded { id: s_ws1 });
    let _ = reduce(&mut single, Action::SwitchWorkspace(2));
    let s_peer = single.allocate_window_id();
    let s_doc = single.allocate_window_id();
    let _ = reduce(&mut single, Action::WindowAdded { id: s_peer });
    let _ = reduce(&mut single, Action::WindowAdded { id: s_doc });
    let _ = reduce(&mut single, Action::StashWindow(s_doc));
    let _ = reduce(&mut single, Action::SwitchWorkspace(1));
    let _ = reduce(&mut single, Action::OpenOverview);
    let _ = reduce(&mut single, Action::OverviewSelectWindow(s_doc));

    assert_plan_labels(&single, s_doc, ("From WS 2", "Restore here · WS 1", None));
    let _ = reduce(
        &mut single,
        Action::CloseOverview {
            mode: CloseOverviewMode::RestoreToOrigin,
        },
    );
    assert_focus_and_order(&single, (OutputId::DEFAULT, 2), s_doc, &[s_doc, s_peer]);
    assert_eq!(single.workspace_window_order(1), vec![s_ws1]);
}

#[test]
fn stash_restore_explains_missing_output_fallback_and_reconnect() {
    let (mut state, out_dp2, _term, _peer, doc) = two_outputs_for_stash(2);
    let _ = reduce(&mut state, Action::StashWindow(doc));
    let _ = reduce(&mut state, Action::OutputRemoved { id: out_dp2 });
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(doc));

    assert_plan_labels(
        &state,
        doc,
        (
            "From DP-2 · WS 2",
            "Restore here · A · WS 1",
            Some("DP-2 missing · restores to A · WS 2"),
        ),
    );
    assert_eq!(card_origin_badge(&state, doc), Some("From DP-2 · WS 2"));

    let _ = reduce(
        &mut state,
        Action::OutputAdded(make_output(
            3,
            "DP-2",
            Rect::new(1280.0, 0.0, 1920.0, 1080.0),
            2,
        )),
    );
    assert_plan_labels(
        &state,
        doc,
        ("From DP-2 · WS 2", "Restore here · A · WS 1", None),
    );
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::RestoreToOrigin,
        },
    );
    assert_eq!(
        (
            state.focused_output(),
            state.active_workspace(),
            state.focused_window()
        ),
        (OutputId(3), 2, Some(doc))
    );
}

#[test]
fn stash_restore_refuses_move_when_no_output_exists() {
    let (mut state, out_dp2, _term, _peer, doc) = two_outputs_for_stash(2);
    let _ = reduce(&mut state, Action::StashWindow(doc));
    let _ = reduce(
        &mut state,
        Action::OutputRemoved {
            id: OutputId::DEFAULT,
        },
    );
    let _ = reduce(&mut state, Action::OutputRemoved { id: out_dp2 });
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(doc));

    let plan = state.stash_restore_plan(doc).expect("zero output plan");
    assert!(plan.destination_missing());
    assert_eq!(
        plan.fallback_note().as_deref(),
        Some("No active output available")
    );
    for mode in [
        CloseOverviewMode::Confirm,
        CloseOverviewMode::PullToCurrent,
        CloseOverviewMode::RestoreToOrigin,
    ] {
        let _ = reduce(&mut state, Action::CloseOverview { mode });
        assert!(state.is_overview_active() && state.is_window_stashed(doc));
    }
    let _ = reduce(&mut state, Action::ToggleStashSelectedInOverview);
    assert!(state.is_window_stashed(doc));
}

#[test]
fn stash_origin_stays_missing_when_fallback_output_reattaches_from_limbo() {
    let (mut state, out_dp2, _term, _peer, doc) = two_outputs_for_stash(2);
    let _ = reduce(&mut state, Action::StashWindow(doc));
    let _ = reduce(&mut state, Action::OutputRemoved { id: out_dp2 });
    let _ = reduce(
        &mut state,
        Action::OutputRemoved {
            id: OutputId::DEFAULT,
        },
    );
    let _ = reduce(
        &mut state,
        Action::OutputAdded(make_output(3, "A", Rect::new(0.0, 0.0, 1280.0, 720.0), 1)),
    );

    let bookmark = state
        .return_home_bookmarks()
        .get(&doc)
        .expect("return-home bookmark preserved");
    assert_eq!(bookmark.monitor, MonitorKey::ConnectorName("DP-2".into()));
    assert_eq!(bookmark.workspace_index, 2);

    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(doc));
    assert_plan_labels(
        &state,
        doc,
        (
            "From DP-2 · WS 2",
            "Restore here · A · WS 1",
            Some("DP-2 missing · restores to A · WS 2"),
        ),
    );
    assert_eq!(card_origin_badge(&state, doc), Some("From DP-2 · WS 2"));
}

#[test]
fn stash_toggle_in_overview_uses_live_here_target_after_origin_output_removed() {
    let (mut state, out_dp2, term, _peer, doc) = two_outputs_for_stash(2);
    let _ = reduce(&mut state, Action::StashWindow(doc));
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(doc));
    let _ = reduce(&mut state, Action::FocusOutput { id: out_dp2 });
    let _ = reduce(
        &mut state,
        Action::OutputRemoved {
            id: OutputId::DEFAULT,
        },
    );

    assert!(state.is_overview_active());
    assert_plan_labels(&state, doc, ("From WS 2", "Restore here · WS 1", None));
    assert_eq!(
        state
            .stash_restore_plan(doc)
            .and_then(|p| p.here_target_key),
        Some(WorkspaceKey::new(out_dp2, 1))
    );
    let _ = reduce(&mut state, Action::ToggleStashSelectedInOverview);

    assert!(!state.is_window_stashed(doc));
    let win = state.window(doc).expect("restored window");
    assert_eq!(win.output, out_dp2);
    assert_eq!(win.workspace, 1);
    assert_eq!(state.workspace_window_order_on(out_dp2, 1), vec![doc, term]);
}

fn three_outputs_origin_removed_on_highest_id()
-> (CompositorState, OutputId, OutputId, WindowId, WindowId) {
    let (mut state, out_dp2, _term, _peer, doc) = two_outputs_for_stash(2);
    let out_hdmi = OutputId(3);
    let _ = reduce(
        &mut state,
        Action::OutputAdded(make_output(
            out_hdmi.0,
            "HDMI-1",
            Rect::new(3200.0, 0.0, 1920.0, 1080.0),
            1,
        )),
    );
    let _ = reduce(&mut state, Action::FocusOutput { id: out_hdmi });
    let hdmi_term = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: hdmi_term });
    let _ = reduce(&mut state, Action::SwitchWorkspace(3));
    let _ = reduce(&mut state, Action::StashWindow(doc));
    let _ = reduce(
        &mut state,
        Action::FocusOutput {
            id: OutputId::DEFAULT,
        },
    );
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(doc));
    let _ = reduce(&mut state, Action::FocusOutput { id: out_hdmi });
    let _ = reduce(
        &mut state,
        Action::OutputRemoved {
            id: OutputId::DEFAULT,
        },
    );
    (state, out_dp2, out_hdmi, doc, hdmi_term)
}

#[test]
fn stash_here_target_matches_across_hud_toggle_and_enter_after_origin_removed() {
    let (mut toggle_state, out_dp2, out_hdmi, doc, hdmi_term) =
        three_outputs_origin_removed_on_highest_id();
    assert!(toggle_state.is_overview_active());
    assert_eq!(toggle_state.focused_output(), out_hdmi);
    assert_plan_labels(
        &toggle_state,
        doc,
        ("From DP-2 · WS 2", "Restore here · HDMI-1 · WS 1", None),
    );
    assert_eq!(
        toggle_state
            .stash_restore_plan(doc)
            .and_then(|p| p.here_target_key),
        Some(WorkspaceKey::new(out_hdmi, 1))
    );
    let _ = reduce(&mut toggle_state, Action::ToggleStashSelectedInOverview);
    let toggled = toggle_state.window(doc).expect("restored via toggle");
    assert!(!toggle_state.is_window_stashed(doc));
    assert_eq!((toggled.output, toggled.workspace), (out_hdmi, 1));
    assert_eq!(
        toggle_state.workspace_window_order_on(out_hdmi, 1),
        vec![doc, hdmi_term]
    );
    assert!(
        !toggle_state
            .workspace_window_order_on(out_dp2, 1)
            .contains(&doc)
    );

    let (mut enter_state, out_dp2, out_hdmi, doc, hdmi_term) =
        three_outputs_origin_removed_on_highest_id();
    let _ = reduce(
        &mut enter_state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(!enter_state.is_window_stashed(doc));
    assert_focus_and_order(&enter_state, (out_hdmi, 1), doc, &[doc, hdmi_term]);
    assert!(
        !enter_state
            .workspace_window_order_on(out_dp2, 1)
            .contains(&doc)
    );
}

#[test]
fn failed_unstash_keeps_configured_suspended_true_across_focus_and_workspace_switch() {
    let (mut state, [w1, w2, _]) = desktop(Size::new(1280, 720));
    let _ = reduce(&mut state, Action::StashWindow(w1));
    let _ = reduce(
        &mut state,
        Action::WindowSuspendStateChanged {
            id: w1,
            state: StashSuspendState::ProcessFrozen,
        },
    );
    let _ = reduce(
        &mut state,
        Action::UnstashWindow {
            id: w1,
            target_workspace: 1,
        },
    );
    let _ = reduce(
        &mut state,
        Action::WindowSuspendStateChanged {
            id: w1,
            state: StashSuspendState::ProcessFrozen,
        },
    );
    assert!(state.window(w1).expect("w1").configured_suspended);

    let focus_fx = reduce(&mut state, Action::FocusWindow { id: w2 });
    assert!(state.window(w1).expect("w1").configured_suspended);
    assert!(focus_fx.iter().any(|fx| matches!(
        fx,
        Effect::ConfigureWindow {
            id,
            activated: false,
            suspended: true,
            ..
        } if *id == w1
    )));

    let ws_fx = reduce(&mut state, Action::SwitchWorkspace(2));
    assert!(state.window(w1).expect("w1").configured_suspended);
    assert!(!ws_fx.iter().any(|fx| matches!(
        fx,
        Effect::ConfigureWindow {
            id,
            suspended: false,
            ..
        } if *id == w1
    )));

    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert!(state.window(w1).expect("w1").configured_suspended);
    let _ = reduce(
        &mut state,
        Action::WindowSuspendStateChanged {
            id: w1,
            state: StashSuspendState::Active,
        },
    );
    assert!(!state.window(w1).expect("w1").configured_suspended);
}
