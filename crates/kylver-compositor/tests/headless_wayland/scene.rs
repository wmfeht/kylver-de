// SPDX-License-Identifier: MIT

use super::*;
use kylver_protocol::automation::OutcomeStrength;
use kylver_protocol::ipc::{
    CompositorSnapshot, ControlRequest, ControlResponse, OverviewAction, SceneTarget, send_request,
};

fn request(handle: &HeadlessHandle, command: ControlRequest) {
    let path = handle.control_socket_path().expect("private IPC");
    let reply = send_request(path, &command).expect("IPC reply");
    assert!(matches!(reply, ControlResponse::Ok { .. }), "{reply:?}");
}

fn settled(
    handle: &HeadlessHandle,
    clients: &mut [Session; 2],
    windows: &[ManagedTestWindow; 2],
) -> CompositorSnapshot {
    let limit = Instant::now() + Duration::from_secs(4);
    loop {
        for (client, window) in clients.iter_mut().zip(windows) {
            client.sync("configure");
            window.ack_and_attach(&mut client.state);
        }
        let state = handle.compositor_snapshot().expect("snapshot");
        if !state.settling && state.windows.len() == 2 {
            return state;
        }
        assert!(
            Instant::now() < limit,
            "layout did not settle: {:?}",
            state.windows
        );
        std::thread::sleep(Duration::from_millis(8));
    }
}

#[test]
fn scene_tracks_explicit_layout_window_targets_and_settled_geometry() {
    let harness = TestHarness::start_with_control(Size::new(1200, 800));
    let handle = &harness.handle;
    let initial = handle.compositor_snapshot().expect("empty");
    assert_eq!(
        initial.max_outcome_strength,
        Some(OutcomeStrength::Committed)
    );
    let output = initial.outputs[0].name.clone();
    let mut clients = [harness.connect(), harness.connect()];
    let windows = [clients[0].map(1), clients[1].map(2)];
    let mapped = settled(handle, &mut clients, &windows);
    assert!(mapped.structural_revision >= initial.structural_revision + 2);
    let mut revision = mapped.structural_revision;
    for layout in [
        "kylver.dwindle",
        "kylver.scroll",
        "kylver.floating",
        "kylver.master",
    ] {
        request(
            handle,
            ControlRequest::LayoutSet {
                id: layout.into(),
                output: Some(output.clone()),
            },
        );
        let state = settled(handle, &mut clients, &windows);
        assert_eq!(state.outputs[0].active_layout, layout);
        assert!(state.structural_revision > revision);
        revision = state.structural_revision;
        if layout == "kylver.master" || layout == "kylver.dwindle" {
            let [x, y, w, h] = state.windows[0].geometry;
            let [u, v, a, b] = state.windows[1].geometry;
            assert!(x + w <= u || u + a <= x || y + h <= v || v + b <= y);
        }
        for window in &state.windows {
            let [_, y, w, h] = window.geometry;
            assert!(y >= 0 && w > 0 && h > 0);
            assert!(!window.settling);
            assert_eq!(window.desired_bounds_logical, Some(window.geometry));
            assert_eq!(window.visual_bounds_logical, Some(window.geometry));
        }
    }
    let state = settled(handle, &mut clients, &windows);
    let first = state.windows[0].id;
    let second = &state.windows[1];
    let [x, y, w, h] = second.geometry;
    handle
        .send_pointer_motion(f64::from(x + w / 2), f64::from(y + h / 2))
        .expect("pointer");
    request(handle, ControlRequest::WindowFocus { id: first });
    let state = settled(handle, &mut clients, &windows);
    assert_eq!(state.focused_window_id, Some(first));
    assert_eq!(
        state.keyboard_owner,
        Some(SceneTarget::Window { window_id: first })
    );
    assert_eq!(
        state.pointer_target,
        Some(SceneTarget::Window {
            window_id: second.id
        })
    );
    let transient = clients[0].map(3);
    transient.destroy();
    clients[0].sync("map and remove");
    let closed = handle
        .compositor_snapshot()
        .expect("after transient window");
    assert_eq!(closed.windows.len(), 2);
    assert!(closed.structural_revision >= state.structural_revision + 2);
    for window in windows {
        window.destroy();
    }
    harness.handle.stop().expect("shutdown");
}

#[test]
fn scene_tracks_explicit_stash_workspace_overview_and_float() {
    let harness = TestHarness::start_with_control(Size::new(1200, 800));
    let handle = &harness.handle;
    let mut clients = [harness.connect(), harness.connect()];
    let windows = [clients[0].map(1), clients[1].map(2)];
    let mapped = settled(handle, &mut clients, &windows);
    let target = mapped.windows[0].id;
    let id = Some(target);
    let mut apply = |command| {
        request(handle, command);
        settled(handle, &mut clients, &windows)
    };
    let window = |snapshot: CompositorSnapshot| {
        snapshot
            .windows
            .into_iter()
            .find(|win| win.id == target)
            .expect("target")
    };
    let toggled = apply(ControlRequest::WindowToggleFloat { id });
    assert_ne!(window(toggled).floating, mapped.windows[0].floating);
    assert!(window(apply(ControlRequest::StashWindow { id })).stashed);
    let switched = apply(ControlRequest::SwitchWorkspace {
        id: 2,
        output: Some(mapped.outputs[0].name.clone()),
    });
    assert_eq!(switched.outputs[0].active_workspace, 2);
    let restored = window(apply(ControlRequest::UnstashWindow { id }));
    assert!(!restored.stashed);
    assert_eq!(restored.workspace_id, 2);
    assert_eq!(
        restored.visual_bounds_logical,
        restored.desired_bounds_logical
    );
    let overview = apply(ControlRequest::Overview {
        action: OverviewAction::Open,
    });
    assert_eq!(overview.keyboard_owner, Some(SceneTarget::Overview));
    let closed = apply(ControlRequest::Overview {
        action: OverviewAction::Close { confirm: false },
    });
    assert!(closed.overview.is_none());
    assert!(closed.structural_revision > overview.structural_revision);
    for window in windows {
        window.destroy();
    }
    harness.handle.stop().expect("shutdown");
}

fn check_buffer_transitions(
    handle: &HeadlessHandle,
    session: &mut Session,
    surface: &wl_surface::WlSurface,
    xdg: &xdg_surface::XdgSurface,
    buffer: &wl_buffer::WlBuffer,
) {
    let mut commit = || {
        surface.commit();
        session.sync("commit surface");
        handle
            .compositor_snapshot()
            .expect("snapshot")
            .structural_revision
    };
    xdg.set_window_geometry(0, 0, 4, 4);
    let configured = commit();
    surface.attach(Some(buffer), 0, 0);
    let mapped = commit();
    assert!(mapped > configured, "first buffer must advance revision");
    surface.attach(Some(buffer), 0, 0);
    surface.damage(0, 0, 4, 4);
    assert_eq!(commit(), mapped, "same-size redraw must preserve revision");
    surface.attach(None, 0, 0);
    assert!(commit() > mapped, "removal must advance revision");
}

#[test]
fn scene_tracks_toplevel_buffer_transitions_after_geometry_commit() {
    let harness = TestHarness::start(Size::new(1200, 800));
    let mut session = harness.connect();
    let w = session.create(1);
    session.wait(|s| s.pending_serials.contains_key(&1));
    w.xdg_surface
        .ack_configure(session.state.pending_serials[&1]);
    check_buffer_transitions(
        &harness.handle,
        &mut session,
        &w.surface,
        &w.xdg_surface,
        &w.buffer,
    );
    w.destroy();
    harness.handle.stop().expect("shutdown");
}

#[test]
fn scene_tracks_popup_buffer_transitions_after_geometry_commit() {
    let harness = TestHarness::start(Size::new(1200, 800));
    let mut session = harness.connect();
    let w = session.map(1);
    let compositor = session.state.compositor.as_ref().expect("wl_compositor");
    let wm = session.state.wm_base.as_ref().expect("xdg_wm_base");
    let surface = compositor.create_surface(&session.qh, ());
    let xdg = wm.get_xdg_surface(&surface, &session.qh, 2);
    let pos = wm.create_positioner(&session.qh, ());
    pos.set_size(4, 4);
    pos.set_anchor_rect(0, 0, 1, 1);
    let popup = xdg.get_popup(Some(&w.xdg_surface), &pos, &session.qh, 2);
    surface.commit();
    session.wait(|s| s.pending_serials.contains_key(&2));
    xdg.ack_configure(session.state.pending_serials[&2]);
    check_buffer_transitions(&harness.handle, &mut session, &surface, &xdg, &w.buffer);
    popup.destroy();
    xdg.destroy();
    surface.destroy();
    pos.destroy();
    w.destroy();
    harness.handle.stop().expect("shutdown");
}

#[test]
fn targeted_input_revalidates_before_sending_complete_taps() {
    use kylver_protocol::automation::command::Modifier::{Ctrl, Shift};
    use wl_keyboard::KeyState::{Pressed, Released};
    let harness = TestHarness::start_with_control(Size::new(1200, 800));
    let handle = &harness.handle;
    let mut clients = [harness.connect(), harness.connect()];
    for client in &mut clients {
        client.bind_keyboard("bind keyboard");
        client.sync("wl_keyboard bound");
    }
    let windows = [clients[0].map(1), clients[1].map(2)];
    let mapped = settled(handle, &mut clients, &windows);
    let id = mapped.focused_window_id.expect("focused window");
    let other = mapped
        .windows
        .iter()
        .find(|w| w.id != id)
        .expect("second window")
        .id;
    let rev = mapped.structural_revision;
    let deliver = |target, revision, dry_run, keys| {
        handle
            .send_window_keys(WindowId(target), revision, dry_run, keys)
            .expect("targeted batch")
    };
    let batch = vec![
        (30, Some(Shift)),
        (15, Some(Shift)),
        (38, Some(Ctrl)),
        (57, None),
        (28, None),
    ];
    assert!(!deliver(other, rev, false, batch.clone()));
    assert!(!deliver(id, rev + 1, false, batch.clone()));
    assert!(!deliver(id, rev, false, vec![(30, None), (125, None)]));
    assert!(deliver(id, rev, true, batch.clone()), "{mapped:?}");
    for client in &mut clients {
        client.sync("after refusals and rehearsal");
        assert!(client.state.keyboard_events.is_empty());
    }
    assert!(deliver(id, rev, false, batch.clone()));
    let mut recipients = 0;
    for client in &mut clients {
        client.sync("after targeted delivery");
        if client.state.keyboard_entered {
            recipients += 1;
            assert_eq!(
                client.state.keyboard_events,
                [
                    (42, Pressed),
                    (30, Pressed),
                    (30, Released),
                    (42, Released),
                    (42, Pressed),
                    (15, Pressed),
                    (15, Released),
                    (42, Released),
                    (29, Pressed),
                    (38, Pressed),
                    (38, Released),
                    (29, Released),
                    (57, Pressed),
                    (57, Released),
                    (28, Pressed),
                    (28, Released)
                ]
            );
            assert_eq!(client.state.keyboard_modifiers.last(), Some(&(0, 0, 0, 0)));
        } else {
            assert!(client.state.keyboard_events.is_empty());
        }
        client.state.keyboard_events.clear();
    }
    assert_eq!(recipients, 1);
    request(
        handle,
        ControlRequest::Overview {
            action: OverviewAction::Open,
        },
    );
    let overview = settled(handle, &mut clients, &windows);
    assert!(!deliver(id, overview.structural_revision, false, batch));
    for client in &mut clients {
        client.sync("after overview refusal");
        assert!(client.state.keyboard_events.is_empty());
    }
    for window in windows {
        window.destroy();
    }
    harness.handle.stop().expect("shutdown");
}
