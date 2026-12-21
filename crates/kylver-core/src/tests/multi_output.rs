// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn assert_output_focus(state: &CompositorState, effects: &[Effect], output: OutputId) {
    assert!(
        effects.contains(&Effect::OutputFocusChanged { output }),
        "{effects:?}"
    );
    assert_eq!(state.focused_output(), output);
}

fn assert_distinct_workspaces(state: &CompositorState) {
    assert_eq!(state.output(OutputId(1)).expect("out1").active_workspace, 1);
    assert_eq!(state.output(OutputId(2)).expect("out2").active_workspace, 2);
}

#[test]
fn multi_output_isolates_workspaces_and_translates_poses_globally() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let out2 = make_output(2, "HDMI-A-1", Rect::new(1920.0, 0.0, 1280.0, 720.0), 1);
    let _ = reduce(&mut state, Action::OutputAdded(out2));

    assert_eq!(state.outputs().len(), 2);
    assert_eq!(state.output(OutputId(1)).expect("out1").active_workspace, 1);
    assert_eq!(state.output(OutputId(2)).expect("out2").active_workspace, 1);
    assert_eq!(state.focused_output(), OutputId(1));

    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

    let focus_fx = reduce(&mut state, Action::FocusOutputDirection(Direction::Right));
    assert_output_focus(&state, &focus_fx, OutputId(2));
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.output_size(), Size::new(1280, 720));

    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

    let r1 = state.window(w1).expect("w1").desired_pose.rect;
    let r2 = state.window(w2).expect("w2").desired_pose.rect;
    assert_eq!((r1.x, r1.width), (12.0, 1896.0));
    assert_eq!((r2.x, r2.width), (1920.0 + 12.0, 1256.0));
    for (x, id) in [(500.0, w1), (2400.0, w2)] {
        assert_eq!(state.window_at(x, 400.0).map(|(id, _, _)| id), Some(id));
    }

    // Switching output 2 to workspace 2 leaves output 1 on workspace 1.
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    assert_distinct_workspaces(&state);
    assert_eq!(state.focused_output(), OutputId(2));

    // Switching output 2 back to workspace 1 keeps focus on output 2.
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert_eq!(state.focused_output(), OutputId(2));
    assert_eq!(state.output(OutputId(1)).expect("out1").active_workspace, 1);
    assert_eq!(state.output(OutputId(2)).expect("out2").active_workspace, 1);

    let _ = reduce(
        &mut state,
        Action::SetOutputInsets {
            output: OutputId(2),
            insets: OutputInsets::new(30, 40, 50, 20),
        },
    );
    let r2_inset = state.window(w2).expect("w2").desired_pose.rect;
    assert_eq!(
        r2_inset,
        Rect::new(
            1920.0 + 50.0 + 12.0,
            30.0 + 12.0,
            1280.0 - 50.0 - 20.0 - 24.0,
            720.0 - 30.0 - 40.0 - 24.0
        )
    );
}

#[test]
fn output_removal_migrates_workspaces_and_floating_windows_to_primary() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let out2 = make_output(2, "DP-2", Rect::new(1920.0, 0.0, 1920.0, 1080.0), 2);
    let _ = reduce(&mut state, Action::OutputAdded(out2));

    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w2,
            rect: Rect::new(2020.0, 100.0, 600.0, 400.0),
        },
    );
    // Also switch output 2 to workspace 4 so output 2 owns multiple workspaces (2 and 4).
    let _ = reduce(
        &mut state,
        Action::SwitchWorkspaceOnOutput {
            output: OutputId(2),
            workspace: 4,
        },
    );

    let remove_fx = reduce(&mut state, Action::OutputRemoved { id: OutputId(2) });
    assert!(remove_fx.contains(&Effect::WorkspacesMigrated {
        from: OutputId(2),
        to: OutputId(1),
        workspaces: vec![2],
    }));
    assert_output_focus(&state, &remove_fx, OutputId(1));
    assert_eq!(state.focused_window(), Some(w1));
    assert_eq!(state.output_for_window(w2), Some(OutputId(1)));
    assert_eq!(state.window(w2).expect("w2").workspace, 2);
    assert!(state.return_home_bookmarks().contains_key(&w2));

    // Floating window on migrated workspace 2 was translated from x=2020 back into [0..1920].
    let w2_rect = state
        .window(w2)
        .expect("w2")
        .floating_rect
        .expect("floating rect");
    assert_eq!(w2_rect.x, 100.0);
    assert_eq!(w2_rect.y, 100.0);
}

#[test]
fn mirror_output_excluded_from_workspaces_hit_test_focus_and_switch() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let mut mirror = make_output(2, "HDMI-A-1", Rect::new(1920.0, 0.0, 1920.0, 1080.0), 2);
    mirror.mirror_of = Some(OutputId(1));
    let _ = reduce(&mut state, Action::OutputAdded(mirror));

    assert_eq!(state.active_workspaces(), vec![1]);
    assert_eq!(state.output_at(2100.0, 400.0), None);

    let fx_focus = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });
    assert_eq!(state.focused_output(), OutputId(1));
    assert!(fx_focus.is_empty());

    // SwitchWorkspaceOnOutput targeting a mirrored output must be ignored (must not steal
    // focus or switch anything).
    let fx_switch = reduce(
        &mut state,
        Action::SwitchWorkspaceOnOutput {
            output: OutputId(2),
            workspace: 1,
        },
    );
    assert_eq!(state.focused_output(), OutputId(1));
    assert!(fx_switch.is_empty());
}

#[test]
fn unmirroring_output_after_primary_disconnect_recovers_focus_and_emits_effect() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

    let mut mirror = make_output(2, "HDMI-A-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1);
    mirror.mirror_of = Some(OutputId(1));
    let _ = reduce(&mut state, Action::OutputAdded(mirror.clone()));

    // Disconnect primary output 1 while output 2 is still mirrored (no independent fallback).
    let _ = reduce(&mut state, Action::OutputRemoved { id: OutputId(1) });
    assert_eq!(state.focused_output(), OutputId(1));

    // Now un-mirror output 2 via OutputUpdated -> must adopt focus and emit OutputFocusChanged.
    mirror.mirror_of = None;
    let update_fx = reduce(&mut state, Action::OutputUpdated(mirror));
    assert_output_focus(&state, &update_fx, OutputId(2));
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(w1));
}

#[test]
fn two_outputs_keep_independent_workspace_master_ratios() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let out2 = make_output(2, "DP-2", Rect::new(1920.0, 0.0, 1920.0, 1080.0), 2);
    let _ = reduce(&mut state, Action::OutputAdded(out2));

    // Populate Output 1 (workspace 1) with 2 windows.
    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(1) });
    let [o1_w1, _] = add_windows(&mut state);

    // Populate Output 2 (workspace 2) with 2 windows.
    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });
    let [o2_w1, _] = add_windows(&mut state);

    let default_w = state.window(o1_w1).expect("o1_w1").desired_pose.rect.width;
    assert_eq!(
        state.window(o2_w1).expect("o2_w1").desired_pose.rect.width,
        default_w
    );

    // Resize master on Output 1 (ws 1) via ResizeMaster -> Output 2 (ws 2) unchanged.
    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(1) });
    let _ = reduce(&mut state, Action::ResizeMaster { delta: 0.10 });
    let o1_resized_w = state.window(o1_w1).expect("o1_w1").desired_pose.rect.width;
    assert!(o1_resized_w > default_w + 150.0);
    assert_eq!(
        state.window(o2_w1).expect("o2_w1").desired_pose.rect.width,
        default_w,
        "resizing workspace 1 on output 1 must not change workspace 2 on output 2"
    );

    // Drag-resize on Output 2 (ws 2) directly without explicitly focusing Output 2 first.
    let o2_rect = state.window(o2_w1).expect("o2_w1").desired_pose.rect;
    drag_edge(
        &mut state,
        o2_w1,
        (o2_rect.x + o2_rect.width - 10.0, o2_rect.y + 100.0),
        (o2_rect.x + o2_rect.width - 110.0, o2_rect.y + 100.0),
    );

    let o2_shrunk_w = state.window(o2_w1).expect("o2_w1").desired_pose.rect.width;
    assert!((o2_shrunk_w - (default_w - 100.0)).abs() <= 1.0);
    assert_eq!(
        state.window(o1_w1).expect("o1_w1").desired_pose.rect.width,
        o1_resized_w,
        "drag-resizing workspace 2 on output 2 must not change workspace 1 on output 1"
    );
}

#[test]
fn fullscreen_preserved_for_modal_descendant_and_other_output_but_exits_for_unrelated_window() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let out1 = OutputId(1);
    let out2 = OutputId(2);
    let _ = reduce(
        &mut state,
        Action::OutputAdded(make_output(
            2,
            "DP-2",
            Rect::new(1280.0, 0.0, 1280.0, 720.0),
            2,
        )),
    );
    let _ = reduce(&mut state, Action::FocusOutput { id: out1 });
    let parent = state.allocate_window_id();
    let modal = state.allocate_window_id();
    let unrelated = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: parent });
    let _ = reduce(&mut state, Action::WindowAdded { id: modal });
    let _ = reduce(&mut state, Action::ToggleFloating { id: modal });
    let _ = reduce(&mut state, Action::WindowAdded { id: unrelated });
    state.set_modal_parent(modal, Some(parent));

    let _ = reduce(&mut state, Action::FocusOutput { id: out2 });
    let other_out_win = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: other_out_win });

    let _ = reduce(&mut state, Action::FocusOutput { id: out1 });
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: parent,
            fullscreen: true,
        },
    );
    assert!(state.window(parent).expect("parent").fullscreen);

    // Focusing modal descendant of fullscreen parent must preserve parent's fullscreen state.
    let _ = reduce(&mut state, Action::FocusWindow { id: modal });
    assert_eq!(state.focused_window(), Some(modal));
    assert!(
        state.window(parent).expect("parent").fullscreen,
        "fullscreen parent must stay fullscreen while its modal child is focused"
    );
    assert_eq!(
        state.window(parent).expect("parent").desired_pose.z_index,
        FULLSCREEN_Z
    );

    // Focusing a window on another output must preserve fullscreen on out1.
    let _ = reduce(&mut state, Action::FocusWindow { id: other_out_win });
    assert_eq!(state.focused_window(), Some(other_out_win));
    assert!(
        state.window(parent).expect("parent").fullscreen,
        "fullscreen on out1 must remain active when focusing a window on out2"
    );

    // Focusing an unrelated non-fullscreen window on out1 must exit fullscreen on parent.
    let _ = reduce(&mut state, Action::FocusWindow { id: unrelated });
    assert_eq!(state.focused_window(), Some(unrelated));
    assert!(
        !state.window(parent).expect("parent").fullscreen,
        "focusing an unrelated window on the same workspace must exit fullscreen"
    );
}

#[test]
fn focus_on_modal_or_other_output_preserves_maximized_parent_above_peer() {
    let mut state = CompositorState::new(Size::new(1600, 900));
    let out1 = state.focused_output();
    let out2 = OutputId(2);
    let secondary = make_output(2, "DP-2", Rect::new(1600.0, 0.0, 1600.0, 900.0), 2);
    let _ = reduce(&mut state, Action::OutputAdded(secondary));
    let _ = reduce(&mut state, Action::FocusOutput { id: out1 });
    let [parent, peer_max, floating_win] = add_windows(&mut state);
    let _ = reduce(&mut state, Action::ToggleFloating { id: floating_win });
    state.set_modal_parent(floating_win, Some(parent));

    let _ = reduce(&mut state, Action::FocusOutput { id: out2 });
    let other_out_win = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: other_out_win });

    let _ = reduce(&mut state, Action::FocusOutput { id: out1 });
    let _ = maximize_window(&mut state, peer_max);
    let _ = maximize_window(&mut state, parent);
    assert_eq!(state.focused_window(), Some(parent));
    assert_eq!(
        state.window(parent).expect("parent").desired_pose.z_index,
        FLOATING_BASE_Z - 1
    );

    // Focusing floating/modal child preserves parent's maximize AND keeps parent above peer_max.
    let _ = reduce(&mut state, Action::FocusWindow { id: floating_win });
    assert_eq!(state.focused_window(), Some(floating_win));
    let parent_win = state.window(parent).expect("parent");
    assert!(parent_win.maximized);
    let z = parent_win.desired_pose.z_index;
    assert!(
        state
            .window(floating_win)
            .expect("floating")
            .desired_pose
            .z_index
            > z
    );
    assert_eq!(z, FLOATING_BASE_Z - 1);
    assert!(z > state.window(peer_max).expect("peer").desired_pose.z_index);

    // Focusing a window on output 2 preserves maximize and stacking order on output 1.
    let _ = reduce(&mut state, Action::FocusWindow { id: other_out_win });
    assert!(state.window(parent).expect("parent").maximized);
    assert_eq!(
        state.window(parent).expect("parent").desired_pose.z_index,
        FLOATING_BASE_Z - 1
    );
}
