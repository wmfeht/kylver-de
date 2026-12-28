// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn parentless_non_modal_xdg_dialog_v1_gtk4_launches_tiled() {
    let (mut display, mut state, mut client) =
        desktop("kylver-gtk4-parentless-dialog-test", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    let shell = client.shell(6, 6);
    let wm_dialog: XdgWmDialogV1 = client.bind(1);

    // Reproduce GTK4 / Ghostty startup sequence: set_parent(nil) + get_xdg_dialog + unset_modal.
    let ghostty = shell.window();
    ghostty.top.set_parent(None);
    ghostty.top.set_title("Ghostty".to_owned());
    ghostty.top.set_app_id("com.mitchellh.ghostty".to_owned());
    let ghostty_dlg: XdgDialogV1 = wm_dialog.get_xdg_dialog(&ghostty.top, &shell.qh, ());
    ghostty_dlg.unset_modal();
    let ghostty_id = client.map(&mut display, &mut state, &ghostty);

    let ghostty_win = state.core.window(ghostty_id).expect("ghostty");
    assert!(
        !ghostty_win.floating,
        "parentless non-modal GTK4 toplevel must launch tiled"
    );
    let ghostty_top_id = ghostty.top.id().protocol_id();
    let (_, first_states) = client
        .events
        .toplevel_configure_history
        .get(&ghostty_top_id)
        .and_then(|h| h.first())
        .expect("initial configure for ghostty");
    assert!(
        is_tiled_state(first_states),
        "first configure for parentless GTK4 toplevel must include tiled state, got {first_states:?}"
    );

    // Also verify parentless get_xdg_dialog without explicit unset_modal launches tiled.
    let second = shell.window();
    let _second_dlg: XdgDialogV1 = wm_dialog.get_xdg_dialog(&second.top, &shell.qh, ());
    let second_id = client.map(&mut display, &mut state, &second);
    assert!(
        !state.core.window(second_id).expect("second").floating,
        "parentless non-modal xdg_dialog_v1 without unset_modal must launch tiled"
    );
}

#[test]
fn explicit_floating_false_rule_overrides_heuristic_auto_float_but_not_modal() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let user_rules = tmp.path().join("rules");
    std::fs::create_dir_all(&user_rules).expect("mkdir user rules");
    std::fs::write(
        user_rules.join("force-tile.toml"),
        r#"
[match]
app_id = { mode = "exact", value = "org.example.ForceTiled" }

[placement]
floating = false
"#,
    )
    .expect("write rule");

    let (mut display, mut state, mut client) =
        desktop("kylver-force-tile-rule-test", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    state.reload_rules_from_dirs(vec![user_rules.clone()], Some(user_rules));

    let shell = client.shell(6, 6);
    let fixed = shell.window();
    fixed.top.set_app_id("org.example.ForceTiled".to_owned());
    fixed.top.set_min_size(420, 300);
    fixed.top.set_max_size(420, 300);
    let fixed_id = client.map(&mut display, &mut state, &fixed);
    assert!(
        !state.core.window(fixed_id).expect("fixed").floating,
        "explicit floating = false rule must override fixed-size auto-float heuristic"
    );

    let wm_dialog: XdgWmDialogV1 = client.bind(1);
    let modal = shell.window();
    modal.top.set_app_id("org.example.ForceTiled".to_owned());
    modal.top.set_parent(Some(&fixed.top));
    let role: XdgDialogV1 = wm_dialog.get_xdg_dialog(&modal.top, &shell.qh, ());
    role.set_modal();
    let modal_id = client.map(&mut display, &mut state, &modal);
    assert!(
        state.core.window(modal_id).expect("modal").floating,
        "modal xdg_dialog_v1 must still float even with floating = false rule"
    );
}

#[test]
fn explicit_floating_false_on_parented_non_modal_dialog_does_not_elevate_over_fullscreen() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let user_rules = tmp.path().join("rules");
    std::fs::create_dir_all(&user_rules).expect("mkdir user rules");
    std::fs::write(
        user_rules.join("force-tile-child.toml"),
        r#"
[match]
app_id = { mode = "exact", value = "org.example.ForceTiledChild" }

[placement]
floating = false
"#,
    )
    .expect("write rule");

    let (mut display, mut state, mut client) =
        desktop("kylver-force-tile-fs-test", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    state.reload_rules_from_dirs(vec![user_rules.clone()], Some(user_rules));

    let shell = client.shell(6, 6);
    let parent = shell.window();
    let parent_id = client.map(&mut display, &mut state, &parent);
    state.dispatch(Action::SetFullscreen {
        id: parent_id,
        fullscreen: true,
    });
    client.pump(&mut display, &mut state);
    assert!(state.core.window(parent_id).expect("parent").fullscreen);

    let wm_dialog: XdgWmDialogV1 = client.bind(1);
    let child = shell.window();
    child
        .top
        .set_app_id("org.example.ForceTiledChild".to_owned());
    child.top.set_parent(Some(&parent.top));
    let _role: XdgDialogV1 = wm_dialog.get_xdg_dialog(&child.top, &shell.qh, ());
    let child_id = client.map(&mut display, &mut state, &child);

    let child_win = state.core.window(child_id).expect("child");
    assert!(
        !child_win.floating,
        "explicit floating = false must tile parented non-modal xdg_dialog_v1"
    );
    assert!(
        !state
            .core
            .window(parent_id)
            .expect("parent after")
            .fullscreen,
        "tiled child forced by floating = false must not preserve parent fullscreen"
    );
    assert!(
        !state.is_elevated_dialog(child_id),
        "tiled non-modal child must not be treated as an elevated floating dialog"
    );
}

#[test]
fn toggle_floating_syncs_dialog_parents_and_fullscreen_obstruction_both_ways() {
    let (mut display, mut state, mut client) =
        desktop("kylver-dialog-toggle-float-sync", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));

    let shell = client.shell(6, 6);
    let parent = shell.window();
    let parent_id = client.map(&mut display, &mut state, &parent);
    state.dispatch(Action::SetFullscreen {
        id: parent_id,
        fullscreen: true,
    });
    client.pump(&mut display, &mut state);

    let wm_dialog: XdgWmDialogV1 = client.bind(1);
    let child = shell.window();
    child.top.set_parent(Some(&parent.top));
    let _role: XdgDialogV1 = wm_dialog.get_xdg_dialog(&child.top, &shell.qh, ());
    let child_id = client.map(&mut display, &mut state, &child);
    assert!(state.core.window(child_id).expect("child").floating);
    assert!(state.core.window(parent_id).expect("parent").fullscreen);
    assert!(state.has_elevated_dialogs());

    // Floating -> Tiled clears dialog_parents and exits obstructing parent fullscreen.
    state.dispatch(Action::ToggleFloating { id: child_id });
    assert!(!state.core.window(child_id).expect("child tiled").floating);
    assert!(!state.has_elevated_dialogs());
    assert!(
        !state
            .core
            .window(parent_id)
            .expect("parent unfullscreen")
            .fullscreen,
        "tiling focused dialog over fullscreen parent must exit parent fullscreen"
    );

    // Tiled -> Floating restores dialog_parents so focusing floating dialog preserves fullscreen.
    state.dispatch(Action::ToggleFloating { id: child_id });
    assert!(
        state
            .core
            .window(child_id)
            .expect("child re-floated")
            .floating
    );
    assert!(state.has_elevated_dialogs());
    state.dispatch(Action::SetFullscreen {
        id: parent_id,
        fullscreen: true,
    });
    state.dispatch(Action::FocusWindow { id: child_id });
    assert!(
        state
            .core
            .window(parent_id)
            .expect("parent preserved")
            .fullscreen,
        "refocusing re-floated parented dialog must preserve parent fullscreen"
    );
}

#[test]
fn same_batch_child_committed_before_parent_auto_floats_and_links_parent() {
    let (mut display, mut state, mut client) =
        desktop("kylver-same-batch-child-first", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));

    let shell = client.shell(6, 6);
    let wm_dialog: XdgWmDialogV1 = client.bind(1);

    // Create parent and child in one batch; commit child BEFORE parent has committed.
    let parent = shell.window();
    let child = shell.window();
    child.top.set_parent(Some(&parent.top));
    let _role: XdgDialogV1 = wm_dialog.get_xdg_dialog(&child.top, &shell.qh, ());

    let child_id = client.map(&mut display, &mut state, &child);
    assert!(
        state.core.window(child_id).expect("child").floating,
        "parented xdg_dialog_v1 committed before unmapped parent must still float"
    );

    let parent_id = client.map(&mut display, &mut state, &parent);
    assert_eq!(state.modal_parent_window(child_id), Some(parent_id));
    assert!(state.is_elevated_dialog(child_id));
    assert!(state.has_elevated_dialogs());
}

#[test]
fn end_grab_drag_detach_syncs_dialog_parents_and_overview_toggle_keeps_fullscreen() {
    let (mut display, mut state, mut client) =
        desktop("kylver-dialog-end-grab-and-overview", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));

    let shell = client.shell(6, 6);
    let parent = shell.window();
    let parent_id = client.map(&mut display, &mut state, &parent);
    state.dispatch(Action::SetFloatingRect {
        id: parent_id,
        rect: Rect::new(100.0, 100.0, 700.0, 500.0),
    });

    let wm_dialog: XdgWmDialogV1 = client.bind(1);
    let child = shell.window();
    child.top.set_parent(Some(&parent.top));
    let _role: XdgDialogV1 = wm_dialog.get_xdg_dialog(&child.top, &shell.qh, ());
    let child_id = client.map(&mut display, &mut state, &child);

    // Tile child so it is the sole tiled window, then drag-detach it via BeginMove/UpdateGrab/EndGrab.
    state.dispatch(Action::ToggleFloating { id: child_id });
    assert!(!state.core.window(child_id).expect("child tiled").floating);
    assert!(!state.has_elevated_dialogs());

    state.dispatch(Action::BeginMove {
        window: child_id,
        pointer: (400.0, 400.0),
    });
    state.dispatch(Action::UpdateGrab {
        pointer: (520.0, 460.0),
    });
    state.dispatch(Action::EndGrab);
    assert!(
        state
            .core
            .window(child_id)
            .expect("child detached")
            .floating
    );
    assert!(
        state.has_elevated_dialogs(),
        "drag-detaching sole tiled parented dialog on EndGrab must restore dialog_parents"
    );

    // Toggling floating during overview must not exit parent fullscreen.
    state.dispatch(Action::SetFullscreen {
        id: parent_id,
        fullscreen: true,
    });
    state.dispatch(Action::FocusWindow { id: child_id });
    assert!(state.core.window(parent_id).expect("parent fs").fullscreen);
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::ToggleFloating { id: child_id });
    assert!(
        state
            .core
            .window(parent_id)
            .expect("parent fs preserved in overview")
            .fullscreen,
        "ToggleFloating during overview must not clear fullscreen on parent"
    );
}
