// SPDX-License-Identifier: MIT

use super::{
    ConnectedApp, ControlRequest, HeadlessHandle, Path, ShellChildGuard, Size, TempDir,
    bar_frame_ready, common, fetch_status, ipc_ok, poll_until, resolve_or_build_shell_binary,
    spawn_headless, wait_for_initial_shell_panels,
};
use kylver_protocol::ipc::SceneTarget;

fn select_layout(socket: &Path, id: &str) {
    ipc_ok(
        socket,
        &ControlRequest::LayoutSet {
            id: id.into(),
            output: None,
        },
    );
    assert_eq!(fetch_status(socket).outputs[0].active_layout, id);
}

fn assert_dock_frame(handle: &HeadlessHandle, key: &str) {
    let dock = poll_until(&format!("{key} commits a memfd frame"), || {
        handle
            .shell_panels()
            .expect("inspect shell panels")
            .into_iter()
            .find(|p| p.panel_id == key && p.last_frame_seq.is_some_and(|seq| seq > 0))
    });
    assert_eq!(dock.role, "panel");
    assert_eq!(dock.layer, "top");
    assert!(dock.has_ring && dock.visible, "{dock:?}");
    assert_eq!((dock.width, dock.height), (1280, 432));
    handle
        .send_pointer_motion(618., 680.)
        .expect("hover over shelf");
    poll_until("pointer hover commits another dock frame", || {
        handle
            .shell_panels()
            .ok()?
            .into_iter()
            .find(|p| p.panel_id == key && p.last_frame_seq > dock.last_frame_seq)
    });
}

fn minimized_client(handle: &HeadlessHandle, socket: &Path) -> (ConnectedApp, u64) {
    let app = ConnectedApp::connect_with_metadata(
        handle.socket_path(),
        "dock-test",
        "Restore this window",
    );
    let id = poll_until("test client registered", || {
        fetch_status(socket).windows.first().map(|w| w.id)
    });
    ipc_ok(socket, &ControlRequest::MinimizeWindow { id: Some(id) });
    let win = &fetch_status(socket).windows[0];
    assert!(win.minimized && !win.stashed);
    (app, id)
}

fn shelf_right(handle: &HeadlessHandle) -> i32 {
    // The number of seeded applications varies with the installed desktop files.
    let (mut inside, mut outside) = (640, 1280);
    while outside - inside > 1 {
        let x = (inside + outside) / 2;
        handle
            .send_pointer_motion(f64::from(x), 680.)
            .expect("probe shelf boundary");
        // Query on the same control queue so the probe cannot overtake the motion.
        match handle
            .compositor_snapshot()
            .expect("pointer target")
            .pointer_target
        {
            Some(SceneTarget::Panel { panel_id }) if panel_id.starts_with("dock:") => inside = x,
            _ => outside = x,
        }
    }
    outside
}

fn restore_from_shelf(handle: &HeadlessHandle, socket: &Path, id: u64) -> i32 {
    let right = shelf_right(handle);
    let restore_center = right - 8 - 52 - 26;
    handle
        .send_pointer_motion(f64::from(restore_center), 680.)
        .expect("point at minimized window");
    for pressed in [true, false] {
        handle
            .send_pointer_button(0x110, pressed)
            .expect("click minimized window");
    }
    poll_until("dock restores the original window", || {
        let status = fetch_status(socket);
        let win = status.windows.iter().find(|w| w.id == id)?;
        (!win.minimized && win.focused).then_some(())
    });
    right
}

fn minimize_from_menu(handle: &HeadlessHandle, socket: &Path, previous_right: i32) {
    let right = poll_until("restored item leaves the shelf", || {
        let edge = shelf_right(handle);
        (edge == previous_right - 26).then_some(edge)
    });
    let app_center = right - 8 - 52 - 16 - 26;
    handle
        .send_pointer_motion(f64::from(app_center), 680.)
        .expect("point at app");
    for pressed in [true, false] {
        handle
            .send_pointer_button(0x111, pressed)
            .expect("open app menu");
    }
    poll_until("app menu receives keyboard focus", || {
        matches!(fetch_status(socket).keyboard_owner, Some(SceneTarget::Panel{panel_id}) if panel_id.starts_with("dock:")).then_some(())
    });
    // Minimize is immediately above Quit.
    for key in [103, 103, 28] {
        for pressed in [true, false] {
            handle.send_key(key, pressed).expect("choose Minimize");
        }
    }
    poll_until("dock minimizes through the session control socket", || {
        let status = fetch_status(socket);
        let win = status.windows.first()?;
        (win.minimized && !win.stashed && !win.focused).then_some(())
    });
}

#[test]
fn floating_layout_starts_and_removes_dock() {
    let shell = resolve_or_build_shell_binary();
    let tmp = TempDir::new().expect("isolated dock fixture");
    let socket = tmp.path().join("control.sock");
    let cfg = common::TestConfig::in_dir(tmp.path())
        .with_socket_path(&tmp.path().join("wayland.sock"))
        .with_control_socket(socket.clone());
    let handle = spawn_headless(cfg.compositor_config(Size::new(1280, 720)))
        .expect("spawn headless compositor");
    let child = handle
        .spawn_trusted_shell(Some(shell), vec!["--no-watchers".into()])
        .expect("spawn trusted shell");
    let mut shell = ShellChildGuard::new(child);
    let initial = wait_for_initial_shell_panels(&handle);
    assert!(!initial.iter().any(|p| p.panel_id.starts_with("dock:")));
    let status = fetch_status(&socket);
    let output = &status.outputs[0];
    assert_eq!(output.active_layout, common::TEST_LAYOUT_ID);

    let (mut app, id) = minimized_client(&handle, &socket);
    select_layout(&socket, "kylver.floating");
    assert_dock_frame(&handle, &format!("dock:{}", output.name));
    assert_eq!(
        fetch_status(&socket).outputs[0]
            .exclusive_zones
            .map(|z| z[2]),
        Some(80)
    );

    let right = restore_from_shelf(&handle, &socket, id);
    minimize_from_menu(&handle, &socket, right);
    app.verify_alive();
    select_layout(&socket, common::TEST_LAYOUT_ID);
    let remaining = poll_until("dock panel removed after leaving floating", || {
        let panels = handle.shell_panels().expect("inspect shell panels");
        panels
            .iter()
            .all(|p| !p.panel_id.starts_with("dock:"))
            .then_some(panels)
    });
    assert!(
        remaining.iter().any(bar_frame_ready),
        "shell bar disappeared"
    );
    assert_eq!(
        fetch_status(&socket).outputs[0].exclusive_zones,
        output.exclusive_zones
    );
    shell.kill_and_wait();
    handle.stop().expect("stop headless compositor");
}
