use super::*;

#[test]
fn floating_ssd_configure_subtracts_chrome_and_expands_fixed_size_windows() {
    use std::os::unix::net::UnixStream;

    use smithay::reexports::wayland_protocols::xdg::shell::client::{
        xdg_surface, xdg_toplevel, xdg_wm_base,
    };
    use smithay::reexports::wayland_server::Display;
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{wl_compositor, wl_registry, wl_surface},
    };

    #[derive(Default)]
    struct FloatingClient {
        compositor: Option<wl_compositor::WlCompositor>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        last_configure_size: Option<(i32, i32)>,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for FloatingClient {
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
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<wl_compositor::WlCompositor, ()> for FloatingClient {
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
    impl Dispatch<wl_surface::WlSurface, ()> for FloatingClient {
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
    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for FloatingClient {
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
    impl Dispatch<xdg_surface::XdgSurface, ()> for FloatingClient {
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
    impl Dispatch<xdg_toplevel::XdgToplevel, ()> for FloatingClient {
        fn event(
            state: &mut Self,
            _: &xdg_toplevel::XdgToplevel,
            ev: xdg_toplevel::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_toplevel::Event::Configure { width, height, .. } = ev {
                state.last_configure_size = Some((width, height));
            }
        }
    }

    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-floating-ssd-size-test".to_owned(),
        Size::new(1920, 1080),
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
        .expect("insert_client");
    let conn = Connection::from_socket(client_sock).expect("client conn");
    let mut eq = conn.new_event_queue::<FloatingClient>();
    let qh = eq.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut cstate = FloatingClient::default();

    let pump = |display: &mut Display<KylverState>,
                state: &mut KylverState,
                conn: &Connection,
                eq: &mut wayland_client::EventQueue<FloatingClient>,
                cstate: &mut FloatingClient| {
        for _ in 0..4 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            if let Some(guard) = eq.prepare_read() {
                let _ = guard.read();
            }
            let _ = eq.dispatch_pending(cstate);
        }
    };

    pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);
    let compositor = cstate.compositor.clone().expect("wl_compositor");
    let wm_base = cstate.wm_base.clone().expect("xdg_wm_base");

    let surf = compositor.create_surface(&qh, ());
    let xdg = wm_base.get_xdg_surface(&surf, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    surf.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

    let win_id = *state.core.window_order().first().expect("window id");
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(100.0, 100.0, 800.0, 600.0),
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

    let insets = crate::ssd_input::desired_window_content_insets(
        &state,
        win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    assert!(
        insets.top > 0.0,
        "floating non-CSD window must reserve FloatingTitlebar top inset"
    );
    let expected_w = (800.0 - insets.left - insets.right).round() as i32;
    let expected_h = (600.0 - insets.top - insets.bottom).round() as i32;
    assert_eq!(
        cstate.last_configure_size,
        Some((expected_w, expected_h)),
        "Wayland floating window must be configured with inner content dimensions"
    );

    // Fixed-size game (`min_size == max_size == 800x600`) must expand outer frame by chrome
    // insets so inner content_rect preserves the full 800x600 without bottom cropping.
    toplevel.set_min_size(800, 600);
    toplevel.set_max_size(800, 600);
    surf.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

    let outer = state.core.window(win_id).expect("window").desired_pose.rect;
    let content = insets.content_rect(outer);
    assert!(
        (content.width - 800.0).abs() <= 1.0 && (content.height - 600.0).abs() <= 1.0,
        "fixed-size floating window content_rect must stay 800x600, got {}x{} (outer {}x{})",
        content.width,
        content.height,
        outer.width,
        outer.height
    );
    assert_eq!(
        cstate.last_configure_size,
        Some((800, 600)),
        "expanded fixed-size floating window must receive 800x600 configure"
    );
}

#[test]
fn wayland_toplevel_maximize_and_unmaximize_configure_state_and_restore_rect() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-wayland-maximize-test".to_owned(),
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
    let surf = compositor.create_surface(&qh, ());
    let xdg_surf = wm_base.get_xdg_surface(&surf, &qh, ());
    let toplevel = xdg_surf.get_toplevel(&qh, ());
    surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

    let win_id = *state.windows.keys().next().expect("toplevel registered");
    let original_rect = Rect::new(180.0, 120.0, 640.0, 420.0);
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: original_rect,
    });
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

    let maximized_state_code = u32::from(xdg_toplevel::State::Maximized);
    assert!(!client.last_states.contains(&maximized_state_code));

    // Client requests `xdg_toplevel::set_maximized`.
    let cfg_before = client.configure_count;
    toplevel.set_maximized();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

    let win = state.core.window(win_id).expect("win");
    assert!(win.maximized);
    assert_eq!(win.pre_maximize_floating_rect, Some(original_rect));
    assert_eq!(win.desired_pose.rect, Rect::new(0.0, 36.0, 1600.0, 864.0));
    assert!(client.configure_count > cfg_before);
    assert!(
        client.last_states.contains(&maximized_state_code),
        "xdg_toplevel::configure must advertise State::Maximized"
    );
    // Titlebar SSD insets remain reserved on maximized floating windows.
    let insets = crate::ssd_input::desired_window_content_insets(
        &state,
        win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    assert!(
        insets.top > 0.0,
        "maximized floating window must retain titlebar inset"
    );
    assert_eq!(
        client.last_size,
        (
            (1600.0 - insets.left - insets.right).round() as i32,
            (864.0 - insets.top - insets.bottom).round() as i32,
        )
    );

    // Redundant `set_maximized` MUST still send a configure (xdg-shell contract) without
    // clobbering `pre_maximize_floating_rect`.
    let cfg_redundant = client.configure_count;
    toplevel.set_maximized();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert!(
        client.configure_count > cfg_redundant,
        "redundant maximize_request must still emit xdg_surface::configure"
    );
    assert_eq!(
        state
            .core
            .window(win_id)
            .expect("win")
            .pre_maximize_floating_rect,
        Some(original_rect)
    );

    // Client requests `xdg_toplevel::unset_maximized` -> restores original floating rect.
    let cfg_unmax = client.configure_count;
    toplevel.unset_maximized();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

    let restored = state.core.window(win_id).expect("win");
    assert!(!restored.maximized);
    assert_eq!(restored.pre_maximize_floating_rect, None);
    assert_eq!(restored.desired_pose.rect, original_rect);
    assert!(client.configure_count > cfg_unmax);
    assert!(
        !client.last_states.contains(&maximized_state_code),
        "unmaximized configure must clear State::Maximized"
    );

    // Redundant `unset_maximized` MUST still send a configure.
    let cfg_redundant_unmax = client.configure_count;
    toplevel.unset_maximized();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert!(
        client.configure_count > cfg_redundant_unmax,
        "redundant unmaximize_request must still emit xdg_surface::configure"
    );
}

#[test]
fn fullscreen_mod_drag_and_xdg_toplevel_move_request_are_refused() {
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{wl_compositor, wl_registry, wl_seat, wl_surface},
    };
    use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

    #[derive(Default)]
    struct FsMoveClient {
        compositor: Option<wl_compositor::WlCompositor>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        seat: Option<wl_seat::WlSeat>,
    }
    impl Dispatch<wl_registry::WlRegistry, ()> for FsMoveClient {
        fn event(
            state: &mut Self,
            reg: &wl_registry::WlRegistry,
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
                        state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                    }
                    "xdg_wm_base" => {
                        state.wm_base = Some(reg.bind(name, version.min(6), qh, ()));
                    }
                    "wl_seat" => {
                        state.seat = Some(reg.bind(name, version.min(7), qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<wl_compositor::WlCompositor, ()> for FsMoveClient {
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
    impl Dispatch<wl_surface::WlSurface, ()> for FsMoveClient {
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
    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for FsMoveClient {
        fn event(
            _: &mut Self,
            wm: &xdg_wm_base::XdgWmBase,
            event: xdg_wm_base::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm.pong(serial);
            }
        }
    }
    impl Dispatch<xdg_surface::XdgSurface, ()> for FsMoveClient {
        fn event(
            _: &mut Self,
            surf: &xdg_surface::XdgSurface,
            event: xdg_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                surf.ack_configure(serial);
            }
        }
    }
    impl Dispatch<xdg_toplevel::XdgToplevel, ()> for FsMoveClient {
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
    impl Dispatch<wl_seat::WlSeat, ()> for FsMoveClient {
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

    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-fs-move-test".to_owned(),
        Size::new(1600, 900),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    let full_rect = Rect::new(0.0, 0.0, 1600.0, 900.0);

    let (srv, cli) = UnixStream::pair().expect("pair");
    let _server_client = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(cli).expect("connect");
    let mut queue = conn.new_event_queue::<FsMoveClient>();
    let qh = queue.handle();
    let mut client = FsMoveClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    let pump = |display: &mut Display<KylverState>,
                state: &mut KylverState,
                conn: &Connection,
                queue: &mut wayland_client::EventQueue<FsMoveClient>,
                client: &mut FsMoveClient| {
        for _ in 0..4 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(client);
        }
    };
    pump(&mut display, &mut state, &conn, &mut queue, &mut client);

    let comp = client.compositor.clone().expect("wl_compositor");
    let wm = client.wm_base.clone().expect("xdg_wm_base");
    let seat = client.seat.clone().expect("wl_seat");
    let surf = comp.create_surface(&qh, ());
    let xdg_surf = wm.get_xdg_surface(&surf, &qh, ());
    let toplevel = xdg_surf.get_toplevel(&qh, ());
    surf.commit();
    pump(&mut display, &mut state, &conn, &mut queue, &mut client);
    let win_id = *state.windows.keys().next().expect("window created");

    for is_floating in [true, false] {
        if is_floating {
            state.dispatch(Action::SetFloatingRect {
                id: win_id,
                rect: Rect::new(200.0, 100.0, 640.0, 480.0),
            });
        } else if state.core.window(win_id).expect("win").floating {
            state.dispatch(Action::ToggleFloating { id: win_id });
        }
        state.dispatch(Action::FocusWindow { id: win_id });
        state.dispatch(Action::SetFullscreen {
            id: win_id,
            fullscreen: true,
        });
        for _ in 0..120 {
            state.last_tick = state
                .last_tick
                .checked_sub(Duration::from_millis(16))
                .unwrap_or(state.last_tick);
            if !state.tick_animations() {
                break;
            }
        }
        assert!(state.core.window(win_id).expect("win").fullscreen);
        assert_eq!(
            state.core.window(win_id).expect("win").desired_pose.rect,
            full_rect
        );

        // A. Mod+left-drag must be refused and leave the fullscreen window untouched.
        state.apply_pointer_motion(Point::from((1100.0, 700.0)), 100);
        state.modifiers.logo = true;
        state.apply_pointer_button(0x110, ButtonState::Pressed, 101);
        assert!(
            state.core.active_grab().is_none(),
            "Mod+left-press on fullscreen window (floating={is_floating}) must not start grab"
        );
        state.apply_pointer_motion(Point::from((1250.0, 500.0)), 102);
        let win_mid = state.core.window(win_id).expect("win");
        assert!(win_mid.fullscreen);
        assert_eq!(win_mid.desired_pose.rect, full_rect);
        assert!((win_mid.desired_pose.opacity - 1.0).abs() < f32::EPSILON);
        state.apply_pointer_button(0x110, ButtonState::Released, 103);
        state.modifiers.logo = false;
        assert_eq!(
            state.core.window(win_id).expect("win").desired_pose.rect,
            full_rect
        );

        // B. Client `xdg_toplevel.move` and `xdg_toplevel.resize` requests must also be
        //    refused while fullscreen.
        toplevel._move(&seat, 1);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            state.core.active_grab().is_none(),
            "xdg_toplevel.move on fullscreen window (floating={is_floating}) must not start grab"
        );
        state.apply_pointer_motion(Point::from((900.0, 400.0)), 104);
        let win_after_move = state.core.window(win_id).expect("win");
        assert!(win_after_move.fullscreen);
        assert_eq!(win_after_move.desired_pose.rect, full_rect);
        assert!((win_after_move.desired_pose.opacity - 1.0).abs() < f32::EPSILON);

        toplevel.resize(&seat, 2, xdg_toplevel::ResizeEdge::BottomRight);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            state.core.active_grab().is_none(),
            "xdg_toplevel.resize on fullscreen window (floating={is_floating}) must not start grab"
        );

        state.dispatch(Action::SetFullscreen {
            id: win_id,
            fullscreen: false,
        });
    }
}
