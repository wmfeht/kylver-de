use super::*;

#[test]
fn xdg_dialog_modal_floats_above_parent_intercepts_focus_and_restores_parent_focus() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-xdg-dialog-test".to_owned(),
        Size::new(1600, 900),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    state.dispatch(Action::SetTopInset(36));

    let (srv, cli) = UnixStream::pair().expect("pair");
    let _server_client = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = wayland_client::Connection::from_socket(cli).expect("connect");
    let mut queue = conn.new_event_queue::<DesktopProtoClient>();
    let qh = queue.handle();
    let mut client = DesktopProtoClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

    let compositor = client.compositor.clone().expect("wl_compositor");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let wm_dialog = client.wm_dialog.clone().expect("xdg_wm_dialog_v1 bound");

    // Parent toplevel P.
    let parent_surf = compositor.create_surface(&qh, ());
    let parent_xdg = wm_base.get_xdg_surface(&parent_surf, &qh, ());
    let parent_tl = parent_xdg.get_toplevel(&qh, ());
    parent_surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let parent_id = *state.windows.keys().next().expect("parent window");
    let parent_rect = Rect::new(200.0, 100.0, 900.0, 600.0);
    state.dispatch(Action::SetFloatingRect {
        id: parent_id,
        rect: parent_rect,
    });
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }

    // Modal child M1 with parent P.
    let modal1_surf = compositor.create_surface(&qh, ());
    let modal1_xdg = wm_base.get_xdg_surface(&modal1_surf, &qh, ());
    let modal1_tl = modal1_xdg.get_toplevel(&qh, ());
    modal1_tl.set_parent(Some(&parent_tl));
    let modal1_dlg = wm_dialog.get_xdg_dialog(&modal1_tl, &qh, ());
    modal1_surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let modal1_id = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != parent_id)
        .expect("modal1 window");

    modal1_dlg.set_modal();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

    assert!(state.modal_windows.contains(&modal1_id));
    assert_eq!(state.modal_parent_window(modal1_id), Some(parent_id));
    assert!(state.has_active_modal_child(parent_id));
    assert_eq!(state.topmost_modal_descendant(parent_id), Some(modal1_id));
    assert_eq!(state.core.focused_window(), Some(modal1_id));

    // Modal child must auto-float centered over parent's rect inside usable bounds.
    let m1_win = state.core.window(modal1_id).expect("modal1");
    assert!(m1_win.floating, "modal dialog must auto-float");
    let m1_rect = m1_win.desired_pose.rect;
    let expected_cx = parent_rect.x + parent_rect.width * 0.5;
    let expected_cy = parent_rect.y + parent_rect.height * 0.5;
    let actual_cx = m1_rect.x + m1_rect.width * 0.5;
    let actual_cy = m1_rect.y + m1_rect.height * 0.5;
    assert!(
        (actual_cx - expected_cx).abs() <= 1.0 && (actual_cy - expected_cy).abs() <= 1.0,
        "modal center ({actual_cx}, {actual_cy}) should align with parent center ({expected_cx}, {expected_cy})"
    );
    assert!(m1_rect.y >= 36.0 && m1_rect.y + m1_rect.height <= 900.0);

    // Even if parent is fullscreen (z=500), modal effective z-index must strictly exceed it,
    // and redirecting focus to the modal child must keep the parent fullscreen.
    state.dispatch(Action::SetFullscreen {
        id: parent_id,
        fullscreen: true,
    });
    assert_eq!(state.core.focused_window(), Some(modal1_id));
    assert!(
        state.core.window(parent_id).expect("parent").fullscreen,
        "fullscreen parent must stay fullscreen while focus redirects to its modal child"
    );
    let parent_fs_z = state
        .visual_pose(parent_id)
        .expect("fullscreen parent pose")
        .z_index;
    assert_eq!(parent_fs_z, 500);
    let m1_z = state.visual_pose(modal1_id).expect("modal1 pose").z_index;
    assert!(
        state.effective_modal_z_index(modal1_id, m1_z)
            > state.effective_modal_z_index(parent_id, parent_fs_z),
        "modal dialog must stack strictly above fullscreen parent"
    );
    state.dispatch(Action::SetFullscreen {
        id: parent_id,
        fullscreen: false,
    });
    state.dispatch(Action::SetFloatingRect {
        id: parent_id,
        rect: parent_rect,
    });

    // Attempting to focus parent P via Action::FocusWindow redirects to modal M1 and pulses bell.
    assert!(state.last_visual_bell().is_none());
    state.dispatch(Action::FocusWindow { id: parent_id });
    assert_eq!(state.core.focused_window(), Some(modal1_id));
    assert!(state.last_visual_bell().is_some());

    // Clicking on parent P's SSD titlebar redirects focus to M1 instead of dragging/closing P.
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
    let parent_ssd_outcome = crate::ssd_input::route_ssd_button_press(
        &state,
        parent_rect.x + 12.0,
        parent_rect.y + 12.0,
        true,
    );
    assert!(matches!(
        parent_ssd_outcome,
        crate::ssd_input::SsdPointerOutcome::HandledAction {
            window_id,
            action: Some(Action::FocusWindow { id }),
            close_window: false,
            start_move: false,
            ..
        } if window_id == modal1_id && id == modal1_id
    ));

    // Transitive modal chain: P -> M1 -> M2.
    let modal2_surf = compositor.create_surface(&qh, ());
    let modal2_xdg = wm_base.get_xdg_surface(&modal2_surf, &qh, ());
    let modal2_tl = modal2_xdg.get_toplevel(&qh, ());
    modal2_tl.set_parent(Some(&modal1_tl));
    let modal2_dlg = wm_dialog.get_xdg_dialog(&modal2_tl, &qh, ());
    modal2_surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let modal2_id = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != parent_id && id != modal1_id)
        .expect("modal2 window");
    modal2_dlg.set_modal();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

    assert_eq!(state.topmost_modal_descendant(parent_id), Some(modal2_id));
    assert_eq!(state.topmost_modal_descendant(modal1_id), Some(modal2_id));
    state.dispatch(Action::FocusWindow { id: parent_id });
    assert_eq!(state.core.focused_window(), Some(modal2_id));

    // Destroying M2 restores focus to M1; unmodalizing M1 restores focus to P.
    modal2_dlg.destroy();
    modal2_tl.destroy();
    modal2_xdg.destroy();
    modal2_surf.destroy();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert!(!state.modal_windows.contains(&modal2_id));
    assert_eq!(state.core.focused_window(), Some(modal1_id));

    modal1_dlg.unset_modal();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert!(!state.modal_windows.contains(&modal1_id));
    assert!(!state.has_active_modal_child(parent_id));
    assert_eq!(state.core.focused_window(), Some(parent_id));

    // While session-locked, modal_changed(true) must NOT steal keyboard focus.
    state.dispatch(Action::LockSession);
    assert!(state.core.is_locked());
    modal1_dlg.set_modal();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert_eq!(state.core.focused_window(), None);
}

#[test]
fn xdg_dialog_modal_destroy_preserves_fullscreen_parent_with_intervening_window() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-xdg-dialog-fs-destroy-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    let (server_sock, client_sock) = UnixStream::pair().expect("socketpair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert client");

    let conn = wayland_client::Connection::from_socket(client_sock).expect("client connection");
    let mut queue = conn.new_event_queue::<DesktopProtoClient>();
    let qh = queue.handle();
    let wl_display = conn.display();
    let _registry = wl_display.get_registry(&qh, ());
    let mut client = DesktopProtoClient::default();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

    let compositor = client.compositor.clone().expect("wl_compositor");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let wm_dialog = client.wm_dialog.clone().expect("xdg_wm_dialog_v1 bound");

    // Create windows in order [P, U, M] where U is an intervening non-fullscreen window.
    let p_surf = compositor.create_surface(&qh, ());
    let p_xdg = wm_base.get_xdg_surface(&p_surf, &qh, ());
    let p_tl = p_xdg.get_toplevel(&qh, ());
    p_surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let p_id = *state.windows.keys().next().expect("parent window");

    let u_surf = compositor.create_surface(&qh, ());
    let u_xdg = wm_base.get_xdg_surface(&u_surf, &qh, ());
    let u_tl = u_xdg.get_toplevel(&qh, ());
    u_surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let u_id = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != p_id)
        .expect("unrelated window");

    let m_surf = compositor.create_surface(&qh, ());
    let m_xdg = wm_base.get_xdg_surface(&m_surf, &qh, ());
    let m_tl = m_xdg.get_toplevel(&qh, ());
    m_tl.set_parent(Some(&p_tl));
    let m_dlg = wm_dialog.get_xdg_dialog(&m_tl, &qh, ());
    m_surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let m_id = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != p_id && id != u_id)
        .expect("modal window");
    assert_eq!(state.core.window_order(), &[p_id, u_id, m_id]);

    m_dlg.set_modal();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert_eq!(state.core.focused_window(), Some(m_id));

    // Fullscreen parent P -> focus redirects to modal M while P stays fullscreen.
    state.dispatch(Action::SetFullscreen {
        id: p_id,
        fullscreen: true,
    });
    assert_eq!(state.core.focused_window(), Some(m_id));
    assert!(state.core.window(p_id).expect("parent").fullscreen);
    assert!(!state.core.window(u_id).expect("unrelated").fullscreen);

    // Destroying focused modal M must restore focus directly to fullscreen parent P without
    // transiently focusing U and kicking P out of fullscreen.
    m_dlg.destroy();
    m_tl.destroy();
    m_xdg.destroy();
    m_surf.destroy();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

    assert!(!state.modal_windows.contains(&m_id));
    assert_eq!(state.core.focused_window(), Some(p_id));
    assert!(
        state.core.window(p_id).expect("parent").fullscreen,
        "closing modal child M must keep parent P fullscreen even when U follows P in order"
    );
    assert_eq!(state.visual_pose(p_id).expect("parent pose").z_index, 500);
    let _ = (p_tl, p_xdg, p_surf, u_tl, u_xdg, u_surf);
}

#[test]
fn xdg_system_bell_rate_limits_marks_unfocused_urgent_and_respects_lock() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-system-bell-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init state");

    let (srv, cli) = UnixStream::pair().expect("pair");
    let _server_client = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = wayland_client::Connection::from_socket(cli).expect("connect");
    let mut queue = conn.new_event_queue::<DesktopProtoClient>();
    let qh = queue.handle();
    let mut client = DesktopProtoClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

    let compositor = client.compositor.clone().expect("wl_compositor");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let bell = client
        .system_bell
        .clone()
        .expect("xdg_system_bell_v1 bound");

    let surf1 = compositor.create_surface(&qh, ());
    let xdg1 = wm_base.get_xdg_surface(&surf1, &qh, ());
    let _tl1 = xdg1.get_toplevel(&qh, ());
    surf1.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let w1 = *state.windows.keys().next().expect("w1");

    let surf2 = compositor.create_surface(&qh, ());
    let xdg2 = wm_base.get_xdg_surface(&surf2, &qh, ());
    let _tl2 = xdg2.get_toplevel(&qh, ());
    surf2.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let w2 = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != w1)
        .expect("w2");
    assert_eq!(state.core.focused_window(), Some(w2));

    // Unfocused window w1 rings over the real Wayland wire -> marks urgent + visual bell pulse.
    bell.ring(Some(&surf1));
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert!(state.core.window(w1).expect("w1").urgent);
    assert!(!state.core.window(w2).expect("w2").urgent);
    assert_eq!(state.system_bell_count(), 1);
    assert!(state.last_visual_bell().is_some());
    assert_eq!(state.take_pending_bell_event(), Some(Some(w1)));

    // Immediate second ring from same client within BELL_MIN_INTERVAL is rate-limited.
    bell.ring(Some(&surf2));
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert_eq!(state.system_bell_count(), 1);
    assert_eq!(state.take_pending_bell_event(), None);

    // Deterministic timestamp tests for rate-limit expiry, focused window, and lock gating.
    let t0 = state.last_visual_bell().expect("bell timestamp");
    let wl2 = state
        .windows
        .get(&w2)
        .and_then(ManagedWindow::wl_surface)
        .expect("w2 surface");
    // Still inside 150ms window -> rejected.
    assert!(!state.ring_system_bell_at(Some(&wl2), t0 + Duration::from_millis(50)));
    // Past 150ms window -> accepted, but focused visible window w2 is NOT marked urgent.
    let t1 = t0 + BELL_MIN_INTERVAL + Duration::from_millis(10);
    assert!(state.ring_system_bell_at(Some(&wl2), t1));
    assert_eq!(state.system_bell_count(), 2);
    assert!(!state.core.window(w2).expect("w2").urgent);
    assert_eq!(state.take_pending_bell_event(), Some(Some(w2)));

    // Visual bell alpha decays cleanly to 0.0 over VISUAL_BELL_DURATION.
    assert!((state.visual_bell_alpha(t1) - 1.0).abs() < 1e-5);
    assert!(state.visual_bell_alpha(t1 + VISUAL_BELL_DURATION / 2) > 0.4);
    assert_eq!(state.visual_bell_alpha(t1 + VISUAL_BELL_DURATION), 0.0);

    // Session lock suppresses both bell acceptance and visual bell alpha.
    state.dispatch(Action::LockSession);
    let t2 = t1 + BELL_MIN_INTERVAL + Duration::from_millis(10);
    assert!(!state.ring_system_bell_at(None, t2));
    assert_eq!(state.system_bell_count(), 2);
    assert_eq!(state.visual_bell_alpha(t1), 0.0);
}

#[test]
fn xdg_dialog_background_and_inactive_workspace_modal_cannot_steal_focus_and_marks_urgent() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-xdg-dialog-focus-guard-test".to_owned(),
        Size::new(1600, 900),
        false,
        None,
        None,
        None,
    )
    .expect("init state");

    let (srv, cli) = UnixStream::pair().expect("pair");
    let _server_client = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = wayland_client::Connection::from_socket(cli).expect("connect");
    let mut queue = conn.new_event_queue::<DesktopProtoClient>();
    let qh = queue.handle();
    let mut client = DesktopProtoClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

    let compositor = client.compositor.clone().expect("wl_compositor");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let wm_dialog = client.wm_dialog.clone().expect("xdg_wm_dialog_v1");

    // Workspace 1: unfocused parent P1, modal child M1, and focused unrelated window U.
    let p1_surf = compositor.create_surface(&qh, ());
    let p1_xdg = wm_base.get_xdg_surface(&p1_surf, &qh, ());
    let p1_tl = p1_xdg.get_toplevel(&qh, ());
    p1_surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let p1_id = *state.windows.keys().next().expect("p1");

    let m1_surf = compositor.create_surface(&qh, ());
    let m1_xdg = wm_base.get_xdg_surface(&m1_surf, &qh, ());
    let m1_tl = m1_xdg.get_toplevel(&qh, ());
    m1_tl.set_parent(Some(&p1_tl));
    let m1_dlg = wm_dialog.get_xdg_dialog(&m1_tl, &qh, ());
    m1_surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let m1_id = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != p1_id)
        .expect("m1");

    let u_surf = compositor.create_surface(&qh, ());
    let u_xdg = wm_base.get_xdg_surface(&u_surf, &qh, ());
    let _u_tl = u_xdg.get_toplevel(&qh, ());
    u_surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let u_id = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != p1_id && id != m1_id)
        .expect("u");
    assert_eq!(state.core.focused_window(), Some(u_id));

    // Unfocused app's child M1 calls set_modal() while unrelated U is focused:
    // MUST NOT steal focus from U, and MUST mark M1 urgent instead.
    m1_dlg.set_modal();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert_eq!(state.core.focused_window(), Some(u_id));
    assert!(state.core.window(m1_id).expect("m1").urgent);
    assert!(state.modal_windows.contains(&m1_id));

    // Workspace 2: background app P2 + child M2 on inactive workspace 2.
    state.dispatch(Action::SwitchWorkspace(2));
    let p2_surf = compositor.create_surface(&qh, ());
    let p2_xdg = wm_base.get_xdg_surface(&p2_surf, &qh, ());
    let p2_tl = p2_xdg.get_toplevel(&qh, ());
    p2_surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let p2_id = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != p1_id && id != m1_id && id != u_id)
        .expect("p2");

    let m2_surf = compositor.create_surface(&qh, ());
    let m2_xdg = wm_base.get_xdg_surface(&m2_surf, &qh, ());
    let m2_tl = m2_xdg.get_toplevel(&qh, ());
    m2_tl.set_parent(Some(&p2_tl));
    let m2_dlg = wm_dialog.get_xdg_dialog(&m2_tl, &qh, ());
    m2_surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let m2_id = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != p1_id && id != m1_id && id != u_id && id != p2_id)
        .expect("m2");

    // Switch back to workspace 1 with U focused.
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::FocusWindow { id: u_id });
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(state.core.focused_window(), Some(u_id));

    // Background client on inactive workspace 2 calls set_modal():
    // MUST NOT hijack focus or switch workspaces, and MUST mark M2 + workspace 2 urgent.
    m2_dlg.set_modal();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(state.core.focused_window(), Some(u_id));
    assert!(state.core.window(m2_id).expect("m2").urgent);
    assert!(state.core.workspace_has_urgent(2));
}

#[test]
fn xdg_dialog_cyclic_parent_pair_breaks_into_strict_dag_and_stays_closeable() {
    // 1. Direct verification of pure DAG cycle breaking on 2-cycles, 3-cycles, and tails.
    let pair_raw = |id: WindowId| match id {
        WindowId(1) => Some(WindowId(2)),
        WindowId(2) => Some(WindowId(1)),
        _ => None,
    };
    assert_eq!(resolve_acyclic_modal_parent(WindowId(1), pair_raw), None);
    assert_eq!(
        resolve_acyclic_modal_parent(WindowId(2), pair_raw),
        Some(WindowId(1))
    );

    let triple_raw = |id: WindowId| match id {
        WindowId(10) => Some(WindowId(20)),
        WindowId(20) => Some(WindowId(30)),
        WindowId(30) => Some(WindowId(10)),
        WindowId(40) => Some(WindowId(20)),
        _ => None,
    };
    assert_eq!(resolve_acyclic_modal_parent(WindowId(10), triple_raw), None);
    assert_eq!(
        resolve_acyclic_modal_parent(WindowId(20), triple_raw),
        Some(WindowId(30))
    );
    assert_eq!(
        resolve_acyclic_modal_parent(WindowId(30), triple_raw),
        Some(WindowId(10))
    );
    assert_eq!(
        resolve_acyclic_modal_parent(WindowId(40), triple_raw),
        Some(WindowId(20))
    );

    // 2. Live Wayland wire verification: both A and B modal with B parented to A, SSD close
    //    on B, FocusPrev skipping blocked parent A onto unrelated U, and Smithay rejecting
    //    wire-level cyclic `A.set_parent(B)` without deadlock.
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-xdg-dialog-cycle-test".to_owned(),
        Size::new(1600, 900),
        false,
        None,
        None,
        None,
    )
    .expect("init state");

    let (srv, cli) = UnixStream::pair().expect("pair");
    let _server_client = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = wayland_client::Connection::from_socket(cli).expect("connect");
    let mut queue = conn.new_event_queue::<DesktopProtoClient>();
    let qh = queue.handle();
    let mut client = DesktopProtoClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

    let compositor = client.compositor.clone().expect("wl_compositor");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let wm_dialog = client.wm_dialog.clone().expect("xdg_wm_dialog_v1");

    let a_surf = compositor.create_surface(&qh, ());
    let a_xdg = wm_base.get_xdg_surface(&a_surf, &qh, ());
    let a_tl = a_xdg.get_toplevel(&qh, ());
    let a_dlg = wm_dialog.get_xdg_dialog(&a_tl, &qh, ());
    a_surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let a_id = *state.windows.keys().next().expect("a");

    let b_surf = compositor.create_surface(&qh, ());
    let b_xdg = wm_base.get_xdg_surface(&b_surf, &qh, ());
    let b_tl = b_xdg.get_toplevel(&qh, ());
    let b_dlg = wm_dialog.get_xdg_dialog(&b_tl, &qh, ());
    b_surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let b_id = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != a_id)
        .expect("b");
    assert!(a_id < b_id);

    b_tl.set_parent(Some(&a_tl));
    a_dlg.set_modal();
    b_dlg.set_modal();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

    assert_eq!(state.modal_parent_window(a_id), None);
    assert_eq!(state.modal_parent_window(b_id), Some(a_id));
    assert_eq!(state.topmost_modal_descendant(a_id), Some(b_id));
    assert_eq!(state.topmost_modal_descendant(b_id), None);
    assert!(!state.has_active_modal_child(b_id));

    // B is focusable and its SSD close button routes `close_window: true`.
    let b_rect = Rect::new(320.0, 180.0, 520.0, 340.0);
    state.dispatch(Action::SetFloatingRect {
        id: b_id,
        rect: b_rect,
    });
    state.dispatch(Action::FocusWindow { id: b_id });
    assert_eq!(state.core.focused_window(), Some(b_id));
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
    let tokens = state.theme_store.snapshot().tokens.clone();
    let metrics = kylver_ssd::SsdMetrics::from_tokens(&tokens);
    let layout = kylver_ssd::compute_titlebar_layout(
        b_rect.width,
        kylver_ssd::SsdWindowState::Focused,
        &metrics,
    );
    let close_btn = layout.close_button.expect("close button must fit");
    assert_eq!(
        crate::ssd_input::route_ssd_button_press(
            &state,
            b_rect.x + close_btn.x + close_btn.width * 0.5,
            b_rect.y + close_btn.y + close_btn.height * 0.5,
            true,
        ),
        crate::ssd_input::SsdPointerOutcome::HandledAction {
            window_id: b_id,
            zone: kylver_ssd::SsdHitZone::ButtonClose,
            action: None,
            start_move: false,
            start_resize: None,
            close_window: true,
        }
    );

    // Verify FocusPrev cycling from modal leaf B skips blocked parent A and reaches U.
    let u_surf = compositor.create_surface(&qh, ());
    let u_xdg = wm_base.get_xdg_surface(&u_surf, &qh, ());
    let _u_tl = u_xdg.get_toplevel(&qh, ());
    u_surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let u_id = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != a_id && id != b_id)
        .expect("u");
    state.dispatch(Action::FocusWindow { id: b_id });
    assert_eq!(state.core.focused_window(), Some(b_id));
    state.dispatch(Action::FocusPrev);
    assert_eq!(
        state.core.focused_window(),
        Some(u_id),
        "FocusPrev from modal B must skip blocked parent A and reach unrelated window U"
    );

    // Attempting a cyclic `A.set_parent(B)` over the wire is rejected by Smithay with
    // `xdg_toplevel::Error::InvalidParent` (never deadlocking the compositor).
    a_tl.set_parent(Some(&b_tl));
    let _ = conn.flush();
    let _ = display.dispatch_clients(&mut state);
    let _ = display.flush_clients();
    assert_eq!(state.modal_parent_window(a_id), None);
}

#[test]
fn xdg_dialog_unfocused_modal_close_and_unmodal_does_not_steal_focus_from_unrelated_window() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-xdg-dialog-restore-guard-test".to_owned(),
        Size::new(1600, 900),
        false,
        None,
        None,
        None,
    )
    .expect("init state");

    let (srv, cli) = UnixStream::pair().expect("pair");
    let _server_client = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = wayland_client::Connection::from_socket(cli).expect("connect");
    let mut queue = conn.new_event_queue::<DesktopProtoClient>();
    let qh = queue.handle();
    let mut client = DesktopProtoClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

    let compositor = client.compositor.clone().expect("wl_compositor");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let wm_dialog = client.wm_dialog.clone().expect("xdg_wm_dialog_v1");

    // Parent P + modal M + unrelated window W.
    let p_surf = compositor.create_surface(&qh, ());
    let p_xdg = wm_base.get_xdg_surface(&p_surf, &qh, ());
    let p_tl = p_xdg.get_toplevel(&qh, ());
    p_surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let p_id = *state.windows.keys().next().expect("p");

    let m_surf = compositor.create_surface(&qh, ());
    let m_xdg = wm_base.get_xdg_surface(&m_surf, &qh, ());
    let m_tl = m_xdg.get_toplevel(&qh, ());
    m_tl.set_parent(Some(&p_tl));
    let m_dlg = wm_dialog.get_xdg_dialog(&m_tl, &qh, ());
    m_surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let m_id = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != p_id)
        .expect("m");

    m_dlg.set_modal();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert_eq!(state.core.focused_window(), Some(m_id));

    let w_surf = compositor.create_surface(&qh, ());
    let w_xdg = wm_base.get_xdg_surface(&w_surf, &qh, ());
    let _w_tl = w_xdg.get_toplevel(&qh, ());
    w_surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    let w_id = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != p_id && id != m_id)
        .expect("w");
    state.dispatch(Action::FocusWindow { id: w_id });
    assert_eq!(state.core.focused_window(), Some(w_id));

    // 1. Unfocused modal M calls unset_modal() -> W keeps focus, P dim clears.
    m_dlg.unset_modal();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert_eq!(state.core.focused_window(), Some(w_id));
    assert!(!state.has_active_modal_child(p_id));

    // 2. Unfocused modal M re-modalizes (cannot steal focus from W) and then destroys itself ->
    //    W STILL keeps focus!
    m_dlg.set_modal();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert_eq!(state.core.focused_window(), Some(w_id));
    assert!(state.has_active_modal_child(p_id));

    m_dlg.destroy();
    m_tl.destroy();
    m_xdg.destroy();
    m_surf.destroy();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert_eq!(state.core.focused_window(), Some(w_id));
    assert!(!state.has_active_modal_child(p_id));
}
