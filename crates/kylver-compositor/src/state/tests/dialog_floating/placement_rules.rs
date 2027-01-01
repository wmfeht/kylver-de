// SPDX-License-Identifier: MIT

use std::os::fd::AsFd;

use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_shm::{Format, WlShm},
};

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

fn shm_rect_buffer(client: &DesktopClient, width: i32, height: i32) -> WlBuffer {
    let shm = client.bind::<WlShm>(1);
    let qh = client.queue.handle();
    let memfd =
        memfd_create(c"kylver-settings-rule-test", MemfdFlags::CLOEXEC).expect("memfd_create");
    let file = std::fs::File::from(memfd);
    let len = width * height * 4;
    file.set_len(len.try_into().expect("positive size"))
        .expect("set_len");
    let pool = shm.create_pool(file.as_fd(), len, &qh, ());
    pool.create_buffer(0, width, height, width * 4, Format::Argb8888, &qh, ())
}

fn repo_rules_dir() -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../rules");
    assert!(dir.is_dir(), "expected repo rules/ directory");
    dir
}

#[test]
fn bundled_settings_rule_floats_centers_sizes_and_allows_manual_tiling() {
    let repo_rules = repo_rules_dir();

    let (mut display, mut state, mut client) =
        desktop("kylver-rules-settings-test", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    state.reload_rules_from_dirs(vec![repo_rules], None);
    assert!(
        state.rules_store.last_errors().is_empty(),
        "bundled rules/*.toml must load with zero errors, got {:?}",
        state.rules_store.last_errors()
    );

    let shell = client.shell(6, 6);
    let base = shell.window();
    let base_id = client.map(&mut display, &mut state, &base);
    let base_rect_before = state.core.window(base_id).expect("base").desired_pose.rect;
    let base_size_before = client.events.last_size;
    let base_hist_before = toplevel_configure_len(&client, &base);

    let settings = shell.window();
    settings.top.set_app_id("org.kylver.Settings".to_owned());
    settings.top.set_title("Kylver Settings".to_owned());
    let settings_id = client.map(&mut display, &mut state, &settings);

    assert_toplevel_no_split_configures_since(
        &client,
        &base,
        base_hist_before,
        base_size_before,
        "settings rule base",
    );
    assert_toplevel_first_configure_floating(&client, &settings, "settings rule");

    let settings_top_id = settings.top.id().protocol_id();
    let (first_size, _) = client
        .events
        .toplevel_configure_history
        .get(&settings_top_id)
        .and_then(|h| h.first())
        .expect("initial configure for settings");
    assert_eq!(*first_size, (1200, 760));

    let usable = Rect::new(0.0, 36.0, 1600.0, 864.0);
    let insets = crate::ssd_input::floating_window_ssd_insets(
        &state,
        settings_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let settings_win = state.core.window(settings_id).expect("settings");
    assert!(
        settings_win.floating,
        "bundled kylver-settings.toml must float org.kylver.Settings"
    );
    assert_eq!(
        settings_win.desired_pose.rect.width,
        1200.0 + insets.left + insets.right
    );
    assert_eq!(
        settings_win.desired_pose.rect.height,
        760.0 + insets.top + insets.bottom
    );
    assert_centered_over(settings_win.desired_pose.rect, usable, "settings rule");
    assert_eq!(
        state
            .core
            .window(base_id)
            .expect("base after")
            .desired_pose
            .rect,
        base_rect_before,
        "tiled window must not reflow when Settings opens"
    );

    let buf = shm_rect_buffer(&client, 1200, 760);
    settings.surface.attach(Some(&buf), 0, 0);
    settings.surface.commit();
    client.pump(&mut display, &mut state);

    state.dispatch(Action::ToggleFloating { id: settings_id });
    assert!(
        !state
            .core
            .window(settings_id)
            .expect("settings tiled")
            .floating,
        "user must be able to manually tile Settings"
    );

    settings.top.set_title("Kylver Settings — Audio".to_owned());
    settings.surface.commit();
    client.pump(&mut display, &mut state);
    assert!(
        !state
            .core
            .window(settings_id)
            .expect("settings remains tiled")
            .floating,
        "manual tiling must stick across subsequent title updates and commits"
    );

    state.set_rules_store(WindowRuleStore::in_memory(Vec::new()));
}

#[test]
fn bundled_settings_rule_clamps_on_small_display_and_stays_compact_on_ultrawide() {
    let repo_rules = repo_rules_dir();

    let (mut small_display, mut small_state, mut small_client) =
        desktop("kylver-rules-settings-small", Size::new(1280, 720));
    small_state.dispatch(Action::SetTopInset(36));
    small_state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    small_state.reload_rules_from_dirs(vec![repo_rules.clone()], None);
    let small_shell = small_client.shell(6, 6);
    let small_settings = small_shell.window();
    small_settings
        .top
        .set_app_id("org.kylver.Settings".to_owned());
    let small_id = small_client.map(&mut small_display, &mut small_state, &small_settings);
    let small_rect = small_state
        .core
        .window(small_id)
        .expect("small settings")
        .desired_pose
        .rect;
    let small_insets = crate::ssd_input::floating_window_ssd_insets(
        &small_state,
        small_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let small_usable = Rect::new(0.0, 36.0, 1280.0, 684.0);
    assert!(small_state.core.window(small_id).expect("win").floating);
    assert_eq!(
        small_rect.width,
        (1200.0 + small_insets.left + small_insets.right).clamp(160.0, small_usable.width)
    );
    assert_eq!(small_rect.y, 36.0);
    assert_eq!(small_rect.height, 684.0);
    assert_centered_over(small_rect, small_usable, "small display settings");
    small_state.set_rules_store(WindowRuleStore::in_memory(Vec::new()));

    let (mut wide_display, mut wide_state, mut wide_client) =
        desktop("kylver-rules-settings-wide", Size::new(3440, 1440));
    wide_state.dispatch(Action::SetTopInset(36));
    wide_state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    wide_state.reload_rules_from_dirs(vec![repo_rules], None);
    let wide_shell = wide_client.shell(6, 6);
    let wide_settings = wide_shell.window();
    wide_settings
        .top
        .set_app_id("org.kylver.Settings".to_owned());
    let wide_id = wide_client.map(&mut wide_display, &mut wide_state, &wide_settings);
    let wide_insets = crate::ssd_input::floating_window_ssd_insets(
        &wide_state,
        wide_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let wide_usable = Rect::new(0.0, 36.0, 3440.0, 1404.0);
    let wide_win = wide_state.core.window(wide_id).expect("wide settings");
    assert!(wide_win.floating);
    assert_eq!(
        wide_win.desired_pose.rect.width,
        1200.0 + wide_insets.left + wide_insets.right
    );
    assert_eq!(
        wide_win.desired_pose.rect.height,
        760.0 + wide_insets.top + wide_insets.bottom
    );
    assert_centered_over(
        wide_win.desired_pose.rect,
        wide_usable,
        "ultrawide settings",
    );
    wide_state.set_rules_store(WindowRuleStore::in_memory(Vec::new()));
}

#[test]
fn user_rules_override_bundled_settings_default_by_priority_and_filename() {
    let repo_rules = repo_rules_dir();
    let tmp = tempfile::tempdir().expect("tempdir");
    let user_rules = tmp.path().join("rules");
    std::fs::create_dir_all(&user_rules).expect("mkdir user rules");

    let (mut display, mut state, mut client) =
        desktop("kylver-rules-settings-override", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));

    let early_override = user_rules.join("a-settings-tiled.toml");
    std::fs::write(
        &early_override,
        r#"
[match]
app_id = { mode = "exact", value = "org.kylver.Settings" }

[placement]
floating = false
"#,
    )
    .expect("write early user override");
    state.reload_rules_from_dirs(
        vec![repo_rules.clone(), user_rules.clone()],
        Some(user_rules.clone()),
    );
    assert!(state.rules_store.last_errors().is_empty());

    let shell = client.shell(6, 6);
    let tiled_by_rule = shell.window();
    tiled_by_rule
        .top
        .set_app_id("org.kylver.Settings".to_owned());
    let tiled_id = client.map(&mut display, &mut state, &tiled_by_rule);
    assert!(
        !state
            .core
            .window(tiled_id)
            .expect("settings overridden tiled")
            .floating,
        "exact-match user rule at default priority must override bundled kylver-settings.toml"
    );

    std::fs::remove_file(&early_override).expect("remove early override");
    std::fs::write(
        user_rules.join("kylver-settings.toml"),
        r#"
[rule]
enabled = false

[match]
app_id = { mode = "exact", value = "org.kylver.Settings" }
"#,
    )
    .expect("write suppression override");
    state.reload_rules_from_dirs(vec![repo_rules, user_rules.clone()], Some(user_rules));
    assert!(state.rules_store.last_errors().is_empty());

    let suppressed = shell.window();
    suppressed.top.set_app_id("org.kylver.Settings".to_owned());
    let suppressed_id = client.map(&mut display, &mut state, &suppressed);
    assert!(
        !state
            .core
            .window(suppressed_id)
            .expect("settings suppressed")
            .floating,
        "same-filename enabled = false override must suppress bundled kylver-settings.toml"
    );

    state.set_rules_store(WindowRuleStore::in_memory(Vec::new()));
}
