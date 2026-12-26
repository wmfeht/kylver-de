// SPDX-License-Identifier: MIT

use super::*;

fn assert_rect_stable_over_ticks(state: &mut KylverState, id: WindowId, expected: Rect) {
    assert_eq!(
        state.visual_pose(id).expect("initial visual pose").rect,
        expected,
        "dialog visual rect must already match final rect on first mapped frame"
    );
    for tick in 0..12 {
        let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        let cur = state.visual_pose(id).expect("visual pose").rect;
        assert!(
            (cur.x - expected.x).abs() <= 1e-3
                && (cur.y - expected.y).abs() <= 1e-3
                && (cur.width - expected.width).abs() <= 1e-3
                && (cur.height - expected.height).abs() <= 1e-3,
            "tick {tick}: dialog rect drifted from {expected:?} to {cur:?}"
        );
    }
}

fn load_repo_portal_rules(state: &mut KylverState) {
    let repo_rules = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../rules");
    state.reload_rules_from_dirs(vec![repo_rules], None);
    assert!(state.rules_store.last_errors().is_empty());
}

fn visible_window_ids_on_primary(state: &KylverState) -> Vec<WindowId> {
    let out_id = state.primary_output().expect("primary").id;
    crate::backend::scene::visible_window_ids_on_output(state, out_id)
}

#[test]
fn pre_buffer_xdg_foreign_reparent_and_first_buffer_snap_without_slide_animation() {
    let (mut display, mut state, mut app_client) =
        desktop("kylver-dialog-snap-foreign", Size::new(1600, 900));
    let mut portal_client =
        DesktopClient::connect(&mut display, &mut state, ClientState::default());
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    load_repo_portal_rules(&mut state);

    let app_shell = app_client.shell(6, 6);
    let parent = app_shell.window();
    let parent_id = app_client.map(&mut display, &mut state, &parent);
    let parent_rect = Rect::new(60.0, 80.0, 620.0, 480.0);
    state.dispatch(Action::SetFloatingRect {
        id: parent_id,
        rect: parent_rect,
    });
    let (_exported, handle) = export_toplevel(&mut app_client, &mut display, &mut state, &parent);

    let portal_shell = portal_client.shell(6, 6);
    let chooser = portal_shell.window();
    chooser.top.set_app_id("xdg-desktop-portal-gtk".to_owned());
    let chooser_id = portal_client.map(&mut display, &mut state, &chooser);
    assert!(state.is_pending_toplevel_placement(chooser_id));
    assert!(!visible_window_ids_on_primary(&state).contains(&chooser_id));

    let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);

    let (imported, _import_data) = import_toplevel(&portal_client, handle);
    imported.set_parent_of(&chooser.surface);
    portal_client.pump(&mut display, &mut state);

    let buf = commits_and_frames::square_buffer(&portal_client, 480);
    chooser.surface.attach(Some(&buf), 0, 0);
    chooser.surface.commit();
    portal_client.pump(&mut display, &mut state);

    assert!(!state.is_pending_toplevel_placement(chooser_id));
    assert!(visible_window_ids_on_primary(&state).contains(&chooser_id));
    let final_rect = state
        .core
        .window(chooser_id)
        .expect("chooser")
        .desired_pose
        .rect;
    assert_centered_over(final_rect, parent_rect, "pre-buffer foreign chooser");
    assert_rect_stable_over_ticks(&mut state, chooser_id, final_rect);

    state.set_rules_store(WindowRuleStore::in_memory(Vec::new()));
}

#[test]
fn pre_buffer_modal_first_buffer_resize_and_reparent_snap_without_slide() {
    let (mut display, mut state, mut client) =
        desktop("kylver-dialog-snap-modal", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    let shell = client.shell(6, 6);

    let parent = shell.window();
    let parent_id = client.map(&mut display, &mut state, &parent);
    let parent_rect = Rect::new(40.0, 90.0, 560.0, 420.0);
    state.dispatch(Action::SetFloatingRect {
        id: parent_id,
        rect: parent_rect,
    });

    let modal = shell.window();
    let modal_id = client.map(&mut display, &mut state, &modal);
    assert!(state.is_pending_toplevel_placement(modal_id));
    let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);

    let wm_dialog: XdgWmDialogV1 = client.bind(1);
    let role: XdgDialogV1 = wm_dialog.get_xdg_dialog(&modal.top, &shell.qh, ());
    modal.top.set_parent(Some(&parent.top));
    role.set_modal();
    client.pump(&mut display, &mut state);

    let buf = commits_and_frames::square_buffer(&client, 420);
    modal.surface.attach(Some(&buf), 0, 0);
    modal.surface.commit();
    client.pump(&mut display, &mut state);

    assert!(!state.is_pending_toplevel_placement(modal_id));
    let final_rect = state
        .core
        .window(modal_id)
        .expect("modal")
        .desired_pose
        .rect;
    assert_centered_over(final_rect, parent_rect, "pre-buffer modal");
    assert_rect_stable_over_ticks(&mut state, modal_id, final_rect);
}

#[test]
fn post_buffer_xdg_foreign_set_parent_keeps_mapped_portal_centered_without_jump() {
    let (mut display, mut state, mut app_client) =
        desktop("kylver-dialog-late-foreign-mapped", Size::new(1600, 900));
    let mut portal_client =
        DesktopClient::connect(&mut display, &mut state, ClientState::default());
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    load_repo_portal_rules(&mut state);

    let app_shell = app_client.shell(6, 6);
    let parent = app_shell.window();
    let parent_id = app_client.map(&mut display, &mut state, &parent);
    let parent_rect = Rect::new(40.0, 90.0, 560.0, 420.0);
    state.dispatch(Action::SetFloatingRect {
        id: parent_id,
        rect: parent_rect,
    });
    let (_exported, handle) = export_toplevel(&mut app_client, &mut display, &mut state, &parent);

    let portal_shell = portal_client.shell(6, 6);
    let chooser = portal_shell.window();
    chooser.top.set_app_id("xdg-desktop-portal-gtk".to_owned());
    let chooser_id = portal_client.map(&mut display, &mut state, &chooser);
    let buf = commits_and_frames::square_buffer(&portal_client, 480);
    chooser.surface.attach(Some(&buf), 0, 0);
    chooser.surface.commit();
    portal_client.pump(&mut display, &mut state);

    assert!(!state.is_pending_toplevel_placement(chooser_id));
    let usable = Rect::new(0.0, 36.0, 1600.0, 864.0);
    let mapped_rect = state
        .core
        .window(chooser_id)
        .expect("mapped chooser")
        .desired_pose
        .rect;
    assert_centered_over(mapped_rect, usable, "screen-centered mapped portal");

    let (imported, _import_data) = import_toplevel(&portal_client, handle);
    imported.set_parent_of(&chooser.surface);
    portal_client.pump(&mut display, &mut state);

    assert!(state.has_cross_client_parent(chooser_id));
    assert_eq!(state.modal_parent_window(chooser_id), Some(parent_id));
    assert_eq!(
        state
            .core
            .window(chooser_id)
            .expect("chooser after late parent")
            .desired_pose
            .rect,
        mapped_rect
    );
    assert_rect_stable_over_ticks(&mut state, chooser_id, mapped_rect);

    state.set_rules_store(WindowRuleStore::in_memory(Vec::new()));
}

#[test]
fn post_buffer_set_modal_keeps_rule_floated_dialog_centered_without_jump() {
    let (mut display, mut state, mut client) =
        desktop("kylver-dialog-late-modal-mapped", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    load_repo_portal_rules(&mut state);

    let shell = client.shell(6, 6);
    let parent = shell.window();
    let parent_id = client.map(&mut display, &mut state, &parent);
    let parent_rect = Rect::new(40.0, 90.0, 560.0, 420.0);
    state.dispatch(Action::SetFloatingRect {
        id: parent_id,
        rect: parent_rect,
    });

    let dialog = shell.window();
    dialog.top.set_app_id("GtkFileChooserDialog".to_owned());
    let dialog_id = client.map(&mut display, &mut state, &dialog);
    let buf = commits_and_frames::square_buffer(&client, 480);
    dialog.surface.attach(Some(&buf), 0, 0);
    dialog.surface.commit();
    client.pump(&mut display, &mut state);

    assert!(!state.is_pending_toplevel_placement(dialog_id));
    let mapped_win = state.core.window(dialog_id).expect("mapped dialog");
    assert!(mapped_win.floating);
    let usable = Rect::new(0.0, 36.0, 1600.0, 864.0);
    let mapped_rect = mapped_win.desired_pose.rect;
    assert_centered_over(mapped_rect, usable, "screen-centered rule-floated dialog");

    let wm_dialog: XdgWmDialogV1 = client.bind(1);
    let role: XdgDialogV1 = wm_dialog.get_xdg_dialog(&dialog.top, &shell.qh, ());
    dialog.top.set_parent(Some(&parent.top));
    role.set_modal();
    client.pump(&mut display, &mut state);

    assert!(state.modal_windows.contains(&dialog_id));
    assert_eq!(state.modal_parent_window(dialog_id), Some(parent_id));
    assert_eq!(
        state
            .core
            .window(dialog_id)
            .expect("dialog after late set_modal")
            .desired_pose
            .rect,
        mapped_rect
    );
    assert_rect_stable_over_ticks(&mut state, dialog_id, mapped_rect);

    state.set_rules_store(WindowRuleStore::in_memory(Vec::new()));
}

#[test]
fn pending_unbuffered_toplevel_is_hidden_in_overview_all_items() {
    let (mut display, mut state, mut client) =
        desktop("kylver-dialog-pending-overview", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    load_repo_portal_rules(&mut state);

    let shell = client.shell(6, 6);
    let dialog = shell.window();
    dialog.top.set_app_id("GtkFileChooserDialog".to_owned());
    let dialog_id = client.map(&mut display, &mut state, &dialog);
    assert!(state.is_pending_toplevel_placement(dialog_id));

    state.dispatch(Action::OpenOverview);
    assert!(state.core.is_overview_active());
    assert!(
        state.core.overview().all_items.contains(&dialog_id),
        "pending toplevel should be present in overview all_items to exercise collect_overview_all_items"
    );
    assert!(!visible_window_ids_on_primary(&state).contains(&dialog_id));

    state.set_rules_store(WindowRuleStore::in_memory(Vec::new()));
}
