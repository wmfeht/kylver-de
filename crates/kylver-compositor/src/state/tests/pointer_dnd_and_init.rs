use super::*;

#[test]
fn dnd_drop_updates_output_and_window_focus_across_and_within_outputs() {
    use rustix::fs::{MemfdFlags, memfd_create};
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;
    use wayland_client::protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::WlDataDeviceManager,
        wl_data_offer::WlDataOffer,
        wl_data_source::{self, WlDataSource},
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::{Format as ShmFormat, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    };
    use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
    use wayland_protocols::xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::{self, XdgWmBase},
    };

    #[derive(Default)]
    struct DndFocusClient {
        compositor: Option<WlCompositor>,
        shm: Option<WlShm>,
        wm_base: Option<XdgWmBase>,
        seat: Option<WlSeat>,
        pointer: Option<WlPointer>,
        ddm: Option<WlDataDeviceManager>,
        data_device: Option<WlDataDevice>,
        last_button_press_serial: Option<u32>,
    }

    impl Dispatch<WlRegistry, ()> for DndFocusClient {
        fn event(
            state: &mut Self,
            reg: &WlRegistry,
            ev: wl_registry::Event,
            _: &(),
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
                        state.compositor =
                            Some(reg.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                    }
                    "wl_shm" => {
                        state.shm = Some(reg.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                    }
                    "xdg_wm_base" => {
                        state.wm_base =
                            Some(reg.bind::<XdgWmBase, _, _>(name, version.min(3), qh, ()));
                    }
                    "wl_seat" => {
                        state.seat = Some(reg.bind::<WlSeat, _, _>(name, version.min(9), qh, ()));
                    }
                    "wl_data_device_manager" => {
                        state.ddm = Some(reg.bind::<WlDataDeviceManager, _, _>(
                            name,
                            version.min(3),
                            qh,
                            (),
                        ));
                    }
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<WlCompositor, ()> for DndFocusClient {
        fn event(
            _: &mut Self,
            _: &WlCompositor,
            _: wayland_client::protocol::wl_compositor::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlSurface, ()> for DndFocusClient {
        fn event(
            _: &mut Self,
            _: &WlSurface,
            _: wayland_client::protocol::wl_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlShm, ()> for DndFocusClient {
        fn event(
            _: &mut Self,
            _: &WlShm,
            _: wayland_client::protocol::wl_shm::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlShmPool, ()> for DndFocusClient {
        fn event(
            _: &mut Self,
            _: &WlShmPool,
            _: wayland_client::protocol::wl_shm_pool::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlBuffer, ()> for DndFocusClient {
        fn event(
            _: &mut Self,
            _: &WlBuffer,
            _: wayland_client::protocol::wl_buffer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<XdgWmBase, ()> for DndFocusClient {
        fn event(
            _: &mut Self,
            wm: &XdgWmBase,
            ev: xdg_wm_base::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = ev {
                wm.pong(serial);
            }
        }
    }
    impl Dispatch<XdgSurface, ()> for DndFocusClient {
        fn event(
            _: &mut Self,
            xs: &XdgSurface,
            ev: xdg_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = ev {
                xs.ack_configure(serial);
            }
        }
    }
    impl Dispatch<XdgToplevel, ()> for DndFocusClient {
        fn event(
            _: &mut Self,
            _: &XdgToplevel,
            _: xdg_toplevel::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlSeat, ()> for DndFocusClient {
        fn event(
            state: &mut Self,
            seat: &WlSeat,
            ev: wl_seat::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_seat::Event::Capabilities {
                capabilities: WEnum::Value(caps),
            } = ev
                && caps.contains(wl_seat::Capability::Pointer)
                && state.pointer.is_none()
            {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
        }
    }
    impl Dispatch<WlPointer, ()> for DndFocusClient {
        fn event(
            state: &mut Self,
            _: &WlPointer,
            ev: wl_pointer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_pointer::Event::Button {
                serial,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } = ev
            {
                state.last_button_press_serial = Some(serial);
            }
        }
    }
    impl Dispatch<WlDataDeviceManager, ()> for DndFocusClient {
        fn event(
            _: &mut Self,
            _: &WlDataDeviceManager,
            _: wayland_client::protocol::wl_data_device_manager::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlDataDevice, ()> for DndFocusClient {
        fn event(
            _: &mut Self,
            _: &WlDataDevice,
            _: wl_data_device::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
        wayland_client::event_created_child!(DndFocusClient, WlDataDevice, [
            wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
        ]);
    }
    impl Dispatch<WlDataOffer, ()> for DndFocusClient {
        fn event(
            _: &mut Self,
            _: &WlDataOffer,
            _: wayland_client::protocol::wl_data_offer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlDataSource, ()> for DndFocusClient {
        fn event(
            _: &mut Self,
            _: &WlDataSource,
            _: wl_data_source::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    let pump = |display: &mut Display<KylverState>,
                state: &mut KylverState,
                conn: &Connection,
                eq: &mut wayland_client::EventQueue<DndFocusClient>,
                cli: &mut DndFocusClient| {
        for _ in 0..8 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            if let Some(guard) = eq.prepare_read() {
                let _ = guard.read();
            }
            let _ = eq.dispatch_pending(cli);
        }
    };

    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-dnd-focus-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("state");
    let out1 = state.primary_output().expect("out1").id;
    let out2 = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 1280,
        height: 720,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 1280,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    });

    let (srv, cli_sock) = UnixStream::pair().expect("pair");
    let _ = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(cli_sock).expect("conn");
    let mut eq = conn.new_event_queue::<DndFocusClient>();
    let qh = eq.handle();
    let mut cli = DndFocusClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    let seat = cli.seat.clone().expect("seat");
    let ddm = cli.ddm.clone().expect("ddm");
    cli.data_device = Some(ddm.get_data_device(&seat, &qh, ()));
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    let create_window = |display: &mut Display<KylverState>,
                         state: &mut KylverState,
                         cli: &mut DndFocusClient,
                         eq: &mut wayland_client::EventQueue<DndFocusClient>,
                         qh: &QueueHandle<DndFocusClient>|
     -> (WlSurface, XdgSurface, XdgToplevel, WlBuffer, WindowId) {
        let before: HashSet<WindowId> = state.windows.keys().copied().collect();
        let comp = cli.compositor.as_ref().expect("compositor");
        let wm = cli.wm_base.as_ref().expect("wm_base");
        let shm = cli.shm.clone().expect("shm");
        let surf = comp.create_surface(qh, ());
        let xdg_s = wm.get_xdg_surface(&surf, qh, ());
        let top = xdg_s.get_toplevel(qh, ());
        surf.commit();
        pump(display, state, &conn, eq, cli);

        let fd = memfd_create("kylver-dnd-focus-buf", MemfdFlags::CLOEXEC).expect("memfd");
        let f = std::fs::File::from(fd);
        f.set_len(400 * 300 * 4).expect("set_len");
        let pool = shm.create_pool(f.as_fd(), 400 * 300 * 4, qh, ());
        let buf = pool.create_buffer(0, 400, 300, 400 * 4, ShmFormat::Argb8888, qh, ());
        pool.destroy();
        surf.attach(Some(&buf), 0, 0);
        surf.commit();
        pump(display, state, &conn, eq, cli);

        let win_id = state
            .windows
            .keys()
            .copied()
            .find(|id| !before.contains(id))
            .expect("mapped window id");
        (surf, xdg_s, top, buf, win_id)
    };

    // Map Window A and Window B on out1, and Window C on out2.
    state.dispatch(Action::FocusOutput { id: out1 });
    let (surf_a, _xs_a, _top_a, _buf_a, win_a) =
        create_window(&mut display, &mut state, &mut cli, &mut eq, &qh);
    let (_surf_b, _xs_b, _top_b, _buf_b, win_b) =
        create_window(&mut display, &mut state, &mut cli, &mut eq, &qh);
    state.dispatch(Action::FocusOutput { id: out2 });
    let (_surf_c, _xs_c, _top_c, _buf_c, win_c) =
        create_window(&mut display, &mut state, &mut cli, &mut eq, &qh);

    // Place each window at deterministic non-overlapping floating coordinates.
    for (id, rect) in [
        (win_a, Rect::new(50.0, 50.0, 400.0, 300.0)),
        (win_b, Rect::new(500.0, 50.0, 400.0, 300.0)),
        (win_c, Rect::new(1350.0, 50.0, 400.0, 300.0)),
    ] {
        state.dispatch(Action::ToggleFloating { id });
        state.dispatch(Action::SetFloatingRect { id, rect });
    }
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }

    let start_drag_from_a = |display: &mut Display<KylverState>,
                             state: &mut KylverState,
                             cli: &mut DndFocusClient,
                             eq: &mut wayland_client::EventQueue<DndFocusClient>,
                             qh: &QueueHandle<DndFocusClient>,
                             time_ms: u32|
     -> WlDataSource {
        state.dispatch(Action::FocusWindow { id: win_a });
        cli.last_button_press_serial = None;
        state.apply_pointer_motion((200.0, 200.0).into(), time_ms);
        state.apply_pointer_button(0x110, ButtonState::Pressed, time_ms + 1);
        pump(display, state, &conn, eq, cli);
        let serial = cli
            .last_button_press_serial
            .expect("press serial on Window A");
        let source = cli.ddm.as_ref().expect("ddm").create_data_source(qh, ());
        source.offer("text/plain".to_owned());
        cli.data_device.as_ref().expect("data_device").start_drag(
            Some(&source),
            &surf_a,
            None,
            serial,
        );
        pump(display, state, &conn, eq, cli);
        assert!(state.dnd_active, "DnD grab must be active after start_drag");
        source
    };

    // 1. Same-output drag from Window A -> Window B focuses Window B on drop.
    let src1 = start_drag_from_a(&mut display, &mut state, &mut cli, &mut eq, &qh, 100);
    state.apply_pointer_motion((650.0, 200.0).into(), 110);
    assert_eq!(
        state.core.focused_window(),
        Some(win_a),
        "focus must stay on Window A while drag is in progress"
    );
    state.apply_pointer_button(0x110, ButtonState::Released, 120);
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(!state.dnd_active);
    assert_eq!(state.core.focused_output(), out1);
    assert_eq!(
        state.core.focused_window(),
        Some(win_b),
        "dropping onto Window B on same output must focus Window B"
    );
    assert_eq!(
        state.keyboard.current_focus(),
        state.focused_window_target(),
        "keyboard focus must match Window B after drop"
    );
    src1.destroy();

    // 2. Cross-output drag from Window A (out1) -> Window C (out2) focuses out2 AND Window C.
    let src2 = start_drag_from_a(&mut display, &mut state, &mut cli, &mut eq, &qh, 200);
    state.apply_pointer_motion((1500.0, 200.0).into(), 210);
    assert_eq!(
        state.core.focused_output(),
        out1,
        "focused output stays on out1 while DnD grab is active"
    );
    assert_eq!(state.core.focused_window(), Some(win_a));
    state.apply_pointer_button(0x110, ButtonState::Released, 220);
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(!state.dnd_active);
    assert_eq!(
        state.core.focused_output(),
        out2,
        "dropping onto Window C on out2 must switch focused output to out2"
    );
    assert_eq!(
        state.core.focused_window(),
        Some(win_c),
        "dropping onto Window C on out2 must focus Window C"
    );
    assert_eq!(
        state.keyboard.current_focus(),
        state.focused_window_target(),
        "keyboard focus must match Window C after cross-output drop"
    );
    src2.destroy();

    // 3. Cross-output drag from Window A (out1) -> empty workspace on out2 (Firefox tab tear-off)
    //    must switch focused output to out2 so a newly opened window spawns on out2.
    state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: out2,
        workspace: 3,
    });
    let src3 = start_drag_from_a(&mut display, &mut state, &mut cli, &mut eq, &qh, 300);
    state.apply_pointer_motion((2000.0, 500.0).into(), 310);
    assert_eq!(state.core.focused_output(), out1);
    state.apply_pointer_button(0x110, ButtonState::Released, 320);
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(!state.dnd_active);
    assert_eq!(
        state.core.focused_output(),
        out2,
        "dropping onto empty workspace on out2 must switch focused output to out2"
    );
    assert_eq!(
        state.core.focused_window(),
        None,
        "dropping onto empty workspace on out2 must not leave Window A focused"
    );
    src3.destroy();

    // 4. Cancelling a drag via Escape (`cancel_dnd`) over Window B must NOT steal focus.
    let src4 = start_drag_from_a(&mut display, &mut state, &mut cli, &mut eq, &qh, 400);
    state.apply_pointer_motion((650.0, 200.0).into(), 410);
    state.cancel_dnd(SERIAL_COUNTER.next_serial(), 420);
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(!state.dnd_active);
    assert_eq!(state.core.focused_output(), out1);
    assert_eq!(
        state.core.focused_window(),
        Some(win_a),
        "cancelling DnD via Escape must preserve Window A focus"
    );
    src4.destroy();
}

#[test]
fn initial_pointer_centers_on_first_output_and_preserves_explicit_motion() {
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{wl_compositor, wl_pointer, wl_registry, wl_seat, wl_surface},
    };
    use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

    // 1. Fresh KylverState::new centers pointer_location and PointerHandle on the initial
    //    output (1600x900 at (0, 0) -> (800.0, 450.0)).
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-initial-pointer-test".to_owned(),
        Size::new(1600, 900),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    assert_eq!(state.pointer_location, Point::from((800.0, 450.0)));
    assert_eq!(
        state.pointer.current_location(),
        Point::from((800.0, 450.0))
    );

    // 2. Removing the initial output so zero independent outputs remain, adding a disabled
    //    output (must NOT center on it), then adding the first independent output at (0, 0)
    //    1600x900 centers on (800.0, 450.0).
    let primary_id = state.primary_output().expect("primary").id;
    assert!(state.remove_output(primary_id).is_some());
    let disabled_id = state.add_output(OutputSummary {
        name: "DP-disabled".to_owned(),
        width: 800,
        height: 600,
        x: 5000,
        y: 5000,
        enabled: false,
        scale_120: 120,
        refresh_mhz: 60_000,
        ..OutputSummary::default()
    });
    assert_eq!(
        state.pointer_location,
        Point::from((800.0, 450.0)),
        "disabled output must not move initial pointer"
    );
    let first_id = state.add_output(OutputSummary {
        name: "DP-1".to_owned(),
        width: 1600,
        height: 900,
        x: 0,
        y: 0,
        enabled: true,
        scale_120: 120,
        refresh_mhz: 60_000,
        ..OutputSummary::default()
    });
    assert_eq!(state.pointer_location, Point::from((800.0, 450.0)));
    assert_eq!(
        state.pointer.current_location(),
        Point::from((800.0, 450.0))
    );

    // 3. Removing DP-1 and adding a non-origin independent output at (1920, 100) 1000x800
    //    centers the pointer at (2420.0, 500.0) and syncs pointer focus to a surface there.
    assert!(state.remove_output(disabled_id).is_some());
    assert!(state.remove_output(first_id).is_some());

    #[derive(Default)]
    struct FocusClient {
        compositor: Option<wl_compositor::WlCompositor>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        seat: Option<wl_seat::WlSeat>,
        pointer: Option<wl_pointer::WlPointer>,
        entered_coords: Vec<(f64, f64)>,
    }
    impl Dispatch<wl_registry::WlRegistry, ()> for FocusClient {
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
                        let seat: wl_seat::WlSeat = reg.bind(name, version.min(7), qh, ());
                        state.pointer = Some(seat.get_pointer(qh, ()));
                        state.seat = Some(seat);
                    }
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<wl_compositor::WlCompositor, ()> for FocusClient {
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
    impl Dispatch<wl_surface::WlSurface, ()> for FocusClient {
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
    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for FocusClient {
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
    impl Dispatch<xdg_surface::XdgSurface, ()> for FocusClient {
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
    impl Dispatch<xdg_toplevel::XdgToplevel, ()> for FocusClient {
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
    impl Dispatch<wl_seat::WlSeat, ()> for FocusClient {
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
    impl Dispatch<wl_pointer::WlPointer, ()> for FocusClient {
        fn event(
            state: &mut Self,
            _: &wl_pointer::WlPointer,
            event: wl_pointer::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_pointer::Event::Enter {
                surface_x,
                surface_y,
                ..
            } = event
            {
                state.entered_coords.push((surface_x, surface_y));
            }
        }
    }

    let (srv, cli) = UnixStream::pair().expect("pair");
    let _server_client = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(cli).expect("connect");
    let mut queue = conn.new_event_queue::<FocusClient>();
    let qh = queue.handle();
    let mut client = FocusClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    let pump = |display: &mut Display<KylverState>,
                state: &mut KylverState,
                conn: &Connection,
                queue: &mut wayland_client::EventQueue<FocusClient>,
                client: &mut FocusClient| {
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

    let offset_id = state.add_output(OutputSummary {
        name: "DP-offset".to_owned(),
        width: 1000,
        height: 800,
        x: 1920,
        y: 100,
        enabled: true,
        scale_120: 120,
        refresh_mhz: 60_000,
        ..OutputSummary::default()
    });
    assert_eq!(state.pointer_location, Point::from((2420.0, 500.0)));
    assert_eq!(
        state.pointer.current_location(),
        Point::from((2420.0, 500.0))
    );

    // Map a window covering the offset output and reconfigure primary output while pointer is
    // still untouched -> pointer centers on updated primary output and enters the surface.
    let comp = client.compositor.clone().expect("wl_compositor");
    let wm = client.wm_base.clone().expect("xdg_wm_base");
    let surf = comp.create_surface(&qh, ());
    let xdg_surf = wm.get_xdg_surface(&surf, &qh, ());
    let _toplevel = xdg_surf.get_toplevel(&qh, ());
    surf.commit();
    pump(&mut display, &mut state, &conn, &mut queue, &mut client);
    state.configure_primary_output(OutputSummary {
        name: "DP-offset".to_owned(),
        width: 1200,
        height: 800,
        x: 1920,
        y: 100,
        enabled: true,
        scale_120: 120,
        refresh_mhz: 60_000,
        ..OutputSummary::default()
    });
    pump(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert_eq!(state.pointer_location, Point::from((2520.0, 500.0)));
    assert_eq!(
        state.pointer.current_location(),
        Point::from((2520.0, 500.0))
    );
    assert!(
        state.pointer.current_focus().is_some(),
        "initial pointer placement must synchronize pointer focus on the surface at center"
    );
    assert!(
        !client.entered_coords.is_empty(),
        "client must receive wl_pointer.enter at centered pointer position"
    );

    // 4. Adding a second independent output while untouched must NOT jump the pointer away
    //    from the primary output.
    let _second_id = state.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        width: 1920,
        height: 1080,
        x: 3120,
        y: 100,
        enabled: true,
        scale_120: 120,
        refresh_mhz: 60_000,
        ..OutputSummary::default()
    });
    assert_eq!(
        state.pointer_location,
        Point::from((2520.0, 500.0)),
        "adding a second output must not jump pointer away from first output"
    );

    // 5. Once user moves the pointer, subsequent add_output and reconfigure_output must NOT
    //    recenter it.
    state.apply_pointer_motion(Point::from((2050.0, 220.0)), 10);
    assert_eq!(state.pointer_location, Point::from((2050.0, 220.0)));
    let _third_id = state.add_output(OutputSummary {
        name: "DP-3".to_owned(),
        width: 1600,
        height: 900,
        x: 5040,
        y: 100,
        enabled: true,
        scale_120: 120,
        refresh_mhz: 60_000,
        ..OutputSummary::default()
    });
    assert_eq!(state.pointer_location, Point::from((2050.0, 220.0)));
    state
        .reconfigure_output(
            offset_id,
            OutputSummary {
                name: "DP-offset".to_owned(),
                width: 1400,
                height: 800,
                x: 1920,
                y: 100,
                enabled: true,
                scale_120: 120,
                refresh_mhz: 60_000,
                ..OutputSummary::default()
            },
        )
        .expect("reconfigure primary");
    assert_eq!(
        state.pointer_location,
        Point::from((2050.0, 220.0)),
        "reconfiguring primary output after explicit pointer motion must preserve position"
    );
}
