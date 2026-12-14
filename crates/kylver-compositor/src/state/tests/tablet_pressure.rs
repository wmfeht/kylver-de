use super::*;

#[test]
fn tablet_tip_up_emits_zero_pressure_before_up_when_last_pressure_nonzero() {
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
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
        wl_shm::{Format as ShmFormat, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    };
    use wayland_client::{Connection, Dispatch, QueueHandle};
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
    struct PressureDev;
    impl Device for PressureDev {
        fn id(&self) -> String {
            "wacom-pressure".to_owned()
        }
        fn name(&self) -> String {
            "Test Pressure Pen".to_owned()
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

    struct PressureEvent {
        x: f64,
        y: f64,
        pressure: f64,
        pressure_changed: bool,
        proximity: ProximityState,
        tip: TabletToolTipState,
        time_us: u64,
    }
    impl InputEventTrait<PressureBackend> for PressureEvent {
        fn time(&self) -> u64 {
            self.time_us
        }
        fn device(&self) -> PressureDev {
            PressureDev
        }
    }
    impl TabletToolEvent<PressureBackend> for PressureEvent {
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
            self.pressure_changed
        }
        fn slider_position(&self) -> f64 {
            0.0
        }
        fn slider_has_changed(&self) -> bool {
            false
        }
        fn tilt_x(&self) -> f64 {
            0.0
        }
        fn tilt_x_has_changed(&self) -> bool {
            false
        }
        fn tilt_y(&self) -> f64 {
            0.0
        }
        fn tilt_y_has_changed(&self) -> bool {
            false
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
            TabletToolDescriptor {
                tool_type: TabletToolType::Pen,
                hardware_serial: 99,
                hardware_id_wacom: 11,
                capabilities: TabletToolCapabilities::PRESSURE,
            }
        }
    }
    impl AbsolutePositionEvent<PressureBackend> for PressureEvent {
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
    impl TabletToolAxisEvent<PressureBackend> for PressureEvent {}
    impl TabletToolProximityEvent<PressureBackend> for PressureEvent {
        fn state(&self) -> ProximityState {
            self.proximity
        }
    }
    impl TabletToolTipEvent<PressureBackend> for PressureEvent {
        fn tip_state(&self) -> TabletToolTipState {
            self.tip
        }
    }
    impl TabletToolButtonEvent<PressureBackend> for PressureEvent {
        fn button(&self) -> u32 {
            0
        }
        fn seat_button_count(&self) -> u32 {
            0
        }
        fn button_state(&self) -> ButtonState {
            ButtonState::Released
        }
    }

    struct PressureBackend;
    impl InputBackend for PressureBackend {
        type Device = PressureDev;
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
        type TabletToolAxisEvent = PressureEvent;
        type TabletToolProximityEvent = PressureEvent;
        type TabletToolTipEvent = PressureEvent;
        type TabletToolButtonEvent = PressureEvent;
        type SwitchToggleEvent = UnusedEvent;
        type SpecialEvent = UnusedEvent;
    }

    #[derive(Debug, PartialEq, Eq)]
    enum ToolEvent {
        ProximityIn,
        ProximityOut,
        Motion,
        Pressure(u32),
        Down,
        Up,
        Frame,
    }

    #[derive(Default)]
    struct PressureClient {
        compositor: Option<WlCompositor>,
        shm: Option<WlShm>,
        wm_base: Option<XdgWmBase>,
        seat: Option<WlSeat>,
        tablet_manager: Option<ZwpTabletManagerV2>,
        tablet_seat: Option<ZwpTabletSeatV2>,
        tablets: Vec<ZwpTabletV2>,
        tools: Vec<ZwpTabletToolV2>,
        events: Vec<ToolEvent>,
    }

    impl Dispatch<WlRegistry, ()> for PressureClient {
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
                    "zwp_tablet_manager_v2" => {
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
    impl Dispatch<WlCompositor, ()> for PressureClient {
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
    impl Dispatch<WlSurface, ()> for PressureClient {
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
    impl Dispatch<WlShm, ()> for PressureClient {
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
    impl Dispatch<WlShmPool, ()> for PressureClient {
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
    impl Dispatch<WlBuffer, ()> for PressureClient {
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
    impl Dispatch<XdgWmBase, ()> for PressureClient {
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
    impl Dispatch<XdgSurface, ()> for PressureClient {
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
    impl Dispatch<XdgToplevel, ()> for PressureClient {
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
    impl Dispatch<WlSeat, ()> for PressureClient {
        fn event(
            _: &mut Self,
            _: &WlSeat,
            _: wayland_client::protocol::wl_seat::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ZwpTabletManagerV2, ()> for PressureClient {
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
    impl Dispatch<ZwpTabletSeatV2, ()> for PressureClient {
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
        wayland_client::event_created_child!(PressureClient, ZwpTabletSeatV2, [
            zwp_tablet_seat_v2::EVT_TABLET_ADDED_OPCODE => (ZwpTabletV2, ()),
            zwp_tablet_seat_v2::EVT_TOOL_ADDED_OPCODE => (ZwpTabletToolV2, ()),
            zwp_tablet_seat_v2::EVT_PAD_ADDED_OPCODE => (ZwpTabletPadV2, ()),
        ]);
    }
    impl Dispatch<ZwpTabletV2, ()> for PressureClient {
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
    impl Dispatch<ZwpTabletPadV2, ()> for PressureClient {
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
    impl Dispatch<ZwpTabletToolV2, ()> for PressureClient {
        fn event(
            state: &mut Self,
            _: &ZwpTabletToolV2,
            ev: zwp_tablet_tool_v2::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match ev {
                zwp_tablet_tool_v2::Event::ProximityIn { .. } => {
                    state.events.push(ToolEvent::ProximityIn);
                }
                zwp_tablet_tool_v2::Event::ProximityOut => {
                    state.events.push(ToolEvent::ProximityOut);
                }
                zwp_tablet_tool_v2::Event::Motion { .. } => {
                    state.events.push(ToolEvent::Motion);
                }
                zwp_tablet_tool_v2::Event::Pressure { pressure } => {
                    state.events.push(ToolEvent::Pressure(pressure));
                }
                zwp_tablet_tool_v2::Event::Down { .. } => {
                    state.events.push(ToolEvent::Down);
                }
                zwp_tablet_tool_v2::Event::Up => {
                    state.events.push(ToolEvent::Up);
                }
                zwp_tablet_tool_v2::Event::Frame { .. } => {
                    state.events.push(ToolEvent::Frame);
                }
                _ => {}
            }
        }
    }

    let pump = |display: &mut Display<KylverState>,
                state: &mut KylverState,
                conn: &Connection,
                eq: &mut wayland_client::EventQueue<PressureClient>,
                cli: &mut PressureClient| {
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
        "kylver-tablet-pressure-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("state");

    let (srv, cli_sock) = UnixStream::pair().expect("pair");
    let _ = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(cli_sock).expect("conn");
    let mut eq = conn.new_event_queue::<PressureClient>();
    let qh = eq.handle();
    let mut cli = PressureClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    let mgr = cli.tablet_manager.clone().expect("tablet_manager");
    let seat = cli.seat.clone().expect("seat");
    cli.tablet_seat = Some(mgr.get_tablet_seat(&seat, &qh, ()));
    let comp = cli.compositor.as_ref().expect("compositor");
    let wm = cli.wm_base.as_ref().expect("wm_base");
    let shm = cli.shm.clone().expect("shm");
    let surf = comp.create_surface(&qh, ());
    let xdg_s = wm.get_xdg_surface(&surf, &qh, ());
    let _top = xdg_s.get_toplevel(&qh, ());
    surf.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    let fd = memfd_create("kylver-tablet-pressure-buf", MemfdFlags::CLOEXEC).expect("memfd");
    let f = std::fs::File::from(fd);
    f.set_len(500 * 400 * 4).expect("set_len");
    let pool = shm.create_pool(f.as_fd(), 500 * 400 * 4, &qh, ());
    let _buf = pool.create_buffer(0, 500, 400, 500 * 4, ShmFormat::Argb8888, &qh, ());
    pool.destroy();
    surf.attach(Some(&_buf), 0, 0);
    surf.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    let win_id = *state.windows.keys().next().expect("mapped window");
    state.dispatch(Action::ToggleFloating { id: win_id });
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(50.0, 50.0, 500.0, 400.0),
    });
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }

    let mk = |pressure: f64,
              pressure_changed: bool,
              proximity: ProximityState,
              tip: TabletToolTipState,
              time_us: u64| PressureEvent {
        x: 200.0 / 1280.0,
        y: 200.0 / 720.0,
        pressure,
        pressure_changed,
        proximity,
        tip,
        time_us,
    };

    // 1. Tip down + non-zero pressure + tip up WITHOUT trailing pressure_has_changed(0):
    //    must emit `pressure(0)` before `up`.
    state.handle_input_event::<PressureBackend>(InputEvent::TabletToolProximity {
        event: mk(
            0.0,
            false,
            ProximityState::In,
            TabletToolTipState::Up,
            10_000,
        ),
    });
    state.handle_input_event::<PressureBackend>(InputEvent::TabletToolTip {
        event: mk(
            0.6,
            true,
            ProximityState::In,
            TabletToolTipState::Down,
            20_000,
        ),
    });
    state.handle_input_event::<PressureBackend>(InputEvent::TabletToolAxis {
        event: mk(
            0.8,
            true,
            ProximityState::In,
            TabletToolTipState::Down,
            30_000,
        ),
    });
    state.handle_input_event::<PressureBackend>(InputEvent::TabletToolTip {
        event: mk(
            0.0,
            false,
            ProximityState::In,
            TabletToolTipState::Up,
            40_000,
        ),
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    let up_idx = cli
        .events
        .iter()
        .position(|e| *e == ToolEvent::Up)
        .expect("must emit Up");
    let zero_pressure_indices: Vec<usize> = cli
        .events
        .iter()
        .enumerate()
        .filter_map(|(i, e)| (*e == ToolEvent::Pressure(0)).then_some(i))
        .collect();
    assert_eq!(
        zero_pressure_indices.len(),
        1,
        "tip-up after non-zero pressure must emit exactly one Pressure(0): {:?}",
        cli.events
    );
    assert!(
        zero_pressure_indices[0] < up_idx,
        "Pressure(0) must be emitted before Up: {:?}",
        cli.events
    );

    // 2. If pressure was already brought to 0 via an axis event before tip-up, tip-up must NOT
    //    emit a redundant second Pressure(0).
    cli.events.clear();
    state.handle_input_event::<PressureBackend>(InputEvent::TabletToolTip {
        event: mk(
            0.5,
            true,
            ProximityState::In,
            TabletToolTipState::Down,
            50_000,
        ),
    });
    state.handle_input_event::<PressureBackend>(InputEvent::TabletToolAxis {
        event: mk(
            0.0,
            true,
            ProximityState::In,
            TabletToolTipState::Down,
            60_000,
        ),
    });
    state.handle_input_event::<PressureBackend>(InputEvent::TabletToolTip {
        event: mk(
            0.0,
            false,
            ProximityState::In,
            TabletToolTipState::Up,
            70_000,
        ),
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    let zero_count = cli
        .events
        .iter()
        .filter(|e| **e == ToolEvent::Pressure(0))
        .count();
    assert_eq!(
        zero_count, 1,
        "tip-up after axis already sent Pressure(0) must not emit redundant Pressure(0): {:?}",
        cli.events
    );

    // 3. If pressure was never non-zero during the stroke, tip-up must emit no Pressure(0).
    cli.events.clear();
    state.handle_input_event::<PressureBackend>(InputEvent::TabletToolTip {
        event: mk(
            0.0,
            false,
            ProximityState::In,
            TabletToolTipState::Down,
            80_000,
        ),
    });
    state.handle_input_event::<PressureBackend>(InputEvent::TabletToolTip {
        event: mk(
            0.0,
            false,
            ProximityState::In,
            TabletToolTipState::Up,
            90_000,
        ),
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(
        !cli.events
            .iter()
            .any(|e| matches!(e, ToolEvent::Pressure(_))),
        "stroke without non-zero pressure must not synthesize Pressure(0): {:?}",
        cli.events
    );

    // 4. Residual non-zero pressure on tip-up itself is clamped to Pressure(0) before Up.
    cli.events.clear();
    state.handle_input_event::<PressureBackend>(InputEvent::TabletToolTip {
        event: mk(
            0.7,
            true,
            ProximityState::In,
            TabletToolTipState::Down,
            100_000,
        ),
    });
    state.handle_input_event::<PressureBackend>(InputEvent::TabletToolTip {
        event: mk(
            0.05,
            true,
            ProximityState::In,
            TabletToolTipState::Up,
            110_000,
        ),
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    let pressures: Vec<u32> = cli
        .events
        .iter()
        .filter_map(|e| match *e {
            ToolEvent::Pressure(p) => Some(p),
            _ => None,
        })
        .collect();
    assert_eq!(
        pressures.last().copied(),
        Some(0),
        "residual non-zero pressure on tip-up must be overridden with Pressure(0): {:?}",
        cli.events
    );

    // 5. ProximityOut clears tracked non-zero pressure so the next proximity session does not
    //    emit a spurious Pressure(0) on a zero-pressure stroke.
    state.handle_input_event::<PressureBackend>(InputEvent::TabletToolTip {
        event: mk(
            0.9,
            true,
            ProximityState::In,
            TabletToolTipState::Down,
            120_000,
        ),
    });
    state.handle_input_event::<PressureBackend>(InputEvent::TabletToolProximity {
        event: mk(
            0.0,
            false,
            ProximityState::Out,
            TabletToolTipState::Up,
            130_000,
        ),
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    cli.events.clear();

    state.handle_input_event::<PressureBackend>(InputEvent::TabletToolProximity {
        event: mk(
            0.0,
            false,
            ProximityState::In,
            TabletToolTipState::Up,
            140_000,
        ),
    });
    state.handle_input_event::<PressureBackend>(InputEvent::TabletToolTip {
        event: mk(
            0.0,
            false,
            ProximityState::In,
            TabletToolTipState::Down,
            150_000,
        ),
    });
    state.handle_input_event::<PressureBackend>(InputEvent::TabletToolTip {
        event: mk(
            0.0,
            false,
            ProximityState::In,
            TabletToolTipState::Up,
            160_000,
        ),
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(
        !cli.events
            .iter()
            .any(|e| matches!(e, ToolEvent::Pressure(_))),
        "ProximityOut must clear tracked pressure across proximity sessions: {:?}",
        cli.events
    );
}
