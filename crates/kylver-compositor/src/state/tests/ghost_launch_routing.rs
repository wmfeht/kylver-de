// SPDX-License-Identifier: MIT

use super::*;

struct DualOutputGhostRig {
    display: Display<KylverState>,
    state: KylverState,
    client: DesktopClient,
    out_a: OutputId,
    out_b: OutputId,
    anchor_b: WindowId,
    _anchor_a_win: ClientWindow,
    anchor_b_win: ClientWindow,
}

impl DualOutputGhostRig {
    fn new(name: &str, out_a_ws: u32, out_b_ws: u32) -> Self {
        let (mut display, mut state, mut client) = desktop(name, Size::new(1600, 900));
        let out_a = state.primary_output().expect("out_a").id;
        let out_b = state.add_output(OutputSummary {
            name: "HDMI-A-1".to_owned(),
            x: 1600,
            ..state.primary_output_info().expect("summary").clone()
        });
        state.dispatch(Action::FocusOutput { id: out_a });
        state.dispatch(Action::SwitchWorkspaceOnOutput {
            output: out_a,
            workspace: out_a_ws,
        });
        let anchor_a_win = client.shell(5, 6).window();
        let _anchor_a = client.map(&mut display, &mut state, &anchor_a_win);

        state.dispatch(Action::FocusOutput { id: out_b });
        state.dispatch(Action::SwitchWorkspaceOnOutput {
            output: out_b,
            workspace: out_b_ws,
        });
        let anchor_b_win = client.shell(5, 6).window();
        let anchor_b = client.map(&mut display, &mut state, &anchor_b_win);
        Self {
            display,
            state,
            client,
            out_a,
            out_b,
            anchor_b,
            _anchor_a_win: anchor_a_win,
            anchor_b_win,
        }
    }

    fn key(&self, id: WindowId) -> kylver_core::WorkspaceKey {
        self.state.core.window(id).expect("window").workspace_key()
    }

    fn assert_focus_state(&self, output: OutputId, workspace: u32, focused: WindowId) {
        assert_eq!(self.state.core.focused_output(), output);
        assert_eq!(self.state.core.active_workspace_on(output), workspace);
        assert_eq!(self.state.core.focused_window(), Some(focused));
    }

    fn assert_focus_on_b(&self, out_b_ws: u32) {
        self.assert_focus_state(self.out_b, out_b_ws, self.anchor_b);
    }

    fn assert_stashed_and_pruned(&self, parent_id: WindowId, child_id: WindowId) {
        assert_eq!(
            (
                self.state.core.is_window_stashed(parent_id),
                self.state.core.is_window_stashed(child_id),
            ),
            (true, true)
        );
        assert_eq!(
            (
                self.state.unrouted_new_windows.contains(&parent_id),
                self.state.unrouted_new_windows.contains(&child_id),
            ),
            (false, false)
        );
    }

    fn record_affinity(
        &mut self,
        request_id: u64,
        app_id: &str,
        target: kylver_core::WorkspaceKey,
    ) {
        self.state.record_ghost_launch_affinity(
            (request_id, app_id),
            (target.index, target.output),
            Instant::now(),
        );
    }

    fn map_window(&mut self) -> (ClientWindow, WindowId) {
        let win = self.client.shell(5, 6).window();
        let id = self.client.map(&mut self.display, &mut self.state, &win);
        (win, id)
    }

    fn map_early(&mut self, app_id: &str) -> (ClientWindow, WindowId) {
        let win = self.client.shell(5, 6).window();
        win.top.set_app_id(app_id.into());
        let id = self.client.map(&mut self.display, &mut self.state, &win);
        (win, id)
    }

    fn set_app_id_and_commit(&mut self, win: &ClientWindow, app_id: &str) {
        win.top.set_app_id(app_id.into());
        win.surface.commit();
        self.client.pump(&mut self.display, &mut self.state);
    }

    fn map_late(&mut self, app_id: &str, commit_buffer_first: bool) -> (ClientWindow, WindowId) {
        let (win, id) = self.map_window();
        assert_eq!(self.key(id).output, self.out_b);
        if commit_buffer_first {
            let buffer = commits_and_frames::square_buffer(&self.client, 320);
            win.surface.attach(Some(&buffer), 0, 0);
            win.surface.commit();
            self.client.pump(&mut self.display, &mut self.state);
            assert!(!self.state.pending_toplevel_placement.contains_key(&id));
        }
        self.set_app_id_and_commit(&win, "   ");
        assert_eq!(self.key(id).output, self.out_b);
        self.set_app_id_and_commit(&win, app_id);
        (win, id)
    }

    fn assert_rejected_move_keeps_pending_placement(&mut self, window: WindowId, output: OutputId) {
        self.state
            .dispatch(Action::MoveWindowToOutput { window, output });
        assert!(self.state.is_pending_toplevel_placement(window));
    }

    fn drag_window_to_point(&mut self, window: WindowId, start: (f32, f32), target: (f32, f32)) {
        self.state.dispatch(Action::BeginMove {
            window,
            pointer: start,
        });
        assert!(self.state.core.active_grab().is_some());
        self.state.dispatch(Action::UpdateGrab { pointer: target });
        self.state.dispatch(Action::EndGrab);
    }

    fn map_modal_child(
        &mut self,
        wm_dialog: &wayland_protocols::xdg::dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1,
        parent: &ClientWindow,
    ) -> (ClientWindow, WindowId) {
        let shell = self.client.shell(5, 6);
        let child = shell.window();
        child.top.set_parent(Some(&parent.top));
        let child_id = self.client.map(&mut self.display, &mut self.state, &child);
        let role = wm_dialog.get_xdg_dialog(&child.top, &shell.qh, ());
        role.set_modal();
        self.client.pump(&mut self.display, &mut self.state);
        assert_eq!(self.state.core.focused_window(), Some(child_id));
        (child, child_id)
    }

    fn check_early_and_late(&mut self, out_a_ws: u32, out_b_ws: u32, commit_buffer_first: bool) {
        let expected = kylver_core::WorkspaceKey::new(self.out_a, out_a_ws);

        self.record_affinity(1, "org.kylver.Early", expected);
        let (_early_win, early_id) = self.map_early("org.kylver.Early");
        assert_eq!(self.key(early_id), expected);
        self.assert_focus_on_b(out_b_ws);

        self.record_affinity(2, "org.kylver.Late", expected);
        let (_late_win, late_id) = self.map_late("org.kylver.Late", commit_buffer_first);
        assert_eq!(self.key(late_id), expected);
        self.assert_focus_on_b(out_b_ws);
    }
}

#[test]
fn ghost_affinity_early_and_late_match_same_workspace_number() {
    let mut unmapped = DualOutputGhostRig::new("kylver-ghost-same-ws-unmapped", 1, 1);
    unmapped.check_early_and_late(1, 1, false);

    let mut mapped = DualOutputGhostRig::new("kylver-ghost-same-ws-mapped", 1, 1);
    mapped.check_early_and_late(1, 1, true);
}

#[test]
fn ghost_affinity_early_and_late_match_different_workspace_numbers() {
    let mut unmapped = DualOutputGhostRig::new("kylver-ghost-diff-ws-unmapped", 2, 3);
    unmapped.check_early_and_late(2, 3, false);

    let mut mapped = DualOutputGhostRig::new("kylver-ghost-diff-ws-mapped", 2, 3);
    mapped.check_early_and_late(2, 3, true);
}

#[test]
fn ghost_affinity_falls_back_when_launch_output_disconnects() {
    let mut rig = DualOutputGhostRig::new("kylver-ghost-disconnect-a", 2, 3);
    let expected = kylver_core::WorkspaceKey::new(rig.out_b, 2);

    let launch_key = kylver_core::WorkspaceKey::new(rig.out_a, 2);
    rig.record_affinity(1, "org.kylver.EarlyGone", launch_key);
    rig.record_affinity(2, "org.kylver.LateGone", launch_key);

    let (late_win, late_id) = rig.map_window();
    assert!(rig.state.remove_output(rig.out_a).is_some());
    rig.assert_focus_state(rig.out_b, 3, late_id);

    let (_early_win, early_id) = rig.map_early("org.kylver.EarlyGone");
    assert_eq!(rig.key(early_id), expected);
    rig.assert_focus_state(rig.out_b, 3, late_id);

    rig.set_app_id_and_commit(&late_win, "org.kylver.LateGone");
    assert_eq!(rig.key(late_id), expected);
    rig.assert_focus_on_b(3);
}

#[test]
fn ghost_affinity_falls_back_when_launch_output_is_mirrored() {
    let mut rig = DualOutputGhostRig::new("kylver-ghost-mirror-a", 2, 3);
    let expected = kylver_core::WorkspaceKey::new(rig.out_b, 2);
    let out_b_name = rig
        .state
        .outputs
        .get(rig.out_b)
        .expect("b")
        .info
        .name
        .clone();
    let out_a_info = rig.state.outputs.get(rig.out_a).expect("a").info.clone();
    rig.state
        .reconfigure_output(
            rig.out_a,
            OutputSummary {
                mirror_of: Some(out_b_name),
                ..out_a_info
            },
        )
        .expect("mirror out_a");
    rig.state.dispatch(Action::FocusWindow { id: rig.anchor_b });

    let launch_key = kylver_core::WorkspaceKey::new(rig.out_a, 2);
    rig.record_affinity(1, "org.kylver.EarlyMirror", launch_key);
    let (_early_win, early_id) = rig.map_early("org.kylver.EarlyMirror");
    assert_eq!(rig.key(early_id), expected);
    rig.assert_focus_on_b(3);

    rig.record_affinity(2, "org.kylver.LateMirror", launch_key);
    let (_late_win, late_id) = rig.map_late("org.kylver.LateMirror", false);
    assert_eq!(rig.key(late_id), expected);
    rig.assert_focus_on_b(3);
}

#[test]
fn late_ghost_affinity_respects_workspace_moves_and_retains_target() {
    let mut rig = DualOutputGhostRig::new("kylver-ghost-user-move", 1, 1);
    let app = "org.kylver.UserMoved";
    rig.record_affinity(1, app, kylver_core::WorkspaceKey::new(rig.out_a, 1));

    let (moved_focused_win, moved_focused_id) = rig.map_window();
    rig.state.dispatch(Action::MoveFocusedToWorkspace(2));
    rig.set_app_id_and_commit(&moved_focused_win, app);
    assert_eq!(
        rig.key(moved_focused_id),
        kylver_core::WorkspaceKey::new(rig.out_b, 2)
    );

    let (moved_batch_win, moved_batch_id) = rig.map_window();
    rig.state.dispatch(Action::MoveWindowsToWorkspace {
        windows: vec![moved_batch_id],
        workspace: 4,
    });
    rig.set_app_id_and_commit(&moved_batch_win, app);
    assert_eq!(
        rig.key(moved_batch_id),
        kylver_core::WorkspaceKey::new(rig.out_b, 4)
    );

    let (_final_win, final_id) = rig.map_late(app, false);
    assert_eq!(
        rig.key(final_id),
        kylver_core::WorkspaceKey::new(rig.out_a, 1)
    );
}

#[test]
fn late_ghost_affinity_ignores_stash_and_child_dialogs() {
    let mut rig = DualOutputGhostRig::new("kylver-ghost-stash-child", 1, 1);
    let app = "org.kylver.Retained";
    rig.record_affinity(1, app, kylver_core::WorkspaceKey::new(rig.out_a, 1));

    let (stashed_win, stashed_id) = rig.map_window();
    rig.state.dispatch(Action::StashWindow(stashed_id));
    rig.set_app_id_and_commit(&stashed_win, app);
    assert!(rig.state.core.window(stashed_id).expect("stashed").stashed);

    let (focused_stashed_win, focused_stashed_id) = rig.map_window();
    rig.state.dispatch(Action::StashFocused);
    rig.set_app_id_and_commit(&focused_stashed_win, app);
    assert!(
        rig.state
            .core
            .window(focused_stashed_id)
            .expect("focused stashed")
            .stashed
    );

    let child_win = rig.client.shell(5, 6).window();
    child_win.top.set_parent(Some(&rig.anchor_b_win.top));
    let child_id = rig.client.map(&mut rig.display, &mut rig.state, &child_win);
    rig.set_app_id_and_commit(&child_win, app);
    assert_eq!(
        rig.key(child_id),
        kylver_core::WorkspaceKey::new(rig.out_b, 1)
    );

    let (_final_win, final_id) = rig.map_late(app, false);
    assert_eq!(
        rig.key(final_id),
        kylver_core::WorkspaceKey::new(rig.out_a, 1)
    );
}

#[test]
fn late_ghost_affinity_respects_move_to_output_and_intentional_switch() {
    let mut rig = DualOutputGhostRig::new("kylver-ghost-output-move", 1, 1);
    let out_c = rig.state.add_output(OutputSummary {
        name: "DP-3".to_owned(),
        x: 3200,
        ..rig.state.primary_output_info().expect("summary").clone()
    });
    let app = "org.kylver.OutputMoved";
    rig.record_affinity(1, app, kylver_core::WorkspaceKey::new(rig.out_a, 1));

    let (moved_win, moved_id) = rig.map_window();
    rig.state.dispatch(Action::MoveWindowToOutput {
        window: moved_id,
        output: out_c,
    });
    rig.set_app_id_and_commit(&moved_win, app);
    assert_eq!(rig.key(moved_id), kylver_core::WorkspaceKey::new(out_c, 1));

    let (switched_win, switched_id) = rig.map_window();
    rig.state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: rig.out_b,
        workspace: 2,
    });
    let (_ws2_anchor, ws2_anchor_id) = rig.map_window();
    rig.set_app_id_and_commit(&switched_win, app);
    assert_eq!(
        rig.key(switched_id),
        kylver_core::WorkspaceKey::new(rig.out_a, 1)
    );
    rig.assert_focus_state(rig.out_b, 2, ws2_anchor_id);
}

#[test]
fn late_ghost_affinity_ignores_rejected_move_to_non_independent_output() {
    let mut rig = DualOutputGhostRig::new("kylver-ghost-rejected-move", 1, 1);
    let out_b_name = rig
        .state
        .outputs
        .get(rig.out_b)
        .expect("b")
        .info
        .name
        .clone();
    let mirror = rig.state.add_output(OutputSummary {
        name: "DP-4".to_owned(),
        x: 3200,
        mirror_of: Some(out_b_name),
        ..rig.state.primary_output_info().expect("summary").clone()
    });
    let app = "org.kylver.RejectedMove";
    rig.record_affinity(1, app, kylver_core::WorkspaceKey::new(rig.out_a, 1));

    let (win, id) = rig.map_window();
    rig.state.dispatch(Action::MoveWindowToOutput {
        window: id,
        output: mirror,
    });
    rig.set_app_id_and_commit(&win, app);
    assert_eq!(rig.key(id), kylver_core::WorkspaceKey::new(rig.out_a, 1));
    rig.assert_focus_on_b(1);
}

#[test]
fn late_ghost_affinity_respects_overview_pull_and_retains_target() {
    let mut rig = DualOutputGhostRig::new("kylver-ghost-overview-pull", 1, 1);
    let out_c = rig.state.add_output(OutputSummary {
        name: "DP-5".to_owned(),
        x: 3200,
        ..rig.state.primary_output_info().expect("summary").clone()
    });
    let app = "org.kylver.OverviewPulled";
    let launch_key = kylver_core::WorkspaceKey::new(rig.out_a, 1);
    let pull_key = kylver_core::WorkspaceKey::new(out_c, 2);
    rig.record_affinity(1, app, launch_key);

    let (pulled_win, pulled_id) = rig.map_window();
    assert_eq!(
        rig.key(pulled_id),
        kylver_core::WorkspaceKey::new(rig.out_b, 1)
    );

    rig.state.dispatch(Action::FocusOutput { id: out_c });
    rig.state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: out_c,
        workspace: pull_key.index,
    });
    rig.state.dispatch(Action::OpenOverview);
    rig.state
        .dispatch(Action::OverviewSelectItem(OverviewItemId::Window(
            pulled_id,
        )));
    assert_eq!(
        rig.state.core.overview().selected_item,
        Some(OverviewItemId::Window(pulled_id))
    );
    rig.state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::PullToCurrent,
    });
    assert_eq!(rig.key(pulled_id), pull_key);
    assert!(!rig.state.unrouted_new_windows.contains(&pulled_id));
    assert!(
        !rig.state
            .pending_toplevel_placement
            .contains_key(&pulled_id)
    );

    rig.set_app_id_and_commit(&pulled_win, app);
    assert_eq!(rig.key(pulled_id), pull_key);

    rig.state.dispatch(Action::FocusOutput { id: rig.out_b });
    let (_final_win, final_id) = rig.map_late(app, false);
    assert_eq!(rig.key(final_id), launch_key);
}

#[test]
fn late_ghost_affinity_ignores_overview_stash_and_retains_target() {
    let mut rig = DualOutputGhostRig::new("kylver-ghost-overview-stash", 1, 1);
    let app = "org.kylver.OverviewStashed";
    let launch_key = kylver_core::WorkspaceKey::new(rig.out_a, 1);
    let unstash_key = kylver_core::WorkspaceKey::new(rig.out_b, 3);
    rig.record_affinity(1, app, launch_key);

    let (win, id) = rig.map_window();
    rig.state.dispatch(Action::OpenOverview);
    rig.state
        .dispatch(Action::OverviewSelectItem(OverviewItemId::Window(id)));
    assert_eq!(
        rig.state.core.overview().selected_item,
        Some(OverviewItemId::Window(id))
    );

    rig.state.dispatch(Action::ToggleStashSelectedInOverview);
    assert!(rig.state.core.is_window_stashed(id));
    assert!(!rig.state.unrouted_new_windows.contains(&id));

    rig.state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
    rig.state.dispatch(Action::UnstashWindow {
        id,
        target_workspace: unstash_key.index,
    });
    assert!(!rig.state.core.is_window_stashed(id));
    assert_eq!(rig.key(id), unstash_key);

    rig.set_app_id_and_commit(&win, app);
    assert_eq!(rig.key(id), unstash_key);

    rig.state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: rig.out_b,
        workspace: 1,
    });
    let (_final_win, final_id) = rig.map_late(app, false);
    assert_eq!(rig.key(final_id), launch_key);
}

#[test]
fn late_ghost_affinity_keeps_routing_on_overview_stash_reveal() {
    let mut rig = DualOutputGhostRig::new("kylver-ghost-overview-reveal", 1, 1);
    let app = "org.kylver.OverviewReveal";
    let launch_key = kylver_core::WorkspaceKey::new(rig.out_a, 1);
    rig.record_affinity(1, app, launch_key);

    let (win, id) = rig.map_window();
    let mut _other_wins = Vec::new();
    for ws in 2..=6 {
        rig.state.dispatch(Action::SwitchWorkspaceOnOutput {
            output: rig.out_b,
            workspace: ws,
        });
        _other_wins.push(rig.map_window().0);
    }

    rig.state.dispatch(Action::OpenOverview);
    rig.state
        .dispatch(Action::OverviewSelectItem(OverviewItemId::Window(id)));
    rig.state.dispatch(Action::OverviewScrollY(5000.0));
    let ov = rig.state.core.overview();
    assert!(
        !rig.state
            .core
            .is_overview_selected_window_in_viewport((ov.camera_x, ov.camera_y))
    );

    rig.state.dispatch(Action::ToggleStashSelectedInOverview);
    assert!(!rig.state.core.is_window_stashed(id));
    assert!(rig.state.unrouted_new_windows.contains(&id));

    rig.set_app_id_and_commit(&win, app);
    assert_eq!(rig.key(id), launch_key);
}

#[test]
fn late_ghost_affinity_ignores_parent_stashed_with_modal_child() {
    use wayland_protocols::xdg::dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1;

    let mut rig = DualOutputGhostRig::new("kylver-ghost-modal-stash-group", 1, 1);
    let wm_dialog = rig.client.bind::<XdgWmDialogV1>(1);
    let app = "org.kylver.ModalStashGroup";
    let launch_key = kylver_core::WorkspaceKey::new(rig.out_a, 1);
    let unstash_key = kylver_core::WorkspaceKey::new(rig.out_b, 3);
    rig.record_affinity(1, app, launch_key);

    for stash_mode in ["focused", "window", "overview"] {
        rig.state.dispatch(Action::SwitchWorkspaceOnOutput {
            output: rig.out_b,
            workspace: 1,
        });
        let (parent_win, parent_id) = rig.map_window();
        let (_child_win, child_id) = rig.map_modal_child(&wm_dialog, &parent_win);
        assert!(rig.state.unrouted_new_windows.contains(&parent_id));

        match stash_mode {
            "focused" => rig.state.dispatch(Action::StashFocused),
            "window" => rig.state.dispatch(Action::StashWindow(child_id)),
            _ => {
                rig.state.dispatch(Action::OpenOverview);
                rig.state
                    .dispatch(Action::OverviewSelectItem(OverviewItemId::Window(child_id)));
                rig.state.dispatch(Action::ToggleStashSelectedInOverview);
                rig.state.dispatch(Action::CloseOverview {
                    mode: CloseOverviewMode::Cancel,
                });
            }
        }
        rig.assert_stashed_and_pruned(parent_id, child_id);

        rig.state.dispatch(Action::UnstashWindow {
            id: child_id,
            target_workspace: unstash_key.index,
        });
        assert!(!rig.state.core.is_window_stashed(parent_id));
        assert_eq!(rig.key(parent_id), unstash_key);
        assert_eq!(rig.key(child_id), unstash_key);

        rig.set_app_id_and_commit(&parent_win, app);
        assert_eq!(rig.key(parent_id), unstash_key);
    }

    rig.state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: rig.out_b,
        workspace: 1,
    });
    let (_final_win, final_id) = rig.map_late(app, false);
    assert_eq!(rig.key(final_id), launch_key);
}

#[test]
fn move_window_to_output_on_stashed_window_keeps_pending_placement() {
    let mut rig = DualOutputGhostRig::new("kylver-ghost-move-stashed", 1, 1);
    let out_c = rig.state.add_output(OutputSummary {
        name: "DP-6".to_owned(),
        x: 3200,
        ..rig.state.primary_output_info().expect("summary").clone()
    });
    let (_win, id) = rig.map_window();
    assert!(rig.state.is_pending_toplevel_placement(id));

    rig.state.dispatch(Action::StashWindow(id));
    assert!(rig.state.core.is_window_stashed(id));
    assert!(rig.state.is_pending_toplevel_placement(id));

    rig.assert_rejected_move_keeps_pending_placement(id, out_c);

    rig.state.dispatch(Action::MoveWindowsToWorkspace {
        windows: vec![id],
        workspace: 4,
    });
    assert!(rig.state.is_pending_toplevel_placement(id));
}

#[test]
fn late_ghost_affinity_respects_cross_output_drag_and_retains_target() {
    let mut rig = DualOutputGhostRig::new("kylver-ghost-drag-move", 1, 1);
    let out_c = rig.state.add_output(OutputSummary {
        name: "DP-7".to_owned(),
        x: 3200,
        ..rig.state.primary_output_info().expect("summary").clone()
    });
    let app = "org.kylver.Dragged";
    let launch_key = kylver_core::WorkspaceKey::new(rig.out_a, 1);
    let drop_key = kylver_core::WorkspaceKey::new(out_c, 1);
    rig.record_affinity(1, app, launch_key);

    let (win, id) = rig.map_window();
    let buffer = commits_and_frames::square_buffer(&rig.client, 320);
    win.surface.attach(Some(&buffer), 0, 0);
    win.surface.commit();
    rig.client.pump(&mut rig.display, &mut rig.state);
    assert!(!rig.state.pending_toplevel_placement.contains_key(&id));
    assert!(rig.state.unrouted_new_windows.contains(&id));

    rig.drag_window_to_point(id, (2400.0, 450.0), (4000.0, 450.0));
    assert_eq!(rig.key(id), drop_key);
    assert!(!rig.state.unrouted_new_windows.contains(&id));
    assert!(!rig.state.pending_toplevel_placement.contains_key(&id));

    rig.set_app_id_and_commit(&win, app);
    assert_eq!(rig.key(id), drop_key);

    rig.state.dispatch(Action::FocusOutput { id: rig.out_b });
    let (_final_win, final_id) = rig.map_late(app, false);
    assert_eq!(rig.key(final_id), launch_key);
}
