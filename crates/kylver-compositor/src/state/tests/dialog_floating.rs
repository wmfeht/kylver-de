// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};

use kylver_tokens::WindowRuleStore;
use wayland_protocols::xdg::{
    dialog::v1::client::{xdg_dialog_v1::XdgDialogV1, xdg_wm_dialog_v1::XdgWmDialogV1},
    foreign::zv2::client::{
        zxdg_exported_v2::{self, ZxdgExportedV2},
        zxdg_exporter_v2::ZxdgExporterV2,
        zxdg_imported_v2::{self, ZxdgImportedV2},
        zxdg_importer_v2::ZxdgImporterV2,
    },
};

use super::*;

#[derive(Default)]
struct ExportedHandleData {
    handle: Mutex<Option<String>>,
}

#[derive(Default)]
struct ImportedData {
    destroyed: Mutex<bool>,
}

delegate_noop!(DesktopProtoClient: ignore ZxdgExporterV2);
delegate_noop!(DesktopProtoClient: ignore ZxdgImporterV2);

impl wayland_client::Dispatch<ZxdgExportedV2, Arc<ExportedHandleData>> for DesktopProtoClient {
    fn event(
        _: &mut Self,
        _: &ZxdgExportedV2,
        event: zxdg_exported_v2::Event,
        data: &Arc<ExportedHandleData>,
        _: &wayland_client::Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_exported_v2::Event::Handle { handle } = event {
            *data.handle.lock().expect("handle lock") = Some(handle);
        }
    }
}

impl wayland_client::Dispatch<ZxdgImportedV2, Arc<ImportedData>> for DesktopProtoClient {
    fn event(
        _: &mut Self,
        _: &ZxdgImportedV2,
        event: zxdg_imported_v2::Event,
        data: &Arc<ImportedData>,
        _: &wayland_client::Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, zxdg_imported_v2::Event::Destroyed) {
            *data.destroyed.lock().expect("destroyed lock") = true;
        }
    }
}

fn export_toplevel(
    client: &mut DesktopClient,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    window: &ClientWindow,
) -> (ZxdgExportedV2, String) {
    let exporter: ZxdgExporterV2 = client.bind(1);
    let data = Arc::new(ExportedHandleData::default());
    let exported = exporter.export_toplevel(&window.surface, &client.queue.handle(), data.clone());
    client.pump(display, state);
    let handle = data
        .handle
        .lock()
        .expect("handle lock")
        .clone()
        .expect("exported handle");
    (exported, handle)
}

fn import_toplevel(client: &DesktopClient, handle: String) -> (ZxdgImportedV2, Arc<ImportedData>) {
    let importer: ZxdgImporterV2 = client.bind(1);
    let data = Arc::new(ImportedData::default());
    let imported = importer.import_toplevel(handle, &client.queue.handle(), data.clone());
    (imported, data)
}

fn is_tiled_state(states: &[u32]) -> bool {
    [
        xdg_toplevel::State::TiledLeft,
        xdg_toplevel::State::TiledRight,
        xdg_toplevel::State::TiledTop,
        xdg_toplevel::State::TiledBottom,
    ]
    .iter()
    .any(|flag| states.contains(&u32::from(*flag)))
}

fn assert_first_configure_floating(client: &DesktopClient, start_idx: usize, label: &str) {
    let (size, states) = client
        .events
        .configure_history
        .get(start_idx)
        .unwrap_or_else(|| panic!("{label}: expected configure at index {start_idx}"));
    assert!(
        !is_tiled_state(states),
        "{label}: first configure must be floating, got size={size:?}, states={states:?}"
    );
}

fn assert_no_parent_split_configures(
    client: &DesktopClient,
    start_idx: usize,
    expected_size: (i32, i32),
    label: &str,
) {
    for (idx, (size, states)) in client.events.configure_history[start_idx..]
        .iter()
        .enumerate()
    {
        assert_eq!(
            *size, expected_size,
            "{label}: parent configure #{idx} changed size from {expected_size:?} to {size:?} (states={states:?})"
        );
    }
}

fn assert_centered_over(child_rect: Rect, anchor: Rect, label: &str) {
    let expected_cx = anchor.x + anchor.width * 0.5;
    let expected_cy = anchor.y + anchor.height * 0.5;
    let actual_cx = child_rect.x + child_rect.width * 0.5;
    let actual_cy = child_rect.y + child_rect.height * 0.5;
    assert!(
        (actual_cx - expected_cx).abs() <= 1.0 && (actual_cy - expected_cy).abs() <= 1.0,
        "{label}: child center ({actual_cx}, {actual_cy}) should align with anchor center ({expected_cx}, {expected_cy}), child={child_rect:?}, anchor={anchor:?}"
    );
}

#[test]
fn xdg_foreign_v2_cross_client_parent_floats_centered_without_reflow() {
    let (mut display, mut state, mut app_client) =
        desktop("kylver-xdg-foreign-test", Size::new(1600, 900));
    let mut portal_client =
        DesktopClient::connect(&mut display, &mut state, ClientState::default());
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));

    let app_shell = app_client.shell(6, 6);
    let parent = app_shell.window();
    let parent_id = app_client.map(&mut display, &mut state, &parent);
    let parent_rect_before = state
        .core
        .window(parent_id)
        .expect("parent")
        .desired_pose
        .rect;
    let parent_size_before = app_client.events.last_size;
    assert!(
        !state.core.window(parent_id).expect("parent").floating,
        "parent must start tiled"
    );

    let (_exported, handle) = export_toplevel(&mut app_client, &mut display, &mut state, &parent);
    let parent_hist_before = app_client.events.configure_history.len();

    let portal_shell = portal_client.shell(6, 6);
    let chooser = portal_shell.window();
    let (imported, _import_data) = import_toplevel(&portal_client, handle);
    imported.set_parent_of(&chooser.surface);
    let chooser_id = portal_client.map(&mut display, &mut state, &chooser);
    app_client.pump(&mut display, &mut state);

    assert_no_parent_split_configures(
        &app_client,
        parent_hist_before,
        parent_size_before,
        "xdg-foreign parent",
    );
    assert_first_configure_floating(&portal_client, 0, "xdg-foreign chooser");

    assert!(state.has_cross_client_parent(chooser_id));
    assert_eq!(state.modal_parent_window(chooser_id), Some(parent_id));
    assert!(!state.modal_windows.contains(&chooser_id));

    let chooser_win = state.core.window(chooser_id).expect("chooser");
    assert!(
        chooser_win.floating,
        "cross-client xdg-foreign v2 child must auto-float even without set_modal"
    );
    assert_centered_over(
        chooser_win.desired_pose.rect,
        parent_rect_before,
        "xdg-foreign chooser",
    );

    let parent_after = state.core.window(parent_id).expect("parent after");
    assert_eq!(
        parent_after.desired_pose.rect, parent_rect_before,
        "tiled parent must not reflow when cross-client dialog opens"
    );
    assert_eq!(parent_after.tiled_rect, parent_rect_before);
}

#[test]
fn xdg_foreign_v2_parent_destroyed_before_commit_and_late_set_parent() {
    let (mut display, mut state, mut app_client) =
        desktop("kylver-xdg-foreign-edge-test", Size::new(1600, 900));
    let mut portal_client =
        DesktopClient::connect(&mut display, &mut state, ClientState::default());
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));

    let app_shell = app_client.shell(6, 6);
    let doomed_parent = app_shell.window();
    let _doomed_id = app_client.map(&mut display, &mut state, &doomed_parent);
    let (exported, handle) =
        export_toplevel(&mut app_client, &mut display, &mut state, &doomed_parent);

    let portal_shell = portal_client.shell(6, 6);
    let orphan_child = portal_shell.window();
    let (imported, _import_data) = import_toplevel(&portal_client, handle.clone());
    imported.set_parent_of(&orphan_child.surface);
    portal_client.pump(&mut display, &mut state);

    exported.destroy();
    doomed_parent.top.destroy();
    doomed_parent.xdg.destroy();
    doomed_parent.surface.destroy();
    app_client.pump(&mut display, &mut state);
    portal_client.pump(&mut display, &mut state);

    let orphan_id = portal_client.map(&mut display, &mut state, &orphan_child);
    assert!(!state.has_cross_client_parent(orphan_id));
    assert!(!state.core.window(orphan_id).expect("orphan").floating);

    // Smithay emits zxdg_imported_v2::Event::Destroyed when importing a revoked handle.
    let (_revoked_imported, revoked_data) = import_toplevel(&portal_client, handle);
    portal_client.pump(&mut display, &mut state);
    assert!(
        *revoked_data.destroyed.lock().expect("destroyed lock"),
        "importing a destroyed handle must deliver zxdg_imported_v2::Event::Destroyed"
    );

    let live_parent = app_shell.window();
    let live_parent_id = app_client.map(&mut display, &mut state, &live_parent);
    let live_parent_rect = state
        .core
        .window(live_parent_id)
        .expect("live parent")
        .desired_pose
        .rect;
    let (_live_exported, live_handle) =
        export_toplevel(&mut app_client, &mut display, &mut state, &live_parent);

    let late_child = portal_shell.window();
    let late_child_id = portal_client.map(&mut display, &mut state, &late_child);
    assert!(
        !state
            .core
            .window(late_child_id)
            .expect("late child")
            .floating
    );

    let (live_imported, _live_import_data) = import_toplevel(&portal_client, live_handle);
    live_imported.set_parent_of(&late_child.surface);
    portal_client.pump(&mut display, &mut state);

    assert!(state.has_cross_client_parent(late_child_id));
    assert_eq!(
        state.modal_parent_window(late_child_id),
        Some(live_parent_id)
    );
    let late_win = state.core.window(late_child_id).expect("late win");
    assert!(late_win.floating);
    assert_centered_over(late_win.desired_pose.rect, live_parent_rect, "late parent");
}

#[test]
fn xdg_foreign_v2_relocates_unmapped_child_to_parent_background_workspace() {
    let (mut display, mut state, mut app_client) =
        desktop("kylver-xdg-foreign-ws-test", Size::new(1600, 900));
    let mut portal_client =
        DesktopClient::connect(&mut display, &mut state, ClientState::default());
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));

    let app_shell = app_client.shell(6, 6);
    let parent = app_shell.window();
    let parent_id = app_client.map(&mut display, &mut state, &parent);
    let parent_rect = Rect::new(100.0, 90.0, 720.0, 480.0);
    state.dispatch(Action::SetFloatingRect {
        id: parent_id,
        rect: parent_rect,
    });
    let (_exported, handle) = export_toplevel(&mut app_client, &mut display, &mut state, &parent);

    state.dispatch(Action::SwitchWorkspace(2));
    let other = app_shell.window();
    let other_id = app_client.map(&mut display, &mut state, &other);
    assert_eq!(state.core.focused_window(), Some(other_id));
    app_client.pump(&mut display, &mut state);
    let app_cfg_before = app_client.events.configure_count;

    let portal_shell = portal_client.shell(6, 6);
    let chooser = portal_shell.window();
    let (imported, _import_data) = import_toplevel(&portal_client, handle);
    imported.set_parent_of(&chooser.surface);
    let chooser_id = portal_client.map(&mut display, &mut state, &chooser);
    app_client.pump(&mut display, &mut state);

    assert_eq!(
        app_client.events.configure_count, app_cfg_before,
        "background dialog must not emit any configure to parent or other client window"
    );
    let chooser_win = state.core.window(chooser_id).expect("chooser");
    assert_eq!(chooser_win.workspace, 1);
    assert!(chooser_win.floating);
    let rect = chooser_win.floating_rect.expect("floating rect");
    assert_centered_over(rect, parent_rect, "background cross-client chooser");
    assert_eq!(state.core.focused_window(), Some(other_id));
}

#[test]
fn non_modal_xdg_dialog_v1_floats_centered_without_modal_scrim_or_reflow() {
    let (mut display, mut state, mut client) =
        desktop("kylver-non-modal-dialog-test", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    let shell = client.shell(6, 6);

    let base = shell.window();
    let base_id = client.map(&mut display, &mut state, &base);
    let base_rect_before = state.core.window(base_id).expect("base").desired_pose.rect;
    let base_size_before = client.events.last_size;
    let hist_before = client.events.configure_history.len();

    let dlg_win = shell.window();
    let wm_dialog: XdgWmDialogV1 = client.bind(1);
    let dlg: XdgDialogV1 = wm_dialog.get_xdg_dialog(&dlg_win.top, &shell.qh, ());
    let dlg_id = client.map(&mut display, &mut state, &dlg_win);

    let new_events = &client.events.configure_history[hist_before..];
    assert!(
        new_events
            .iter()
            .all(|(sz, states)| !is_tiled_state(states) || *sz == base_size_before),
        "expected no transient split tiled configure, got {new_events:?}"
    );
    assert!(
        new_events.iter().any(|(_, states)| !is_tiled_state(states)),
        "expected dialog first configure to be floating, got {new_events:?}"
    );

    assert!(state.has_xdg_dialog_role(dlg_id));
    assert!(!state.modal_windows.contains(&dlg_id));

    let usable = Rect::new(0.0, 36.0, 1600.0, 864.0);
    let win = state.core.window(dlg_id).expect("dialog");
    assert!(win.floating, "non-modal xdg_dialog_v1 must auto-float");
    assert_centered_over(win.desired_pose.rect, usable, "non-modal dialog");
    assert_eq!(
        state
            .core
            .window(base_id)
            .expect("base after")
            .desired_pose
            .rect,
        base_rect_before,
        "tiled window must not reflow when non-modal dialog opens"
    );

    dlg.destroy();
    client.pump(&mut display, &mut state);
    assert!(!state.has_xdg_dialog_role(dlg_id));
}

#[test]
fn xdg_dialog_v1_duplicate_get_errors_and_disconnect_cleans_up() {
    let (mut display, mut state, mut client) =
        desktop("kylver-xdg-dialog-dup-test", Size::new(1600, 900));
    let shell = client.shell(6, 6);
    let win = shell.window();
    let wm_dialog: XdgWmDialogV1 = client.bind(1);
    let _dlg1: XdgDialogV1 = wm_dialog.get_xdg_dialog(&win.top, &shell.qh, ());
    let win_id = client.map(&mut display, &mut state, &win);
    assert!(state.has_xdg_dialog_role(win_id));
    assert_eq!(state.xdg_dialog_surfaces.len(), 1);

    let _dlg2: XdgDialogV1 = wm_dialog.get_xdg_dialog(&win.top, &shell.qh, ());
    let _ = client.conn.flush();
    let _ = display.dispatch_clients(&mut state);
    let _ = display.flush_clients();
    let _ = client.queue.dispatch_pending(&mut client.events);
    let _ = client.conn.prepare_read().and_then(|g| g.read().ok());
    let proto_err = client.conn.protocol_error();
    assert!(
        proto_err.is_some(),
        "calling get_xdg_dialog twice on same xdg_toplevel must trigger AlreadyUsed protocol error"
    );

    drop(client);
    let _ = display.dispatch_clients(&mut state);
    let _ = display.flush_clients();
    assert!(
        state.xdg_dialog_surfaces.is_empty(),
        "disconnecting client must clean up xdg_dialog_surfaces"
    );
}

#[test]
fn dialog_over_fullscreen_parent_preserves_fullscreen() {
    let (mut display, mut state, mut app_client) =
        desktop("kylver-dialog-fs-parent-test", Size::new(1600, 900));
    let mut portal_client =
        DesktopClient::connect(&mut display, &mut state, ClientState::default());
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));

    let app_shell = app_client.shell(6, 6);
    let parent = app_shell.window();
    let parent_id = app_client.map(&mut display, &mut state, &parent);
    state.dispatch(Action::SetFullscreen {
        id: parent_id,
        fullscreen: true,
    });
    app_client.pump(&mut display, &mut state);
    let parent_size_before = app_client.events.last_size;
    let parent_hist_before = app_client.events.configure_history.len();

    let (_exported, handle) = export_toplevel(&mut app_client, &mut display, &mut state, &parent);

    let portal_shell = portal_client.shell(6, 6);
    let chooser = portal_shell.window();
    let (imported, _import_data) = import_toplevel(&portal_client, handle);
    imported.set_parent_of(&chooser.surface);
    let chooser_id = portal_client.map(&mut display, &mut state, &chooser);
    app_client.pump(&mut display, &mut state);

    assert!(
        state.core.window(parent_id).expect("parent").fullscreen,
        "opening a cross-client dialog over a fullscreen parent must preserve fullscreen"
    );
    assert_no_parent_split_configures(
        &app_client,
        parent_hist_before,
        parent_size_before,
        "fullscreen parent",
    );
    assert_first_configure_floating(&portal_client, 0, "chooser over fullscreen parent");
    assert!(state.core.window(chooser_id).expect("chooser").floating);
}

#[test]
fn fixed_size_hints_auto_float_centered_without_reflow() {
    let (mut display, mut state, mut client) =
        desktop("kylver-fixed-dialog-test", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    let shell = client.shell(6, 6);

    let base = shell.window();
    let base_id = client.map(&mut display, &mut state, &base);
    let base_rect_before = state.core.window(base_id).expect("base").desired_pose.rect;
    let base_size_before = client.events.last_size;
    let hist_before = client.events.configure_history.len();

    let fixed = shell.window();
    fixed.top.set_min_size(420, 300);
    fixed.top.set_max_size(420, 300);
    let fixed_id = client.map(&mut display, &mut state, &fixed);

    let new_events = &client.events.configure_history[hist_before..];
    assert!(
        new_events
            .iter()
            .all(|(sz, states)| !is_tiled_state(states) || *sz == base_size_before),
        "expected no transient split tiled configure, got {new_events:?}"
    );
    assert!(
        new_events.iter().any(|(_, states)| !is_tiled_state(states)),
        "expected fixed-size dialog first configure to be floating, got {new_events:?}"
    );

    let usable = Rect::new(0.0, 36.0, 1600.0, 864.0);
    let win = state.core.window(fixed_id).expect("fixed");
    assert!(win.floating, "fixed-size window must auto-float");
    assert_centered_over(win.desired_pose.rect, usable, "fixed-size dialog");
    let insets = crate::ssd_input::floating_window_ssd_insets(
        &state,
        fixed_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    assert_eq!(
        win.desired_pose.rect.width,
        420.0 + insets.left + insets.right
    );
    assert_eq!(
        win.desired_pose.rect.height,
        300.0 + insets.top + insets.bottom
    );
    assert_eq!(
        state
            .core
            .window(base_id)
            .expect("base after")
            .desired_pose
            .rect,
        base_rect_before,
        "tiled window must not reflow when fixed-size dialog opens"
    );
}

#[test]
fn non_dialog_rule_centered_false_stays_top_left_with_parent() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let user_rules = tmp.path().join("rules");
    std::fs::create_dir_all(&user_rules).expect("mkdir user rules");
    std::fs::write(
        user_rules.join("top-left.toml"),
        r#"
[match]
app_id = { mode = "exact", value = "org.example.Tool" }

[placement]
floating = true
centered = false
initial_size = [320, 220]
"#,
    )
    .expect("write rule");

    let (mut display, mut state, mut client) =
        desktop("kylver-centered-false-test", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    state.reload_rules_from_dirs(vec![user_rules.clone()], Some(user_rules));
    assert!(state.rules_store.last_errors().is_empty());

    let shell = client.shell(6, 6);
    let parent = shell.window();
    let parent_id = client.map(&mut display, &mut state, &parent);
    state.dispatch(Action::SetFloatingRect {
        id: parent_id,
        rect: Rect::new(500.0, 260.0, 700.0, 500.0),
    });

    let tool = shell.window();
    tool.top.set_parent(Some(&parent.top));
    tool.top.set_app_id("org.example.Tool".to_owned());
    let tool_id = client.map(&mut display, &mut state, &tool);

    let tool_win = state.core.window(tool_id).expect("tool");
    assert!(tool_win.floating);
    assert_eq!(tool_win.desired_pose.rect.x, 0.0);
    assert_eq!(tool_win.desired_pose.rect.y, 36.0);
}

#[test]
fn early_rule_float_recenters_on_first_buffer_commit() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let user_rules = tmp.path().join("rules");
    std::fs::create_dir_all(&user_rules).expect("mkdir user rules");
    std::fs::write(
        user_rules.join("recenter.toml"),
        r#"
[match]
app_id = { mode = "exact", value = "org.example.RecenterDialog" }

[placement]
floating = true
centered = true
"#,
    )
    .expect("write rule");

    let (mut display, mut state, mut client) =
        desktop("kylver-rule-recenter-test", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    state.reload_rules_from_dirs(vec![user_rules.clone()], Some(user_rules));
    assert!(state.rules_store.last_errors().is_empty());

    let shell = client.shell(6, 6);
    let win = shell.window();
    win.top.set_app_id("org.example.RecenterDialog".to_owned());
    let win_id = client.map(&mut display, &mut state, &win);
    assert!(state.core.window(win_id).expect("win").floating);

    let buf = commits_and_frames::square_buffer(&client, 480);
    win.surface.attach(Some(&buf), 0, 0);
    win.surface.commit();
    client.pump(&mut display, &mut state);

    let usable = Rect::new(0.0, 36.0, 1600.0, 864.0);
    let after = state.core.window(win_id).expect("win after buffer");
    let insets = crate::ssd_input::floating_window_ssd_insets(
        &state,
        win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    assert_eq!(
        after.desired_pose.rect.width,
        480.0 + insets.left + insets.right
    );
    assert_eq!(
        after.desired_pose.rect.height,
        480.0 + insets.top + insets.bottom
    );
    assert_centered_over(after.desired_pose.rect, usable, "recentered buffer dialog");
}

#[test]
fn remap_predicts_floating_for_fixed_size_and_rule_float() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let user_rules = tmp.path().join("rules");
    std::fs::create_dir_all(&user_rules).expect("mkdir user rules");
    std::fs::write(
        user_rules.join("remap.toml"),
        r#"
[match]
app_id = { mode = "exact", value = "org.example.RemapFloat" }

[placement]
floating = true
centered = true
"#,
    )
    .expect("write rule");

    let (mut display, mut state, mut client) =
        desktop("kylver-remap-float-test", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    state.reload_rules_from_dirs(vec![user_rules.clone()], Some(user_rules));

    let shell = client.shell(6, 6);
    let base = shell.window();
    let base_id = client.map(&mut display, &mut state, &base);
    let base_rect_before = state.core.window(base_id).expect("base").desired_pose.rect;
    let base_size_before = client.events.last_size;

    let win = shell.window();
    win.top.set_app_id("org.example.RemapFloat".to_owned());
    let buf = commits_and_frames::square_buffer(&client, 400);
    let _id1 = client.map(&mut display, &mut state, &win);
    win.surface.attach(Some(&buf), 0, 0);
    win.surface.commit();
    client.pump(&mut display, &mut state);

    win.surface.attach(None, 0, 0);
    win.surface.commit();
    client.pump(&mut display, &mut state);

    let base_top_id = base.top.id().protocol_id();
    let win_top_id = win.top.id().protocol_id();
    let base_hist_before = client
        .events
        .toplevel_configure_history
        .get(&base_top_id)
        .map_or(0, Vec::len);
    let win_hist_before = client
        .events
        .toplevel_configure_history
        .get(&win_top_id)
        .map_or(0, Vec::len);
    win.top.set_maximized();
    win.surface.commit();
    client.pump(&mut display, &mut state);

    let max_flag = u32::from(xdg_toplevel::State::Maximized);
    let win_events = &client.events.toplevel_configure_history[&win_top_id][win_hist_before..];
    assert!(
        win_events
            .iter()
            .any(|(_, states)| !is_tiled_state(states) && states.contains(&max_flag)),
        "remap configure for rule-floated window must predict floating+maximized, got {win_events:?}"
    );

    win.surface.attach(Some(&buf), 0, 0);
    win.surface.commit();
    client.pump(&mut display, &mut state);

    let base_events = client
        .events
        .toplevel_configure_history
        .get(&base_top_id)
        .map_or(&[][..], |v| &v[base_hist_before..]);
    for (idx, (size, states)) in base_events.iter().enumerate() {
        assert_eq!(
            *size, base_size_before,
            "remap base configure #{idx} changed size from {base_size_before:?} to {size:?} (states={states:?})"
        );
    }
    assert_eq!(
        state
            .core
            .window(base_id)
            .expect("base after remap")
            .desired_pose
            .rect,
        base_rect_before
    );
}

#[test]
fn bundled_portal_rules_float_and_user_enabled_false_suppresses() {
    let repo_rules = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../rules");
    assert!(repo_rules.is_dir(), "expected repo rules/ directory");

    let tmp = tempfile::tempdir().expect("tempdir");
    let user_rules = tmp.path().join("rules");
    std::fs::create_dir_all(&user_rules).expect("mkdir user rules");

    let (mut display, mut state, mut client) =
        desktop("kylver-rules-portal-test", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    state.reload_rules_from_dirs(
        vec![repo_rules.clone(), user_rules.clone()],
        Some(user_rules.clone()),
    );
    assert!(
        state.rules_store.last_errors().is_empty(),
        "bundled rules/*.toml must load with zero errors, got {:?}",
        state.rules_store.last_errors()
    );
    assert_eq!(state.rules_store.rules().len(), 6);

    let shell = client.shell(6, 6);
    let base = shell.window();
    let base_id = client.map(&mut display, &mut state, &base);
    let base_rect_before = state.core.window(base_id).expect("base").desired_pose.rect;
    let base_size_before = client.events.last_size;
    let hist_before = client.events.configure_history.len();

    let portal = shell.window();
    portal.top.set_app_id("xdg-desktop-portal-gtk".to_owned());
    let portal_id = client.map(&mut display, &mut state, &portal);

    let new_events = &client.events.configure_history[hist_before..];
    assert!(
        new_events
            .iter()
            .all(|(sz, states)| !is_tiled_state(states) || *sz == base_size_before),
        "expected no transient split tiled configure, got {new_events:?}"
    );
    assert!(
        new_events.iter().any(|(_, states)| !is_tiled_state(states)),
        "expected portal first configure to be floating, got {new_events:?}"
    );

    let usable = Rect::new(0.0, 36.0, 1600.0, 864.0);
    let portal_win = state.core.window(portal_id).expect("portal");
    assert!(
        portal_win.floating,
        "bundled portal-gtk.toml must float xdg-desktop-portal-gtk"
    );
    assert_centered_over(portal_win.desired_pose.rect, usable, "portal rule");
    assert_eq!(
        state
            .core
            .window(base_id)
            .expect("base after")
            .desired_pose
            .rect,
        base_rect_before,
        "tiled window must not reflow when rule-floated portal dialog opens"
    );

    std::fs::write(
        user_rules.join("portal-gtk.toml"),
        r#"
[rule]
enabled = false

[match]
app_id = { mode = "exact", value = "xdg-desktop-portal-gtk" }
"#,
    )
    .expect("write override");
    std::fs::write(
        user_rules.join("xdg-desktop-portal-glob.toml"),
        r#"
[rule]
enabled = false

[match]
app_id = { mode = "glob", value = "xdg-desktop-portal-*" }
"#,
    )
    .expect("write glob override");
    state.reload_rules_from_dirs(vec![repo_rules, user_rules.clone()], Some(user_rules));
    assert!(state.rules_store.last_errors().is_empty());

    let portal2 = shell.window();
    portal2.top.set_app_id("xdg-desktop-portal-gtk".to_owned());
    let portal2_id = client.map(&mut display, &mut state, &portal2);
    assert!(
        !state.core.window(portal2_id).expect("portal2").floating,
        "user enabled = false override must suppress bundled portal rules"
    );

    state.set_rules_store(WindowRuleStore::in_memory(Vec::new()));
}

#[test]
fn rules_watcher_live_reloads_new_user_rule_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let user_rules = tmp.path().join("rules");
    std::fs::create_dir_all(&user_rules).expect("mkdir user rules");

    let (mut display, mut state, mut client) =
        desktop("kylver-rules-watch-test", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    state.reload_rules_from_dirs(vec![user_rules.clone()], Some(user_rules.clone()));
    state.rules_watcher = Some(
        crate::theme_watch::ThemeWatcher::new(Vec::new(), vec![user_rules.clone()])
            .expect("watcher"),
    );

    std::fs::write(
        user_rules.join("live-dialog.toml"),
        r#"
[match]
app_id = { mode = "exact", value = "org.example.LiveDialog" }

[placement]
floating = true
centered = true
"#,
    )
    .expect("write live rule");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while state.rules_store.rules().is_empty() {
        state.poll_rules_watcher();
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for rules_watcher live reload"
        );
        std::thread::sleep(std::time::Duration::from_millis(15));
    }

    let shell = client.shell(6, 6);
    let win = shell.window();
    win.top.set_app_id("org.example.LiveDialog".to_owned());
    let win_id = client.map(&mut display, &mut state, &win);
    assert!(
        state.core.window(win_id).expect("live window").floating,
        "live-reloaded rule must float matching new window"
    );
}
