use super::*;

#[test]
fn tablet_v2_stylus_delivery_and_fallback_pointer_synthesis() {
    use rustix::fs::{MemfdFlags, memfd_create};
    use smithay::backend::input::{
        AbsolutePositionEvent, ButtonState, Device, DeviceCapability, Event as InputEventTrait,
        InputBackend, ProximityState, TabletToolAxisEvent, TabletToolButtonEvent,
        TabletToolCapabilities, TabletToolDescriptor, TabletToolEvent, TabletToolProximityEvent,
        TabletToolTipEvent, TabletToolTipState, TabletToolType, UnusedEvent,
    };
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;
    use wayland_client::protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::{Format as ShmFormat, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    };
    use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
    use wayland_protocols::wp::tablet::zv2::client::{
        zwp_tablet_manager_v2::ZwpTabletManagerV2,
        zwp_tablet_pad_v2::ZwpTabletPadV2,
        zwp_tablet_seat_v2::{self, ZwpTabletSeatV2},
        zwp_tablet_tool_v2::{self, ZwpTabletToolV2},
        zwp_tablet_v2::ZwpTabletV2,
    };
    use wayland_protocols::xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::{self, XdgWmBase},
    };

    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    struct StylusDev;
    impl Device for StylusDev {
        fn id(&self) -> String {
            "wacom0".to_owned()
        }
        fn name(&self) -> String {
            "Test Wacom Pen".to_owned()
        }
        fn has_capability(&self, cap: DeviceCapability) -> bool {
            cap == DeviceCapability::TabletTool
        }
        fn usb_id(&self) -> Option<(u32, u32)> {
            Some((0x056a, 0x0374))
        }
        fn syspath(&self) -> Option<std::path::PathBuf> {
            None
        }
    }

    fn mock_tool_desc() -> TabletToolDescriptor {
        TabletToolDescriptor {
            tool_type: TabletToolType::Pen,
            hardware_serial: 42,
            hardware_id_wacom: 7,
            capabilities: TabletToolCapabilities::PRESSURE | TabletToolCapabilities::TILT,
        }
    }

    struct MockTabletEvent {
        x: f64,
        y: f64,
        pressure: f64,
        tilt_x: f64,
        tilt_y: f64,
        proximity: ProximityState,
        tip: TabletToolTipState,
        button: u32,
        button_state: ButtonState,
        time_us: u64,
    }
    impl InputEventTrait<TabletTestBackend> for MockTabletEvent {
        fn time(&self) -> u64 {
            self.time_us
        }
        fn device(&self) -> StylusDev {
            StylusDev
        }
    }
    impl TabletToolEvent<TabletTestBackend> for MockTabletEvent {
        fn delta_x(&self) -> f64 {
            0.0
        }
        fn delta_y(&self) -> f64 {
            0.0
        }
        fn distance(&self) -> f64 {
            0.0
        }
        fn distance_has_changed(&self) -> bool {
            false
        }
        fn pressure(&self) -> f64 {
            self.pressure
        }
        fn pressure_has_changed(&self) -> bool {
            true
        }
        fn slider_position(&self) -> f64 {
            0.0
        }
        fn slider_has_changed(&self) -> bool {
            false
        }
        fn tilt_x(&self) -> f64 {
            self.tilt_x
        }
        fn tilt_x_has_changed(&self) -> bool {
            true
        }
        fn tilt_y(&self) -> f64 {
            self.tilt_y
        }
        fn tilt_y_has_changed(&self) -> bool {
            true
        }
        fn rotation(&self) -> f64 {
            0.0
        }
        fn rotation_has_changed(&self) -> bool {
            false
        }
        fn wheel_delta(&self) -> f64 {
            0.0
        }
        fn wheel_delta_discrete(&self) -> i32 {
            0
        }
        fn wheel_has_changed(&self) -> bool {
            false
        }
        fn tool(&self) -> TabletToolDescriptor {
            mock_tool_desc()
        }
    }
    impl AbsolutePositionEvent<TabletTestBackend> for MockTabletEvent {
        fn x(&self) -> f64 {
            self.x
        }
        fn y(&self) -> f64 {
            self.y
        }
        fn x_transformed(&self, width: i32) -> f64 {
            self.x * f64::from(width)
        }
        fn y_transformed(&self, height: i32) -> f64 {
            self.y * f64::from(height)
        }
    }
    impl TabletToolAxisEvent<TabletTestBackend> for MockTabletEvent {}
    impl TabletToolProximityEvent<TabletTestBackend> for MockTabletEvent {
        fn state(&self) -> ProximityState {
            self.proximity
        }
    }
    impl TabletToolTipEvent<TabletTestBackend> for MockTabletEvent {
        fn tip_state(&self) -> TabletToolTipState {
            self.tip
        }
    }
    impl TabletToolButtonEvent<TabletTestBackend> for MockTabletEvent {
        fn button(&self) -> u32 {
            self.button
        }
        fn seat_button_count(&self) -> u32 {
            1
        }
        fn button_state(&self) -> ButtonState {
            self.button_state
        }
    }

    struct TabletTestBackend;
    impl InputBackend for TabletTestBackend {
        type Device = StylusDev;
        type KeyboardKeyEvent = UnusedEvent;
        type PointerAxisEvent = UnusedEvent;
        type PointerButtonEvent = UnusedEvent;
        type PointerMotionEvent = UnusedEvent;
        type PointerMotionAbsoluteEvent = UnusedEvent;
        type GestureSwipeBeginEvent = UnusedEvent;
        type GestureSwipeUpdateEvent = UnusedEvent;
        type GestureSwipeEndEvent = UnusedEvent;
        type GesturePinchBeginEvent = UnusedEvent;
        type GesturePinchUpdateEvent = UnusedEvent;
        type GesturePinchEndEvent = UnusedEvent;
        type GestureHoldBeginEvent = UnusedEvent;
        type GestureHoldEndEvent = UnusedEvent;
        type TouchDownEvent = UnusedEvent;
        type TouchUpEvent = UnusedEvent;
        type TouchMotionEvent = UnusedEvent;
        type TouchCancelEvent = UnusedEvent;
        type TouchFrameEvent = UnusedEvent;
        type TabletToolAxisEvent = MockTabletEvent;
        type TabletToolProximityEvent = MockTabletEvent;
        type TabletToolTipEvent = MockTabletEvent;
        type TabletToolButtonEvent = MockTabletEvent;
        type SwitchToggleEvent = UnusedEvent;
        type SpecialEvent = UnusedEvent;
    }

    #[derive(Default)]
    struct TabletClient {
        bind_tablet: bool,
        compositor: Option<WlCompositor>,
        shm: Option<WlShm>,
        wm_base: Option<XdgWmBase>,
        seat: Option<WlSeat>,
        pointer: Option<WlPointer>,
        tablet_manager: Option<ZwpTabletManagerV2>,
        tablet_seat: Option<ZwpTabletSeatV2>,
        tablets: Vec<ZwpTabletV2>,
        tools: Vec<ZwpTabletToolV2>,
        proximity_ins: usize,
        proximity_outs: usize,
        tool_motions: Vec<(f64, f64)>,
        tool_pressures: Vec<u32>,
        tool_tilts: Vec<(f64, f64)>,
        tool_downs: Vec<u32>,
        tool_ups: usize,
        tool_buttons: Vec<(u32, u32)>,
        pointer_motions: Vec<(f64, f64)>,
        pointer_buttons: Vec<(u32, wl_pointer::ButtonState)>,
    }

    impl Dispatch<WlRegistry, ()> for TabletClient {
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
                    "zwp_tablet_manager_v2" if state.bind_tablet => {
                        state.tablet_manager = Some(reg.bind::<ZwpTabletManagerV2, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ));
                    }
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<WlCompositor, ()> for TabletClient {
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
    impl Dispatch<WlSurface, ()> for TabletClient {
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
    impl Dispatch<WlShm, ()> for TabletClient {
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
    impl Dispatch<WlShmPool, ()> for TabletClient {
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
    impl Dispatch<WlBuffer, ()> for TabletClient {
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
    impl Dispatch<XdgWmBase, ()> for TabletClient {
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
    impl Dispatch<XdgSurface, ()> for TabletClient {
        fn event(
            _: &mut Self,
            xdg: &XdgSurface,
            ev: xdg_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = ev {
                xdg.ack_configure(serial);
            }
        }
    }
    impl Dispatch<XdgToplevel, ()> for TabletClient {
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
    impl Dispatch<WlSeat, ()> for TabletClient {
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
    impl Dispatch<WlPointer, ()> for TabletClient {
        fn event(
            state: &mut Self,
            _: &WlPointer,
            ev: wl_pointer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match ev {
                wl_pointer::Event::Motion {
                    surface_x,
                    surface_y,
                    ..
                } => state.pointer_motions.push((surface_x, surface_y)),
                wl_pointer::Event::Button {
                    button,
                    state: WEnum::Value(st),
                    ..
                } => state.pointer_buttons.push((button, st)),
                _ => {}
            }
        }
    }
    impl Dispatch<ZwpTabletManagerV2, ()> for TabletClient {
        fn event(
            _: &mut Self,
            _: &ZwpTabletManagerV2,
            _: wayland_protocols::wp::tablet::zv2::client::zwp_tablet_manager_v2::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ZwpTabletSeatV2, ()> for TabletClient {
        fn event(
            state: &mut Self,
            _: &ZwpTabletSeatV2,
            ev: zwp_tablet_seat_v2::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match ev {
                zwp_tablet_seat_v2::Event::TabletAdded { id } => state.tablets.push(id),
                zwp_tablet_seat_v2::Event::ToolAdded { id } => state.tools.push(id),
                _ => {}
            }
        }
        wayland_client::event_created_child!(TabletClient, ZwpTabletSeatV2, [
            zwp_tablet_seat_v2::EVT_TABLET_ADDED_OPCODE => (ZwpTabletV2, ()),
            zwp_tablet_seat_v2::EVT_TOOL_ADDED_OPCODE => (ZwpTabletToolV2, ()),
            zwp_tablet_seat_v2::EVT_PAD_ADDED_OPCODE => (ZwpTabletPadV2, ()),
        ]);
    }
    impl Dispatch<ZwpTabletV2, ()> for TabletClient {
        fn event(
            _: &mut Self,
            _: &ZwpTabletV2,
            _: wayland_protocols::wp::tablet::zv2::client::zwp_tablet_v2::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ZwpTabletPadV2, ()> for TabletClient {
        fn event(
            _: &mut Self,
            _: &ZwpTabletPadV2,
            _: wayland_protocols::wp::tablet::zv2::client::zwp_tablet_pad_v2::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ZwpTabletToolV2, ()> for TabletClient {
        fn event(
            state: &mut Self,
            _: &ZwpTabletToolV2,
            ev: zwp_tablet_tool_v2::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match ev {
                zwp_tablet_tool_v2::Event::ProximityIn { .. } => state.proximity_ins += 1,
                zwp_tablet_tool_v2::Event::ProximityOut => state.proximity_outs += 1,
                zwp_tablet_tool_v2::Event::Motion { x, y } => state.tool_motions.push((x, y)),
                zwp_tablet_tool_v2::Event::Pressure { pressure } => {
                    state.tool_pressures.push(pressure);
                }
                zwp_tablet_tool_v2::Event::Tilt { tilt_x, tilt_y } => {
                    state.tool_tilts.push((tilt_x, tilt_y));
                }
                zwp_tablet_tool_v2::Event::Down { serial } => state.tool_downs.push(serial),
                zwp_tablet_tool_v2::Event::Up => state.tool_ups += 1,
                zwp_tablet_tool_v2::Event::Button {
                    button,
                    state: WEnum::Value(st),
                    ..
                } => state.tool_buttons.push((button, st as u32)),
                _ => {}
            }
        }
    }

    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-tablet-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    state.headless_mode = true;

    let pump_two = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn_a: &Connection,
                    eq_a: &mut wayland_client::EventQueue<TabletClient>,
                    cli_a: &mut TabletClient,
                    conn_b: &Connection,
                    eq_b: &mut wayland_client::EventQueue<TabletClient>,
                    cli_b: &mut TabletClient| {
        for _ in 0..4 {
            let _ = conn_a.flush();
            let _ = conn_b.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            if let Some(g) = eq_a.prepare_read() {
                let _ = g.read();
            }
            let _ = eq_a.dispatch_pending(cli_a);
            if let Some(g) = eq_b.prepare_read() {
                let _ = g.read();
            }
            let _ = eq_b.dispatch_pending(cli_b);
        }
    };

    let (srv_a, sock_a) = UnixStream::pair().expect("pair A");
    let server_client_a = display
        .handle()
        .insert_client(srv_a, Arc::new(ClientState::default()))
        .expect("insert A");
    let conn_a = Connection::from_socket(sock_a).expect("conn A");
    let mut eq_a = conn_a.new_event_queue::<TabletClient>();
    let qh_a = eq_a.handle();
    let mut cli_a = TabletClient {
        bind_tablet: true,
        ..TabletClient::default()
    };
    let _reg_a = conn_a.display().get_registry(&qh_a, ());

    let (srv_b, sock_b) = UnixStream::pair().expect("pair B");
    let _server_client_b = display
        .handle()
        .insert_client(srv_b, Arc::new(ClientState::default()))
        .expect("insert B");
    let conn_b = Connection::from_socket(sock_b).expect("conn B");
    let mut eq_b = conn_b.new_event_queue::<TabletClient>();
    let qh_b = eq_b.handle();
    let mut cli_b = TabletClient {
        bind_tablet: false,
        ..TabletClient::default()
    };
    let _reg_b = conn_b.display().get_registry(&qh_b, ());

    pump_two(
        &mut display,
        &mut state,
        &conn_a,
        &mut eq_a,
        &mut cli_a,
        &conn_b,
        &mut eq_b,
        &mut cli_b,
    );
    let mgr = cli_a.tablet_manager.clone().expect("zwp_tablet_manager_v2");
    let seat_a = cli_a.seat.clone().expect("seat A");
    cli_a.tablet_seat = Some(mgr.get_tablet_seat(&seat_a, &qh_a, ()));
    pump_two(
        &mut display,
        &mut state,
        &conn_a,
        &mut eq_a,
        &mut cli_a,
        &conn_b,
        &mut eq_b,
        &mut cli_b,
    );

    let make_window =
        |cli: &TabletClient, qh: &QueueHandle<TabletClient>, name: &std::ffi::CStr| {
            let memfd = memfd_create(name, MemfdFlags::CLOEXEC).expect("memfd");
            let file = std::fs::File::from(memfd);
            file.set_len(500 * 400 * 4).expect("set_len");
            let pool =
                cli.shm
                    .as_ref()
                    .expect("shm")
                    .create_pool(file.as_fd(), 500 * 400 * 4, qh, ());
            let buf = pool.create_buffer(0, 500, 400, 500 * 4, ShmFormat::Argb8888, qh, ());
            let surf = cli
                .compositor
                .as_ref()
                .expect("comp")
                .create_surface(qh, ());
            let xdg = cli
                .wm_base
                .as_ref()
                .expect("wm")
                .get_xdg_surface(&surf, qh, ());
            let tl = xdg.get_toplevel(qh, ());
            surf.attach(Some(&buf), 0, 0);
            surf.commit();
            (file, pool, buf, surf, xdg, tl)
        };
    let _objs_a = make_window(&cli_a, &qh_a, c"tablet-a");
    pump_two(
        &mut display,
        &mut state,
        &conn_a,
        &mut eq_a,
        &mut cli_a,
        &conn_b,
        &mut eq_b,
        &mut cli_b,
    );
    let win_a = *state.windows.keys().next().expect("win_a");

    let _objs_b = make_window(&cli_b, &qh_b, c"tablet-b");
    pump_two(
        &mut display,
        &mut state,
        &conn_a,
        &mut eq_a,
        &mut cli_a,
        &conn_b,
        &mut eq_b,
        &mut cli_b,
    );
    let win_b = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != win_a)
        .expect("win_b");

    state.dispatch(Action::SetFloatingRect {
        id: win_a,
        rect: Rect::new(50.0, 50.0, 500.0, 400.0),
    });
    state.dispatch(Action::SetFloatingRect {
        id: win_b,
        rect: Rect::new(650.0, 50.0, 500.0, 400.0),
    });
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }

    // 1. Stylus over Client A (tablet-aware): delivers zwp_tablet_tool_v2 events.
    let mk_ev = |px: f64,
                 py: f64,
                 prox: ProximityState,
                 tip: TabletToolTipState,
                 btn: u32,
                 btn_st: ButtonState,
                 t: u64| MockTabletEvent {
        x: px / 1280.0,
        y: py / 720.0,
        pressure: 0.5,
        tilt_x: 12.0,
        tilt_y: -8.0,
        proximity: prox,
        tip,
        button: btn,
        button_state: btn_st,
        time_us: t,
    };
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolProximity {
        event: mk_ev(
            200.0,
            200.0,
            ProximityState::In,
            TabletToolTipState::Up,
            0,
            ButtonState::Released,
            10_000,
        ),
    });
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolAxis {
        event: mk_ev(
            220.0,
            210.0,
            ProximityState::In,
            TabletToolTipState::Up,
            0,
            ButtonState::Released,
            20_000,
        ),
    });
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
        event: mk_ev(
            220.0,
            210.0,
            ProximityState::In,
            TabletToolTipState::Down,
            0,
            ButtonState::Released,
            30_000,
        ),
    });
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolButton {
        event: mk_ev(
            220.0,
            210.0,
            ProximityState::In,
            TabletToolTipState::Down,
            0x14b,
            ButtonState::Pressed,
            35_000,
        ),
    });
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
        event: mk_ev(
            220.0,
            210.0,
            ProximityState::In,
            TabletToolTipState::Up,
            0,
            ButtonState::Released,
            40_000,
        ),
    });
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolProximity {
        event: mk_ev(
            220.0,
            210.0,
            ProximityState::Out,
            TabletToolTipState::Up,
            0,
            ButtonState::Released,
            50_000,
        ),
    });
    pump_two(
        &mut display,
        &mut state,
        &conn_a,
        &mut eq_a,
        &mut cli_a,
        &conn_b,
        &mut eq_b,
        &mut cli_b,
    );

    assert!(
        !cli_a.tablets.is_empty(),
        "Client A must receive tablet_added"
    );
    assert!(!cli_a.tools.is_empty(), "Client A must receive tool_added");
    assert!(cli_a.proximity_ins >= 1);
    assert!(cli_a.proximity_outs >= 1);
    assert!(!cli_a.tool_motions.is_empty());
    assert!(!cli_a.tool_pressures.is_empty());
    assert!(!cli_a.tool_tilts.is_empty());
    assert_eq!(cli_a.tool_downs.len(), 1);
    assert_eq!(cli_a.tool_ups, 1);
    assert!(!cli_a.tool_buttons.is_empty());
    assert!((state.pointer_location.x - 220.0).abs() < 1.0);
    assert!(
        state.is_recent_input_serial(
            Serial::from(cli_a.tool_downs[0]),
            &server_client_a.id(),
            Instant::now()
        ),
        "Tablet tip down serial must validate for receiving Client A"
    );

    // 2. Stylus over Client B (no zwp_tablet_v2): synthesizes wl_pointer motion + BTN_LEFT.
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolProximity {
        event: mk_ev(
            800.0,
            200.0,
            ProximityState::In,
            TabletToolTipState::Up,
            0,
            ButtonState::Released,
            60_000,
        ),
    });
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolAxis {
        event: mk_ev(
            820.0,
            220.0,
            ProximityState::In,
            TabletToolTipState::Up,
            0,
            ButtonState::Released,
            70_000,
        ),
    });
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
        event: mk_ev(
            820.0,
            220.0,
            ProximityState::In,
            TabletToolTipState::Down,
            0,
            ButtonState::Released,
            80_000,
        ),
    });
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
        event: mk_ev(
            820.0,
            220.0,
            ProximityState::In,
            TabletToolTipState::Up,
            0,
            ButtonState::Released,
            90_000,
        ),
    });
    pump_two(
        &mut display,
        &mut state,
        &conn_a,
        &mut eq_a,
        &mut cli_a,
        &conn_b,
        &mut eq_b,
        &mut cli_b,
    );
    assert!(
        !cli_b.pointer_motions.is_empty(),
        "Client B must receive fallback pointer motion"
    );
    assert!(
        cli_b
            .pointer_buttons
            .contains(&(0x110, wl_pointer::ButtonState::Pressed))
            && cli_b
                .pointer_buttons
                .contains(&(0x110, wl_pointer::ButtonState::Released)),
        "Client B must receive fallback BTN_LEFT press & release: {:?}",
        cli_b.pointer_buttons
    );

    // Regression 4a & 4b: fallback tip-down drag & side button press started over Client B,
    // dragged onto tablet-aware Client A, and released over Client A must pair cleanly on the
    // fallback pointer path without sticking BTN_LEFT/BTN_RIGHT or leaking tablet events to A.
    cli_a.proximity_ins = 0;
    cli_a.tool_motions.clear();
    cli_a.tool_downs.clear();
    cli_a.tool_ups = 0;
    cli_b.pointer_buttons.clear();
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
        event: mk_ev(
            820.0,
            220.0,
            ProximityState::In,
            TabletToolTipState::Down,
            0,
            ButtonState::Released,
            91_000,
        ),
    });
    assert!(state.tablet_fallback_tip_down);
    // Drag across onto Client A (200, 200) while tip is down.
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolAxis {
        event: mk_ev(
            200.0,
            200.0,
            ProximityState::In,
            TabletToolTipState::Down,
            0,
            ButtonState::Released,
            92_000,
        ),
    });
    // Release tip over Client A.
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
        event: mk_ev(
            200.0,
            200.0,
            ProximityState::In,
            TabletToolTipState::Up,
            0,
            ButtonState::Released,
            93_000,
        ),
    });
    // Press side button (BTN_STYLUS -> BTN_RIGHT=0x111) over Client B, move onto Client A, release.
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolAxis {
        event: mk_ev(
            820.0,
            220.0,
            ProximityState::In,
            TabletToolTipState::Up,
            0,
            ButtonState::Released,
            94_000,
        ),
    });
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolButton {
        event: mk_ev(
            820.0,
            220.0,
            ProximityState::In,
            TabletToolTipState::Up,
            0x14b,
            ButtonState::Pressed,
            95_000,
        ),
    });
    assert!(state.tablet_fallback_buttons.contains(&0x111));
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolAxis {
        event: mk_ev(
            200.0,
            200.0,
            ProximityState::In,
            TabletToolTipState::Up,
            0,
            ButtonState::Released,
            96_000,
        ),
    });
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolButton {
        event: mk_ev(
            200.0,
            200.0,
            ProximityState::In,
            TabletToolTipState::Up,
            0x14b,
            ButtonState::Released,
            97_000,
        ),
    });
    pump_two(
        &mut display,
        &mut state,
        &conn_a,
        &mut eq_a,
        &mut cli_a,
        &conn_b,
        &mut eq_b,
        &mut cli_b,
    );
    assert!(
        !state.tablet_fallback_tip_down,
        "fallback tip-down must clear after cross-surface tip-up"
    );
    assert!(
        state.tablet_fallback_buttons.is_empty(),
        "fallback buttons must clear after cross-surface button release"
    );
    assert_eq!(
        cli_a.tool_ups, 0,
        "Client A must not receive stray tablet tip_up from Client B's fallback drag"
    );
    assert!(
        cli_b
            .pointer_buttons
            .contains(&(0x110, wl_pointer::ButtonState::Pressed))
            && cli_b
                .pointer_buttons
                .contains(&(0x110, wl_pointer::ButtonState::Released)),
        "Client B must receive matched BTN_LEFT press & release across surface transition"
    );
    assert!(
        cli_b
            .pointer_buttons
            .contains(&(0x111, wl_pointer::ButtonState::Pressed))
            && cli_b
                .pointer_buttons
                .contains(&(0x111, wl_pointer::ButtonState::Released)),
        "Client B must receive matched BTN_RIGHT press & release across surface transition"
    );

    // Regression 3: overview isolation — tablet events over Client A while overview is active
    // must NEVER deliver zwp_tablet_tool_v2 events to Client A.
    state.dispatch(Action::OpenOverview);
    assert!(state.core.is_overview_active());
    cli_a.proximity_ins = 0;
    cli_a.tool_motions.clear();
    cli_a.tool_downs.clear();
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolProximity {
        event: mk_ev(
            200.0,
            200.0,
            ProximityState::In,
            TabletToolTipState::Up,
            0,
            ButtonState::Released,
            98_000,
        ),
    });
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolAxis {
        event: mk_ev(
            210.0,
            210.0,
            ProximityState::In,
            TabletToolTipState::Up,
            0,
            ButtonState::Released,
            98_500,
        ),
    });
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
        event: mk_ev(
            210.0,
            210.0,
            ProximityState::In,
            TabletToolTipState::Down,
            0,
            ButtonState::Released,
            99_000,
        ),
    });
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
        event: mk_ev(
            210.0,
            210.0,
            ProximityState::In,
            TabletToolTipState::Up,
            0,
            ButtonState::Released,
            99_500,
        ),
    });
    pump_two(
        &mut display,
        &mut state,
        &conn_a,
        &mut eq_a,
        &mut cli_a,
        &conn_b,
        &mut eq_b,
        &mut cli_b,
    );
    assert_eq!(
        cli_a.proximity_ins, 0,
        "overview must block tablet proximity_in to background Client A"
    );
    assert!(
        cli_a.tool_motions.is_empty() && cli_a.tool_downs.is_empty(),
        "overview must block tablet motion/down to background Client A"
    );

    // 3. Lock-screen isolation: ZERO tablet or fallback pointer events may leak while locked.
    cli_a.proximity_ins = 0;
    cli_a.tool_motions.clear();
    cli_a.tool_downs.clear();
    cli_b.pointer_motions.clear();
    cli_b.pointer_buttons.clear();
    state.dispatch(Action::LockSession);
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolProximity {
        event: mk_ev(
            200.0,
            200.0,
            ProximityState::In,
            TabletToolTipState::Up,
            0,
            ButtonState::Released,
            100_000,
        ),
    });
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
        event: mk_ev(
            200.0,
            200.0,
            ProximityState::In,
            TabletToolTipState::Down,
            0,
            ButtonState::Released,
            110_000,
        ),
    });
    state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip {
        event: mk_ev(
            820.0,
            220.0,
            ProximityState::In,
            TabletToolTipState::Down,
            0,
            ButtonState::Released,
            120_000,
        ),
    });
    pump_two(
        &mut display,
        &mut state,
        &conn_a,
        &mut eq_a,
        &mut cli_a,
        &conn_b,
        &mut eq_b,
        &mut cli_b,
    );
    assert_eq!(cli_a.proximity_ins, 0);
    assert!(cli_a.tool_motions.is_empty());
    assert!(cli_a.tool_downs.is_empty());
    assert!(cli_b.pointer_motions.is_empty());
    assert!(cli_b.pointer_buttons.is_empty());
}
