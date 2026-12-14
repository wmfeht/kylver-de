use super::*;

#[test]
fn active_pointer_lock_blocks_ssd_stealing_refresh_focus_and_clamps_out_of_bounds_hint() {
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;

    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{wl_compositor, wl_pointer, wl_registry, wl_seat, wl_surface},
    };
    use wayland_protocols::{
        wp::pointer_constraints::zv1::client::{zwp_locked_pointer_v1, zwp_pointer_constraints_v1},
        xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
    };

    #[derive(Default)]
    struct LockTestClient {
        compositor: Option<wl_compositor::WlCompositor>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        seat: Option<wl_seat::WlSeat>,
        constraints: Option<zwp_pointer_constraints_v1::ZwpPointerConstraintsV1>,
        pointer: Option<wl_pointer::WlPointer>,
        locked: bool,
        unlocks: usize,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for LockTestClient {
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
                    "zwp_pointer_constraints_v1" => {
                        state.constraints = Some(reg.bind(name, version.min(1), qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<xdg_surface::XdgSurface, ()> for LockTestClient {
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
    impl Dispatch<zwp_locked_pointer_v1::ZwpLockedPointerV1, ()> for LockTestClient {
        fn event(
            state: &mut Self,
            _: &zwp_locked_pointer_v1::ZwpLockedPointerV1,
            ev: zwp_locked_pointer_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match ev {
                zwp_locked_pointer_v1::Event::Locked => state.locked = true,
                zwp_locked_pointer_v1::Event::Unlocked => {
                    state.locked = false;
                    state.unlocks += 1;
                }
                _ => {}
            }
        }
    }
    wayland_client::delegate_noop!(LockTestClient: ignore wl_compositor::WlCompositor);
    wayland_client::delegate_noop!(LockTestClient: ignore wl_surface::WlSurface);
    wayland_client::delegate_noop!(LockTestClient: ignore xdg_wm_base::XdgWmBase);
    wayland_client::delegate_noop!(LockTestClient: ignore xdg_toplevel::XdgToplevel);
    wayland_client::delegate_noop!(LockTestClient: ignore wl_seat::WlSeat);
    wayland_client::delegate_noop!(LockTestClient: ignore wl_pointer::WlPointer);
    wayland_client::delegate_noop!(
        LockTestClient: ignore zwp_pointer_constraints_v1::ZwpPointerConstraintsV1
    );

    let pump = |display: &mut Display<KylverState>,
                state: &mut KylverState,
                conn: &Connection,
                eq: &mut wayland_client::EventQueue<LockTestClient>,
                cli: &mut LockTestClient| {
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

    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-pointer-lock-ssd-unit-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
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
    let mut eq = conn.new_event_queue::<LockTestClient>();
    let qh = eq.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut cli = LockTestClient::default();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    cli.pointer = Some(cli.seat.as_ref().expect("wl_seat").get_pointer(&qh, ()));
    let surf_a = cli
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&qh, ());
    let xdg_a = cli
        .wm_base
        .as_ref()
        .expect("xdg_wm_base")
        .get_xdg_surface(&surf_a, &qh, ());
    let _top_a = xdg_a.get_toplevel(&qh, ());
    surf_a.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    surf_a.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    let win_a = *state.core.window_order().first().expect("window A mapped");
    // Add floating window B overlapping A with a standard floating SSD titlebar.
    let win_b = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: win_b });
    state.dispatch(Action::SetFloatingRect {
        id: win_b,
        rect: kylver_core::Rect::new(400.0, 150.0, 400.0, 300.0),
    });
    state.dispatch(Action::FocusWindow { id: win_a });
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }

    // Move pointer into uncovered A and lock pointer on A.
    state.apply_pointer_motion((50.0, 50.0).into(), 10);
    let locked_ptr = cli
        .constraints
        .as_ref()
        .expect("pointer constraints")
        .lock_pointer(
            &surf_a,
            cli.pointer.as_ref().expect("wl_pointer"),
            None,
            zwp_pointer_constraints_v1::Lifetime::Persistent,
            &qh,
            (),
        );
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(cli.locked && state.is_pointer_locked());

    // Hint directly onto floating B's SSD titlebar region (y = 150 + 14 = 164).
    let a_bounds = state.visual_pose(win_a).expect("pose A").rect;
    let titlebar_x = 600.0_f64;
    let titlebar_y = 164.0_f64;
    locked_ptr.set_cursor_position_hint(
        titlebar_x - f64::from(a_bounds.x),
        titlebar_y - f64::from(a_bounds.y),
    );
    surf_a.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    // SSD hit-testing, routing, and hover fast-path updates must all yield None / Miss while
    // pointer lock is active (both over B's titlebar and inside A's client area).
    let mut ssd_hover = crate::ssd_input::SsdHoverState::new();
    assert_eq!(
        crate::ssd_input::hit_test_windows_ssd(&state, titlebar_x as f32, titlebar_y as f32),
        None,
        "SSD hit-test must return None while a pointer lock is active"
    );
    assert_eq!(
        crate::ssd_input::route_ssd_button_press(
            &state,
            titlebar_x as f32,
            titlebar_y as f32,
            true
        ),
        crate::ssd_input::SsdPointerOutcome::Miss,
        "SSD button routing must NOT steal clicks while a pointer lock is active"
    );
    // Pre-seed hover state on A's client area so `update_from_pointer` enters the fast path;
    // while locked, it must clear back to `(None, None)` instead of returning `ClientArea`.
    ssd_hover.update(Some((win_a, kylver_ssd::SsdHitZone::ClientArea)));
    assert!(
        ssd_hover.update_from_pointer(&state, 50.0, 50.0),
        "SsdHoverState::update_from_pointer must clear pre-existing client-area hover while locked"
    );
    assert_eq!(
        ssd_hover.hovered(),
        (None, None),
        "SsdHoverState must remain cleared on fast-path coordinates while pointer lock is active"
    );
    assert!(
        !ssd_hover.update_from_pointer(&state, titlebar_x as f32, titlebar_y as f32),
        "SsdHoverState must stay cleared over B's titlebar while locked"
    );
    assert_eq!(ssd_hover.hovered(), (None, None));

    // Unrelated `refresh_pointer_focus` must NOT break the lock or change focus to B.
    state.refresh_pointer_focus(20);
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(
        state.is_pointer_locked() && cli.locked && cli.unlocks == 0,
        "refresh_pointer_focus must preserve active pointer lock"
    );

    // Out-of-bounds cursor_position_hint must be clamped within A's surface bounds.
    locked_ptr.set_cursor_position_hint(99_999.0, -500.0);
    surf_a.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(
        state.pointer_location.x <= f64::from(a_bounds.x + a_bounds.width)
            && state.pointer_location.y >= f64::from(a_bounds.y),
        "out-of-bounds cursor_position_hint must clamp to locking surface bounds: {:?} vs {:?}",
        state.pointer_location,
        a_bounds
    );

    // After destroying the lock, SSD hit-testing and hover on B's titlebar work normally again.
    locked_ptr.destroy();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(!state.has_active_pointer_constraint());
    assert!(
        ssd_hover.update_from_pointer(&state, titlebar_x as f32, titlebar_y as f32),
        "SsdHoverState must resume tracking B's titlebar once unlocked"
    );
    assert_eq!(ssd_hover.window_id(), Some(win_b));
    assert!(
        matches!(
            crate::ssd_input::route_ssd_button_press(
                &state,
                titlebar_x as f32,
                titlebar_y as f32,
                true
            ),
            crate::ssd_input::SsdPointerOutcome::HandledAction { window_id, .. }
                if window_id == win_b
        ),
        "SSD titlebar click on floating B must work normally once pointer lock is released"
    );
}

#[test]
fn xwayland_native_pointer_constraint_region_and_cursor_position_hint_scale_by_output() {
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;

    use kylver_protocol::ipc::OutputSummary;
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{wl_compositor, wl_pointer, wl_region, wl_registry, wl_seat, wl_surface},
    };
    use wayland_protocols::{
        wp::pointer_constraints::zv1::client::{zwp_locked_pointer_v1, zwp_pointer_constraints_v1},
        xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
    };

    #[derive(Default)]
    struct XwLockClient {
        compositor: Option<wl_compositor::WlCompositor>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        seat: Option<wl_seat::WlSeat>,
        constraints: Option<zwp_pointer_constraints_v1::ZwpPointerConstraintsV1>,
        pointer: Option<wl_pointer::WlPointer>,
        locked: bool,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for XwLockClient {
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
                    "zwp_pointer_constraints_v1" => {
                        state.constraints = Some(reg.bind(name, version.min(1), qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<xdg_surface::XdgSurface, ()> for XwLockClient {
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
    impl Dispatch<zwp_locked_pointer_v1::ZwpLockedPointerV1, ()> for XwLockClient {
        fn event(
            state: &mut Self,
            _: &zwp_locked_pointer_v1::ZwpLockedPointerV1,
            ev: zwp_locked_pointer_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match ev {
                zwp_locked_pointer_v1::Event::Locked => state.locked = true,
                zwp_locked_pointer_v1::Event::Unlocked => state.locked = false,
                _ => {}
            }
        }
    }
    wayland_client::delegate_noop!(XwLockClient: ignore wl_compositor::WlCompositor);
    wayland_client::delegate_noop!(XwLockClient: ignore wl_region::WlRegion);
    wayland_client::delegate_noop!(XwLockClient: ignore wl_surface::WlSurface);
    wayland_client::delegate_noop!(XwLockClient: ignore xdg_wm_base::XdgWmBase);
    wayland_client::delegate_noop!(XwLockClient: ignore xdg_toplevel::XdgToplevel);
    wayland_client::delegate_noop!(XwLockClient: ignore wl_seat::WlSeat);
    wayland_client::delegate_noop!(XwLockClient: ignore wl_pointer::WlPointer);
    wayland_client::delegate_noop!(
        XwLockClient: ignore zwp_pointer_constraints_v1::ZwpPointerConstraintsV1
    );

    let pump = |display: &mut Display<KylverState>,
                state: &mut KylverState,
                conn: &Connection,
                eq: &mut wayland_client::EventQueue<XwLockClient>,
                cli: &mut XwLockClient| {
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

    // 4K output at 1.5x scale (logical 2560x1440, physical 3840x2160) under default Native mode.
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-xwayland-pointer-constraint-test".to_owned(),
        Size::new(2560, 1440),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.headless_mode = true;
    let out_id = state.outputs.primary_output().expect("primary output").id;
    state
        .reconfigure_output(
            out_id,
            OutputSummary {
                name: "DP-1".to_owned(),
                width: 3840,
                height: 2160,
                refresh_mhz: 60_000,
                scale_120: 180,
                x: 0,
                y: 0,
                enabled: true,
                ..OutputSummary::default()
            },
        )
        .expect("configure 4K @ 1.5x");

    let (s_sock, c_sock) = UnixStream::pair().expect("unix pair");
    let _ = s_sock.set_nonblocking(true);
    let _ = c_sock.set_nonblocking(true);
    let xw_client = display
        .handle()
        .insert_client(s_sock, Arc::new(ClientState::default()))
        .expect("insert xw client");
    state.xwayland_client = Some(xw_client);
    state.sync_xwayland_scale();

    let conn = Connection::from_socket(c_sock).expect("client connection");
    let mut eq = conn.new_event_queue::<XwLockClient>();
    let qh = eq.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut cli = XwLockClient::default();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    cli.pointer = Some(cli.seat.as_ref().expect("wl_seat").get_pointer(&qh, ()));
    let compositor = cli.compositor.as_ref().expect("wl_compositor");
    let surf = compositor.create_surface(&qh, ());
    let xdg = cli
        .wm_base
        .as_ref()
        .expect("xdg_wm_base")
        .get_xdg_surface(&surf, &qh, ());
    let _top = xdg.get_toplevel(&qh, ());
    surf.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    surf.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    let win_id = *state.core.window_order().first().expect("window mapped");
    state.dispatch(Action::SetFullscreen {
        id: win_id,
        fullscreen: true,
    });
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }

    // X11 physical region (1800, 900, 600, 450) == logical (1200..1600, 600..900) at 1.5x.
    let region_outside = cli
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_region(&qh, ());
    region_outside.add(1800, 900, 600, 450);

    // 1. Pointer at logical (500, 500) -> X11 (750, 750) is OUTSIDE region -> must not lock.
    state.apply_pointer_motion((500.0, 500.0).into(), 10);
    let lock_first = cli
        .constraints
        .as_ref()
        .expect("pointer constraints")
        .lock_pointer(
            &surf,
            cli.pointer.as_ref().expect("wl_pointer"),
            Some(&region_outside),
            zwp_pointer_constraints_v1::Lifetime::Persistent,
            &qh,
            (),
        );
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(
        !cli.locked && !state.is_pointer_locked(),
        "pointer outside X11 physical constraint region must not activate lock"
    );

    // Moving into logical (1300, 700) -> X11 (1950, 1050) activates via try_activate.
    state.apply_pointer_motion((1300.0, 700.0).into(), 20);
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(
        cli.locked && state.is_pointer_locked(),
        "moving into logical (1300, 700) -> X11 (1950, 1050) must activate lock"
    );

    // 2. Destroy and re-create constraint while pointer is ALREADY at logical (1300, 700):
    //    PointerConstraintsHandler::new_constraint must scale local coords by 1.5x and
    //    activate immediately without requiring another motion event.
    lock_first.destroy();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    cli.locked = false;

    let region_inside = cli
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_region(&qh, ());
    region_inside.add(1800, 900, 600, 450);
    let lock_second = cli
        .constraints
        .as_ref()
        .expect("pointer constraints")
        .lock_pointer(
            &surf,
            cli.pointer.as_ref().expect("wl_pointer"),
            Some(&region_inside),
            zwp_pointer_constraints_v1::Lifetime::Persistent,
            &qh,
            (),
        );
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(
        cli.locked && state.is_pointer_locked(),
        "new_constraint must scale pointer location into X11 physical space and activate immediately"
    );

    // 3. cursor_position_hint in X11 physical coords (1920, 1080) must divide by 1.5x to land
    //    at exact logical center (1280, 720) rather than overshooting to (1920, 1080).
    lock_second.set_cursor_position_hint(1920.0, 1080.0);
    surf.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(
        (state.pointer_location.x - 1280.0).abs() < 1e-3
            && (state.pointer_location.y - 720.0).abs() < 1e-3,
        "X11 cursor_position_hint (1920, 1080) at 1.5x must warp pointer to logical (1280, 720), got {:?}",
        state.pointer_location
    );

    lock_second.set_cursor_position_hint(3000.0, 1500.0);
    surf.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(
        (state.pointer_location.x - 2000.0).abs() < 1e-3
            && (state.pointer_location.y - 1000.0).abs() < 1e-3,
        "X11 cursor_position_hint (3000, 1500) at 1.5x must warp pointer to logical (2000, 1000), got {:?}",
        state.pointer_location
    );
}
