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
    assert!(
        !state.core.window(parent_id).expect("parent").floating,
        "parent must start tiled"
    );

    let (_exported, handle) = export_toplevel(&mut app_client, &mut display, &mut state, &parent);

    let portal_shell = portal_client.shell(6, 6);
    let chooser = portal_shell.window();
    let (imported, _import_data) = import_toplevel(&portal_client, handle);
    imported.set_parent_of(&chooser.surface);
    let chooser_id = portal_client.map(&mut display, &mut state, &chooser);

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

    let portal_shell = portal_client.shell(6, 6);
    let chooser = portal_shell.window();
    let (imported, _import_data) = import_toplevel(&portal_client, handle);
    imported.set_parent_of(&chooser.surface);
    let chooser_id = portal_client.map(&mut display, &mut state, &chooser);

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

    let dlg_win = shell.window();
    let wm_dialog: XdgWmDialogV1 = client.bind(1);
    let dlg: XdgDialogV1 = wm_dialog.get_xdg_dialog(&dlg_win.top, &shell.qh, ());
    let dlg_id = client.map(&mut display, &mut state, &dlg_win);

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
fn fixed_size_hints_auto_float_centered_without_reflow() {
    let (mut display, mut state, mut client) =
        desktop("kylver-fixed-dialog-test", Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));
    state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
    let shell = client.shell(6, 6);

    let base = shell.window();
    let base_id = client.map(&mut display, &mut state, &base);
    let base_rect_before = state.core.window(base_id).expect("base").desired_pose.rect;

    let fixed = shell.window();
    fixed.top.set_min_size(420, 300);
    fixed.top.set_max_size(420, 300);
    let fixed_id = client.map(&mut display, &mut state, &fixed);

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

    let shell = client.shell(6, 6);
    let base = shell.window();
    let base_id = client.map(&mut display, &mut state, &base);
    let base_rect_before = state.core.window(base_id).expect("base").desired_pose.rect;

    let portal = shell.window();
    portal.top.set_app_id("xdg-desktop-portal-gtk".to_owned());
    let portal_id = client.map(&mut display, &mut state, &portal);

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
