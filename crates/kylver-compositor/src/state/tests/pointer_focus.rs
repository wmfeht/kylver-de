use super::*;

#[test]
fn pointer_motion_hover_focus_respects_policy_hover_focusable_and_workspace_slide() {
    use std::os::unix::net::UnixStream;
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{wl_compositor, wl_registry, wl_surface},
    };
    use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

    #[derive(Default)]
    struct HoverTestClient {
        compositor: Option<wl_compositor::WlCompositor>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for HoverTestClient {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            (): &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                    }
                    "xdg_wm_base" => {
                        state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<wl_compositor::WlCompositor, ()> for HoverTestClient {
        fn event(
            _: &mut Self,
            _: &wl_compositor::WlCompositor,
            _: wl_compositor::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_surface::WlSurface, ()> for HoverTestClient {
        fn event(
            _: &mut Self,
            _: &wl_surface::WlSurface,
            _: wl_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for HoverTestClient {
        fn event(
            _: &mut Self,
            wm_base: &xdg_wm_base::XdgWmBase,
            event: xdg_wm_base::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm_base.pong(serial);
            }
        }
    }
    impl Dispatch<xdg_surface::XdgSurface, ()> for HoverTestClient {
        fn event(
            _: &mut Self,
            xdg_surf: &xdg_surface::XdgSurface,
            event: xdg_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                xdg_surf.ack_configure(serial);
            }
        }
    }
    impl Dispatch<xdg_toplevel::XdgToplevel, ()> for HoverTestClient {
        fn event(
            _: &mut Self,
            _: &xdg_toplevel::XdgToplevel,
            _: xdg_toplevel::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let layouts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-hover-focus-unit-test".to_owned(),
        Size::new(1280, 720),
        false,
        Some(&layouts_dir),
        None,
        Some("kylver.master"),
        ThemeStore::load_from_paths(None, None),
    )
    .expect("init KylverState");

    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert client");

    let conn = Connection::from_socket(client_sock).expect("connect client");
    let mut queue = conn.new_event_queue::<HoverTestClient>();
    let qh = queue.handle();
    let mut client = HoverTestClient::default();
    let _registry = conn.display().get_registry(&qh, ());

    let pump = |display: &mut Display<KylverState>,
                state: &mut KylverState,
                conn: &Connection,
                queue: &mut wayland_client::EventQueue<HoverTestClient>,
                client: &mut HoverTestClient| {
        for _ in 0..4 {
            let _ = conn.flush();
            display.dispatch_clients(state).expect("dispatch server");
            display.flush_clients().expect("flush server");
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(client).expect("dispatch client");
        }
    };

    pump(&mut display, &mut state, &conn, &mut queue, &mut client);
    let compositor = client.compositor.clone().expect("wl_compositor");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");

    let s1 = compositor.create_surface(&qh, ());
    let x1 = wm_base.get_xdg_surface(&s1, &qh, ());
    let _t1 = x1.get_toplevel(&qh, ());
    s1.commit();
    pump(&mut display, &mut state, &conn, &mut queue, &mut client);

    let s2 = compositor.create_surface(&qh, ());
    let x2 = wm_base.get_xdg_surface(&s2, &qh, ());
    let _t2 = x2.get_toplevel(&qh, ());
    s2.commit();
    pump(&mut display, &mut state, &conn, &mut queue, &mut client);

    let mut ids: Vec<WindowId> = state.windows.keys().copied().collect();
    ids.sort();
    assert_eq!(ids.len(), 2);
    let (w1, w2) = (ids[0], ids[1]);

    for _ in 0..100 {
        let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
    }
    assert_eq!(state.core.focused_window(), Some(w2));
    assert_eq!(state.active_focus_policy(), FocusPolicy::Hover);

    let r1 = state.visual_pose(w1).expect("w1 pose").rect;
    let r2 = state.visual_pose(w2).expect("w2 pose").rect;
    let p1: Point<f64, Logical> = (
        f64::from(r1.x + r1.width * 0.5),
        f64::from(r1.y + r1.height * 0.5),
    )
        .into();
    let p2: Point<f64, Logical> = (
        f64::from(r2.x + r2.width * 0.5),
        f64::from(r2.y + r2.height * 0.5),
    )
        .into();

    // 1. Absolute pointer motion into w1 hover-focuses w1.
    state.apply_pointer_motion(p1, 10);
    assert_eq!(state.core.focused_window(), Some(w1));

    // 2. Relative pointer motion into w2 hover-focuses w2.
    let delta = p2 - state.pointer_location;
    assert!(state.apply_relative_pointer_motion(delta, delta, 20, 20_000));
    assert_eq!(state.core.focused_window(), Some(w2));

    // 3. `kylver.floating` emits `hover_focusable = false` for both regular and pinned
    //    floating windows and lets a focused regular window rise above a pinned floating one.
    let _ = state.set_layout("floating").expect("switch to floating");
    assert_eq!(state.active_focus_policy(), FocusPolicy::Click);
    state.dispatch(Action::ToggleFloating { id: w2 });
    for _ in 0..100 {
        let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
    }
    assert!(
        !state
            .core
            .window(w1)
            .expect("w1")
            .desired_pose
            .hover_focusable
            && !state
                .core
                .window(w2)
                .expect("w2")
                .desired_pose
                .hover_focusable,
        "kylver.floating must emit hover_focusable = false for all windows including pinned floating"
    );
    let f_r1 = state.visual_pose(w1).expect("w1 floating pose").rect;
    state.apply_pointer_motion(
        (
            f64::from(f_r1.x + f_r1.width * 0.5),
            f64::from(f_r1.y + f_r1.height * 0.5),
        )
            .into(),
        30,
    );
    assert_eq!(
        state.core.focused_window(),
        Some(w2),
        "floating layout must not hover-focus another window"
    );
    // Focusing regular w1 raises it above pinned floating w2, and hovering w2 must not steal
    // focus back.
    state.dispatch(Action::FocusWindow { id: w1 });
    for _ in 0..100 {
        let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
    }
    assert!(
        state.core.window(w1).expect("w1").desired_pose.z_index
            > state.core.window(w2).expect("w2").desired_pose.z_index,
        "pinned floating w2 must not override z-index in floating mode"
    );
    let f_r2 = state.visual_pose(w2).expect("w2 floating pose").rect;
    state.apply_pointer_motion(
        (
            f64::from(f_r2.x + f_r2.width * 0.5),
            f64::from(f_r2.y + f_r2.height * 0.5),
        )
            .into(),
        35,
    );
    assert_eq!(
        state.core.focused_window(),
        Some(w1),
        "hovering a pinned floating window in floating mode must not steal focus"
    );
    // Restore w2 to non-floating before proceeding to scroll test below.
    state.dispatch(Action::ToggleFloating { id: w2 });

    // 4. `hover_focusable = false` on a peeking edge column in `kylver.scroll` must block
    //    hover focus even though `surface_under_pointer_with_window` hits the surface.
    let _ = state.set_layout("scroll").expect("switch to scroll");
    assert_eq!(state.active_focus_policy(), FocusPolicy::Hover);
    state.dispatch(Action::FocusWindow { id: w2 });
    state.dispatch(Action::LayoutCommand {
        command: "switch_preset_column_width".to_owned(),
        args: std::collections::BTreeMap::new(),
    });
    for _ in 0..120 {
        let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
    }
    let w1_scroll = state.core.window(w1).expect("w1 scroll");
    assert!(
        !w1_scroll.desired_pose.hover_focusable,
        "widened column 2 must leave peeking column 1 with hover_focusable = false"
    );
    let w1_vis = state.visual_pose(w1).expect("w1 scroll vis").rect;
    let peek_x = f64::from(((w1_vis.x + w1_vis.width) * 0.5).clamp(8.0, 40.0));
    let peek_y = f64::from(w1_vis.y + w1_vis.height * 0.5);
    state.apply_pointer_motion((peek_x, peek_y).into(), 40);
    assert_eq!(
        state
            .surface_under_pointer_with_window()
            .and_then(|(_, _, id)| id),
        Some(w1),
        "pointer must hit peeking w1 surface"
    );
    assert_eq!(
        state.core.focused_window(),
        Some(w2),
        "hover_focusable = false must prevent hover-focusing peeking column w1"
    );

    // 5. Mid-workspace-slide hit-testing must never phantom-hit an incoming WS 2 window over
    //    the outgoing WS 1 region.
    let _ = state.set_layout("master").expect("switch back to master");
    state.dispatch(Action::SwitchWorkspace(2));
    let s3 = compositor.create_surface(&qh, ());
    let x3 = wm_base.get_xdg_surface(&s3, &qh, ());
    let _t3 = x3.get_toplevel(&qh, ());
    s3.commit();
    pump(&mut display, &mut state, &conn, &mut queue, &mut client);
    let w3 = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != w1 && id != w2)
        .expect("w3 on WS 2");
    for _ in 0..100 {
        let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
    }
    state.dispatch(Action::SwitchWorkspace(1));
    for _ in 0..100 {
        let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
    }

    // Start slide WS 1 -> WS 2 and step briefly so incoming w3 is still near the bottom.
    state.dispatch(Action::SwitchWorkspace(2));
    assert!(state.reconciler.is_workspace_sliding());
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.02, true);
    let w3_desired = state.core.window(w3).expect("w3").desired_pose.rect;
    let w3_visual = state.visual_pose(w3).expect("w3 visual").rect;
    assert!(w3_visual.y > w3_desired.y + 100.0);

    let probe_x = f64::from(w3_desired.x + w3_desired.width * 0.5);
    let outgoing_y = f64::from(w3_desired.y + 20.0);
    state.apply_pointer_motion((probe_x, outgoing_y).into(), 50);
    assert_eq!(
        state
            .surface_under_pointer_with_window()
            .and_then(|(_, _, id)| id),
        None,
        "surface_under_pointer_with_window must not phantom-hit incoming w3 over outgoing WS 1 region mid-slide"
    );

    let incoming_y = f64::from((w3_visual.y + 20.0).min(700.0));
    state.apply_pointer_motion((probe_x, incoming_y).into(), 60);
    assert_eq!(
        state
            .surface_under_pointer_with_window()
            .and_then(|(_, _, id)| id),
        Some(w3),
        "pointer inside incoming w3 live visual bounds must hit w3"
    );
}

#[test]
fn continuous_pointer_focus_sync_resets_cursor_respects_guards_and_avoids_hover_steal() {
    use std::os::unix::net::UnixStream;
    use wayland_client::{
        Connection, Dispatch, Proxy, QueueHandle,
        protocol::{wl_compositor, wl_pointer, wl_registry, wl_seat, wl_surface},
    };
    use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

    #[derive(Default)]
    struct SyncTestClient {
        compositor: Option<wl_compositor::WlCompositor>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        seat: Option<wl_seat::WlSeat>,
        pointer: Option<wl_pointer::WlPointer>,
        entered_surface: Option<wayland_client::backend::ObjectId>,
        enters: usize,
        leaves: usize,
        motions: usize,
        last_local: Option<(f64, f64)>,
    }
    impl Dispatch<wl_registry::WlRegistry, ()> for SyncTestClient {
        fn event(
            state: &mut Self,
            reg: &wl_registry::WlRegistry,
            ev: wl_registry::Event,
            (): &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = ev
            {
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                    }
                    "xdg_wm_base" => {
                        state.wm_base = Some(reg.bind(name, version.min(5), qh, ()));
                    }
                    "wl_seat" => {
                        state.seat = Some(reg.bind(name, version.min(7), qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<xdg_surface::XdgSurface, ()> for SyncTestClient {
        fn event(
            _: &mut Self,
            surf: &xdg_surface::XdgSurface,
            ev: xdg_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = ev {
                surf.ack_configure(serial);
            }
        }
    }
    impl Dispatch<wl_pointer::WlPointer, ()> for SyncTestClient {
        fn event(
            state: &mut Self,
            _: &wl_pointer::WlPointer,
            ev: wl_pointer::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match ev {
                wl_pointer::Event::Enter {
                    surface,
                    surface_x,
                    surface_y,
                    ..
                } => {
                    state.entered_surface = Some(surface.id());
                    state.enters += 1;
                    state.last_local = Some((surface_x, surface_y));
                }
                wl_pointer::Event::Leave { .. } => {
                    state.entered_surface = None;
                    state.leaves += 1;
                }
                wl_pointer::Event::Motion {
                    surface_x,
                    surface_y,
                    ..
                } => {
                    state.motions += 1;
                    state.last_local = Some((surface_x, surface_y));
                }
                _ => {}
            }
        }
    }
    wayland_client::delegate_noop!(SyncTestClient: ignore wl_compositor::WlCompositor);
    wayland_client::delegate_noop!(SyncTestClient: ignore wl_surface::WlSurface);
    wayland_client::delegate_noop!(SyncTestClient: ignore xdg_wm_base::XdgWmBase);
    wayland_client::delegate_noop!(SyncTestClient: ignore xdg_toplevel::XdgToplevel);
    wayland_client::delegate_noop!(SyncTestClient: ignore wl_seat::WlSeat);

    let pump = |display: &mut Display<KylverState>,
                state: &mut KylverState,
                conn: &Connection,
                eq: &mut wayland_client::EventQueue<SyncTestClient>,
                cli: &mut SyncTestClient| {
        for _ in 0..8 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = eq.dispatch_pending(cli);
        }
    };

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let theme_path = tmp.path().join("theme.toml");
    std::fs::write(&theme_path, "[motion]\nanimations_enabled = false\n")
        .expect("write reduced-motion theme.toml");
    let theme_store = ThemeStore::load_from_paths(None, Some(theme_path));

    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-pointer-sync-unit-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
        theme_store,
    )
    .expect("init KylverState");

    let (s_sock, c_sock) = UnixStream::pair().expect("unix pair");
    let _ = s_sock.set_nonblocking(true);
    let _ = c_sock.set_nonblocking(true);
    display
        .handle()
        .insert_client(s_sock, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(c_sock).expect("client connection");
    let mut eq = conn.new_event_queue::<SyncTestClient>();
    let qh = eq.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut cli = SyncTestClient::default();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    let comp = cli.compositor.as_ref().expect("wl_compositor").clone();
    let wm = cli.wm_base.as_ref().expect("xdg_wm_base").clone();
    let seat = cli.seat.as_ref().expect("wl_seat").clone();
    cli.pointer = Some(seat.get_pointer(&qh, ()));

    let surf_a = comp.create_surface(&qh, ());
    let xdg_a = wm.get_xdg_surface(&surf_a, &qh, ());
    let _top_a = xdg_a.get_toplevel(&qh, ());
    surf_a.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    let win_a = *state.core.window_order().first().expect("win_a registered");
    let a_rect = state.core.window(win_a).expect("win_a").desired_pose.rect;
    let cx = f64::from(a_rect.x + a_rect.width * 0.5);
    let cy = f64::from(a_rect.y + a_rect.height * 0.5);

    state.apply_pointer_motion((cx, cy).into(), 1);
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert_eq!(cli.entered_surface, Some(surf_a.id()));

    // 1. Repeated idle sync_pointer_focus_if_changed emits ZERO redundant wl_pointer.motion.
    let motions_before_idle = cli.motions;
    state.sync_pointer_focus_if_changed(2);
    state.sync_pointer_focus_if_changed(3);
    let _ = state.tick_animations();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert_eq!(
        cli.motions, motions_before_idle,
        "unchanged surface and surface-local coords must not emit redundant wl_pointer.motion"
    );

    // 2. Switching to empty workspace 2 leaves surf_a AND resets custom CursorImageStatus.
    state.cursor_status = CursorImageStatus::Named(smithay::input::pointer::CursorIcon::Text);
    state.dispatch(Action::SwitchWorkspace(2));
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert_eq!(state.pointer.current_focus(), None);
    assert_eq!(cli.entered_surface, None);
    assert_eq!(
        state.cursor_status,
        CursorImageStatus::default_named(),
        "leaving a client surface on workspace switch must reset CursorImageStatus to default"
    );

    // 3. Switching back to workspace 1 re-enters surf_a without motion; opening overview leaves
    //    surf_a and resets a Hidden cursor back to default; closing overview re-enters surf_a.
    state.dispatch(Action::SwitchWorkspace(1));
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert_eq!(cli.entered_surface, Some(surf_a.id()));

    state.cursor_status = CursorImageStatus::Hidden;
    state.dispatch(Action::OpenOverview);
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert_eq!(state.pointer.current_focus(), None);
    assert_eq!(cli.entered_surface, None);
    assert_eq!(
        state.cursor_status,
        CursorImageStatus::default_named(),
        "opening overview must clear client pointer focus and reset hidden cursor"
    );

    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert_eq!(cli.entered_surface, Some(surf_a.id()));

    // 4. Moving a floating window under a still cursor updates surface-local coordinates.
    state.dispatch(Action::ToggleFloating { id: win_a });
    state.dispatch(Action::SetFloatingRect {
        id: win_a,
        rect: Rect::new(cx as f32 - 200.0, cy as f32 - 150.0, 400.0, 300.0),
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    let local_before_move = cli.last_local.expect("local coords before move");
    let motions_before_move = cli.motions;
    state.dispatch(Action::SetFloatingRect {
        id: win_a,
        rect: Rect::new(cx as f32 - 100.0, cy as f32 - 150.0, 400.0, 300.0),
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(
        cli.motions > motions_before_move,
        "moving a window under a still cursor must emit wl_pointer.motion"
    );
    let local_after_move = cli.last_local.expect("local coords after move");
    assert!(
        (local_after_move.0 - local_before_move.0).abs() > 50.0,
        "surface-local x must shift when window moves under still cursor: {local_before_move:?} -> {local_after_move:?}"
    );

    // 5. Guards: dnd_active and compositor active_grab suppress sync_pointer_focus_if_changed.
    state.dnd_active = true;
    let motions_before_guard = cli.motions;
    state.dispatch(Action::SwitchWorkspace(2));
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert_eq!(
        cli.entered_surface,
        Some(surf_a.id()),
        "sync_pointer_focus_if_changed must no-op while dnd_active is true"
    );
    assert_eq!(cli.motions, motions_before_guard);
    state.dnd_active = false;
    state.sync_pointer_focus_if_changed(10);
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert_eq!(cli.entered_surface, None);

    // Restore workspace 1 and verify no focus-follows-mouse stealing when a new window
    // moves under a still cursor while another window owns keyboard focus.
    state.dispatch(Action::SwitchWorkspace(1));
    let surf_b = comp.create_surface(&qh, ());
    let xdg_b = wm.get_xdg_surface(&surf_b, &qh, ());
    let _top_b = xdg_b.get_toplevel(&qh, ());
    surf_b.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    let win_b = *state
        .core
        .window_order()
        .iter()
        .find(|&&id| id != win_a)
        .expect("win_b registered");
    assert_eq!(state.core.focused_window(), Some(win_b));
    // Move win_a directly under the still cursor while win_b remains keyboard-focused.
    state.dispatch(Action::SetFloatingRect {
        id: win_a,
        rect: Rect::new(cx as f32 - 100.0, cy as f32 - 100.0, 200.0, 200.0),
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert_eq!(
        state.core.focused_window(),
        Some(win_b),
        "sync_pointer_focus_if_changed must NOT steal keyboard focus via focus-follows-mouse"
    );
}

#[test]
fn button_release_syncs_pointer_focus_only_when_last_button_releases() {
    use std::os::unix::net::UnixStream;
    use wayland_client::{
        Connection, Dispatch as ClientDispatch, Proxy, QueueHandle,
        protocol::{wl_compositor, wl_pointer, wl_registry, wl_seat, wl_surface},
    };
    use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

    const BTN_LEFT: u32 = 0x110;
    const BTN_RIGHT: u32 = 0x111;

    #[derive(Default)]
    struct ReleaseFocusClient {
        compositor: Option<wl_compositor::WlCompositor>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        seat: Option<wl_seat::WlSeat>,
        pointer: Option<wl_pointer::WlPointer>,
        entered_surface: Option<wayland_client::backend::ObjectId>,
        leaves: usize,
        enters: usize,
    }
    impl ClientDispatch<wl_registry::WlRegistry, ()> for ReleaseFocusClient {
        fn event(
            state: &mut Self,
            reg: &wl_registry::WlRegistry,
            ev: wl_registry::Event,
            (): &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = ev
            {
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor = Some(reg.bind(name, version.min(5), qh, ()));
                    }
                    "xdg_wm_base" => {
                        state.wm_base = Some(reg.bind(name, version.min(5), qh, ()));
                    }
                    "wl_seat" => {
                        state.seat = Some(reg.bind(name, version.min(7), qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }
    impl ClientDispatch<wl_compositor::WlCompositor, ()> for ReleaseFocusClient {
        fn event(
            _: &mut Self,
            _: &wl_compositor::WlCompositor,
            _: wl_compositor::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl ClientDispatch<wl_surface::WlSurface, ()> for ReleaseFocusClient {
        fn event(
            _: &mut Self,
            _: &wl_surface::WlSurface,
            _: wl_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl ClientDispatch<xdg_wm_base::XdgWmBase, ()> for ReleaseFocusClient {
        fn event(
            _: &mut Self,
            wm: &xdg_wm_base::XdgWmBase,
            ev: xdg_wm_base::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = ev {
                wm.pong(serial);
            }
        }
    }
    impl ClientDispatch<xdg_surface::XdgSurface, ()> for ReleaseFocusClient {
        fn event(
            _: &mut Self,
            s: &xdg_surface::XdgSurface,
            ev: xdg_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = ev {
                s.ack_configure(serial);
            }
        }
    }
    impl ClientDispatch<xdg_toplevel::XdgToplevel, ()> for ReleaseFocusClient {
        fn event(
            _: &mut Self,
            _: &xdg_toplevel::XdgToplevel,
            _: xdg_toplevel::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl ClientDispatch<wl_seat::WlSeat, ()> for ReleaseFocusClient {
        fn event(
            _: &mut Self,
            _: &wl_seat::WlSeat,
            _: wl_seat::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl ClientDispatch<wl_pointer::WlPointer, ()> for ReleaseFocusClient {
        fn event(
            state: &mut Self,
            _: &wl_pointer::WlPointer,
            ev: wl_pointer::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match ev {
                wl_pointer::Event::Enter { surface, .. } => {
                    state.entered_surface = Some(surface.id());
                    state.enters += 1;
                }
                wl_pointer::Event::Leave { .. } => {
                    state.entered_surface = None;
                    state.leaves += 1;
                }
                _ => {}
            }
        }
    }

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let theme_path = tmp.path().join("theme.toml");
    std::fs::write(&theme_path, "[motion]\nanimations_enabled = false\n")
        .expect("write reduced-motion theme.toml");
    let theme_store = ThemeStore::load_from_paths(None, Some(theme_path));

    let mut display: smithay::reexports::wayland_server::Display<KylverState> =
        smithay::reexports::wayland_server::Display::new().expect("display");
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-btn-release-focus-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
        theme_store,
    )
    .expect("state");
    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert client");

    let conn = Connection::from_socket(client_sock).expect("conn");
    let mut eq = conn.new_event_queue::<ReleaseFocusClient>();
    let qh = eq.handle();
    let mut cli = ReleaseFocusClient::default();
    let _reg = conn.display().get_registry(&qh, ());

    let pump = |display: &mut smithay::reexports::wayland_server::Display<KylverState>,
                state: &mut KylverState,
                conn: &Connection,
                eq: &mut wayland_client::EventQueue<ReleaseFocusClient>,
                cli: &mut ReleaseFocusClient| {
        for _ in 0..8 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = eq.dispatch_pending(cli);
        }
    };

    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    let comp = cli.compositor.as_ref().expect("wl_compositor").clone();
    let wm = cli.wm_base.as_ref().expect("xdg_wm_base").clone();
    let seat = cli.seat.as_ref().expect("wl_seat").clone();
    cli.pointer = Some(seat.get_pointer(&qh, ()));

    let surf_a = comp.create_surface(&qh, ());
    let xdg_a = wm.get_xdg_surface(&surf_a, &qh, ());
    let _top_a = xdg_a.get_toplevel(&qh, ());
    surf_a.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    let surf_b = comp.create_surface(&qh, ());
    let xdg_b = wm.get_xdg_surface(&surf_b, &qh, ());
    let _top_b = xdg_b.get_toplevel(&qh, ());
    surf_b.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    let order = state.core.window_order().to_vec();
    assert_eq!(order.len(), 2);
    let (win_a, win_b) = (order[0], order[1]);
    // Place A and B as non-overlapping floating rects with empty desktop space at (1100, 600).
    state.dispatch(Action::ToggleFloating { id: win_a });
    state.dispatch(Action::SetFloatingRect {
        id: win_a,
        rect: Rect::new(50.0, 50.0, 300.0, 300.0),
    });
    state.dispatch(Action::ToggleFloating { id: win_b });
    state.dispatch(Action::SetFloatingRect {
        id: win_b,
        rect: Rect::new(450.0, 50.0, 300.0, 300.0),
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    // Move onto A, press Left + Right, drag onto B.
    state.apply_pointer_motion((150.0, 150.0).into(), 10);
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert_eq!(cli.entered_surface, Some(surf_a.id()));

    state.apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 20);
    state.apply_pointer_button(BTN_RIGHT, ButtonState::Pressed, 25);
    state.apply_pointer_motion((550.0, 150.0).into(), 30);
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert_eq!(
        cli.entered_surface,
        Some(surf_a.id()),
        "implicit ClickGrab must keep focus on A while dragging onto B"
    );

    // Releasing Right while Left is still held must keep ClickGrab and focus on A.
    state.apply_pointer_button(BTN_RIGHT, ButtonState::Released, 35);
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(state.pointer.is_grabbed());
    assert_eq!(
        cli.entered_surface,
        Some(surf_a.id()),
        "releasing secondary button while primary button is held must not switch focus"
    );

    // Releasing Left (last held button) must immediately move focus to B without motion.
    state.apply_pointer_button(BTN_LEFT, ButtonState::Released, 40);
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(!state.pointer.is_grabbed());
    assert_eq!(
        cli.entered_surface,
        Some(surf_b.id()),
        "releasing last held button over B must immediately transfer pointer focus to B"
    );

    // Press over B with custom cursor, drag onto empty desktop, release -> leave B & reset cursor.
    state.cursor_status = CursorImageStatus::Named(smithay::input::pointer::CursorIcon::Text);
    state.apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 50);
    state.apply_pointer_motion((1100.0, 600.0).into(), 60);
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert_eq!(cli.entered_surface, Some(surf_b.id()));

    state.apply_pointer_button(BTN_LEFT, ButtonState::Released, 70);
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert_eq!(
        cli.entered_surface, None,
        "releasing button over empty desktop must immediately leave B"
    );
    assert_eq!(
        state.cursor_status,
        CursorImageStatus::default_named(),
        "releasing button over empty desktop must reset custom cursor status to default"
    );
}
