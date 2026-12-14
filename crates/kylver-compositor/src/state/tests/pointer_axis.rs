use super::*;

#[test]
fn pointer_axis_wheel_emits_axis_value120_and_relative_direction_to_wayland_clients() {
    use rustix::fs::{MemfdFlags, memfd_create};
    use smithay::backend::input::{AxisRelativeDirection, Device, DeviceCapability, UnusedEvent};
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;
    use wayland_client::{
        Connection, Dispatch, QueueHandle, WEnum,
        protocol::{
            wl_buffer::{self, WlBuffer},
            wl_compositor::{self, WlCompositor},
            wl_pointer::{self, WlPointer},
            wl_registry::{self, WlRegistry},
            wl_seat::{self, WlSeat},
            wl_shm::{self, Format as ShmFormat, WlShm},
            wl_shm_pool::{self, WlShmPool},
            wl_surface::{self, WlSurface},
        },
    };
    use wayland_protocols::xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::{self, XdgWmBase},
    };

    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    struct WheelDevice;
    impl Device for WheelDevice {
        fn id(&self) -> String {
            "wheel-test".to_owned()
        }
        fn name(&self) -> String {
            "Wheel Test Mouse".to_owned()
        }
        fn has_capability(&self, cap: DeviceCapability) -> bool {
            cap == DeviceCapability::Pointer
        }
        fn usb_id(&self) -> Option<(u32, u32)> {
            None
        }
        fn syspath(&self) -> Option<PathBuf> {
            None
        }
    }

    struct WheelAxisEvent {
        time_us: u64,
        vert: Option<f64>,
        vert_v120: Option<f64>,
        horiz: Option<f64>,
        horiz_v120: Option<f64>,
        source: AxisSource,
    }
    impl Event<WheelBackend> for WheelAxisEvent {
        fn time(&self) -> u64 {
            self.time_us
        }
        fn device(&self) -> WheelDevice {
            WheelDevice
        }
    }
    impl PointerAxisEvent<WheelBackend> for WheelAxisEvent {
        fn amount(&self, axis: Axis) -> Option<f64> {
            match axis {
                Axis::Horizontal => self.horiz,
                Axis::Vertical => self.vert,
            }
        }
        fn amount_v120(&self, axis: Axis) -> Option<f64> {
            match axis {
                Axis::Horizontal => self.horiz_v120,
                Axis::Vertical => self.vert_v120,
            }
        }
        fn source(&self) -> AxisSource {
            self.source
        }
        fn relative_direction(&self, _axis: Axis) -> AxisRelativeDirection {
            AxisRelativeDirection::Identical
        }
    }

    struct WheelBackend;
    impl InputBackend for WheelBackend {
        type Device = WheelDevice;
        type KeyboardKeyEvent = UnusedEvent;
        type PointerAxisEvent = WheelAxisEvent;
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
        type TabletToolAxisEvent = UnusedEvent;
        type TabletToolProximityEvent = UnusedEvent;
        type TabletToolTipEvent = UnusedEvent;
        type TabletToolButtonEvent = UnusedEvent;
        type SwitchToggleEvent = UnusedEvent;
        type SpecialEvent = UnusedEvent;
    }

    #[derive(Default)]
    struct WheelClient {
        compositor: Option<WlCompositor>,
        shm: Option<WlShm>,
        wm_base: Option<XdgWmBase>,
        seat: Option<WlSeat>,
        pointer: Option<WlPointer>,
        axis_sources: Vec<wl_pointer::AxisSource>,
        axis_values: Vec<(wl_pointer::Axis, f64)>,
        axis_v120s: Vec<(wl_pointer::Axis, i32)>,
        axis_directions: Vec<(wl_pointer::Axis, wl_pointer::AxisRelativeDirection)>,
    }

    impl Dispatch<WlRegistry, ()> for WheelClient {
        fn event(
            state: &mut Self,
            registry: &WlRegistry,
            event: wl_registry::Event,
            _: &(),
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
                        state.compositor =
                            Some(registry.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                    }
                    "wl_shm" => {
                        state.shm =
                            Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                    }
                    "xdg_wm_base" => {
                        state.wm_base =
                            Some(registry.bind::<XdgWmBase, _, _>(name, version.min(3), qh, ()));
                    }
                    "wl_seat" => {
                        state.seat =
                            Some(registry.bind::<WlSeat, _, _>(name, version.min(9), qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<WlCompositor, ()> for WheelClient {
        fn event(
            _: &mut Self,
            _: &WlCompositor,
            _: wl_compositor::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlSurface, ()> for WheelClient {
        fn event(
            _: &mut Self,
            _: &WlSurface,
            _: wl_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlShm, ()> for WheelClient {
        fn event(
            _: &mut Self,
            _: &WlShm,
            _: wl_shm::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlShmPool, ()> for WheelClient {
        fn event(
            _: &mut Self,
            _: &WlShmPool,
            _: wl_shm_pool::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlBuffer, ()> for WheelClient {
        fn event(
            _: &mut Self,
            _: &WlBuffer,
            _: wl_buffer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<XdgWmBase, ()> for WheelClient {
        fn event(
            _: &mut Self,
            wm_base: &XdgWmBase,
            event: xdg_wm_base::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm_base.pong(serial);
            }
        }
    }
    impl Dispatch<XdgSurface, ()> for WheelClient {
        fn event(
            _: &mut Self,
            xdg: &XdgSurface,
            event: xdg_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                xdg.ack_configure(serial);
            }
        }
    }
    impl Dispatch<XdgToplevel, ()> for WheelClient {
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
    impl Dispatch<WlSeat, ()> for WheelClient {
        fn event(
            state: &mut Self,
            seat: &WlSeat,
            event: wl_seat::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_seat::Event::Capabilities {
                capabilities: WEnum::Value(caps),
            } = event
                && caps.contains(wl_seat::Capability::Pointer)
                && state.pointer.is_none()
            {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
        }
    }
    impl Dispatch<WlPointer, ()> for WheelClient {
        fn event(
            state: &mut Self,
            _: &WlPointer,
            event: wl_pointer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                wl_pointer::Event::AxisSource {
                    axis_source: WEnum::Value(src),
                } => state.axis_sources.push(src),
                wl_pointer::Event::Axis {
                    axis: WEnum::Value(axis),
                    value,
                    ..
                } => state.axis_values.push((axis, value)),
                wl_pointer::Event::AxisValue120 {
                    axis: WEnum::Value(axis),
                    value120,
                } => state.axis_v120s.push((axis, value120)),
                wl_pointer::Event::AxisRelativeDirection {
                    axis: WEnum::Value(axis),
                    direction: WEnum::Value(dir),
                } => state.axis_directions.push((axis, dir)),
                _ => {}
            }
        }
    }

    let mut display: Display<KylverState> = Display::new().expect("create Display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-state-wheel-v120-test".to_owned(),
        Size::new(1280, 720),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert client");

    let conn = Connection::from_socket(client_sock).expect("client connection");
    let mut eq = conn.new_event_queue::<WheelClient>();
    let qh = eq.handle();
    let mut cstate = WheelClient::default();
    let _reg = conn.display().get_registry(&qh, ());

    let pump = |display: &mut Display<KylverState>,
                state: &mut KylverState,
                conn: &Connection,
                eq: &mut wayland_client::EventQueue<WheelClient>,
                cstate: &mut WheelClient| {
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
    assert!(cstate.pointer.is_some(), "client must bind wl_pointer v9");

    let compositor = cstate.compositor.clone().expect("wl_compositor");
    let shm = cstate.shm.clone().expect("wl_shm");
    let wm_base = cstate.wm_base.clone().expect("xdg_wm_base");

    let memfd = memfd_create(c"kylver-wheel-test", MemfdFlags::CLOEXEC).expect("memfd_create");
    let file = std::fs::File::from(memfd);
    file.set_len(640 * 480 * 4).expect("set_len");
    let pool = shm.create_pool(file.as_fd(), 640 * 480 * 4, &qh, ());
    let buf = pool.create_buffer(0, 640, 480, 640 * 4, ShmFormat::Argb8888, &qh, ());

    let surf = compositor.create_surface(&qh, ());
    let xdg = wm_base.get_xdg_surface(&surf, &qh, ());
    let _toplevel = xdg.get_toplevel(&qh, ());
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

    // Move pointer onto the mapped window so `wl_pointer` enters it.
    state.apply_pointer_motion((200.0, 200.0).into(), 10);
    pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

    // Deliver a mouse wheel tick (both vertical +120 and horizontal -60 high-res v120).
    state.handle_input_event::<WheelBackend>(InputEvent::PointerAxis {
        event: WheelAxisEvent {
            time_us: 20_000,
            vert: Some(15.0),
            vert_v120: Some(120.0),
            horiz: Some(-7.5),
            horiz_v120: Some(-60.0),
            source: AxisSource::Wheel,
        },
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

    assert_eq!(cstate.axis_sources, vec![wl_pointer::AxisSource::Wheel]);
    assert!(
        cstate
            .axis_v120s
            .contains(&(wl_pointer::Axis::VerticalScroll, 120)),
        "expected vertical axis_value120=120, got {:?}",
        cstate.axis_v120s
    );
    assert!(
        cstate
            .axis_v120s
            .contains(&(wl_pointer::Axis::HorizontalScroll, -60)),
        "expected horizontal axis_value120=-60, got {:?}",
        cstate.axis_v120s
    );
    assert!(
        cstate
            .axis_values
            .iter()
            .any(|&(a, v)| a == wl_pointer::Axis::VerticalScroll && (v - 15.0).abs() < 1e-6),
        "expected vertical axis=15.0, got {:?}",
        cstate.axis_values
    );
    assert!(
        cstate.axis_directions.contains(&(
            wl_pointer::Axis::VerticalScroll,
            wl_pointer::AxisRelativeDirection::Identical
        )),
        "expected vertical axis_relative_direction, got {:?}",
        cstate.axis_directions
    );
}

#[test]
fn pointer_axis_applies_per_device_scroll_factor() {
    use rustix::fs::{MemfdFlags, memfd_create};
    use smithay::backend::input::{
        Axis, AxisRelativeDirection, AxisSource, Device, DeviceCapability,
        Event as InputEventTrait, InputBackend, PointerAxisEvent, UnusedEvent,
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
    use wayland_protocols::xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::{self, XdgWmBase},
    };

    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    struct ScaledDev;
    impl Device for ScaledDev {
        fn id(&self) -> String {
            "mouse-scaled".to_owned()
        }
        fn name(&self) -> String {
            "Scaled Mouse".to_owned()
        }
        fn has_capability(&self, cap: DeviceCapability) -> bool {
            cap == DeviceCapability::Pointer
        }
        fn usb_id(&self) -> Option<(u32, u32)> {
            None
        }
        fn syspath(&self) -> Option<std::path::PathBuf> {
            None
        }
    }

    struct ScaledAxisEvent;
    impl InputEventTrait<ScaledBackend> for ScaledAxisEvent {
        fn time(&self) -> u64 {
            20_000
        }
        fn device(&self) -> ScaledDev {
            ScaledDev
        }
    }
    impl PointerAxisEvent<ScaledBackend> for ScaledAxisEvent {
        fn amount(&self, axis: Axis) -> Option<f64> {
            match axis {
                Axis::Vertical => Some(15.0),
                Axis::Horizontal => None,
            }
        }
        fn amount_v120(&self, axis: Axis) -> Option<f64> {
            match axis {
                Axis::Vertical => Some(120.0),
                Axis::Horizontal => None,
            }
        }
        fn source(&self) -> AxisSource {
            AxisSource::Wheel
        }
        fn relative_direction(&self, _: Axis) -> AxisRelativeDirection {
            AxisRelativeDirection::Identical
        }
    }

    struct ScaledBackend;
    impl InputBackend for ScaledBackend {
        type Device = ScaledDev;
        type KeyboardKeyEvent = UnusedEvent;
        type PointerAxisEvent = ScaledAxisEvent;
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
        type TabletToolAxisEvent = UnusedEvent;
        type TabletToolProximityEvent = UnusedEvent;
        type TabletToolTipEvent = UnusedEvent;
        type TabletToolButtonEvent = UnusedEvent;
        type SwitchToggleEvent = UnusedEvent;
        type SpecialEvent = UnusedEvent;
    }

    #[derive(Default)]
    struct ScaledClient {
        compositor: Option<WlCompositor>,
        shm: Option<WlShm>,
        wm_base: Option<XdgWmBase>,
        seat: Option<WlSeat>,
        pointer: Option<WlPointer>,
        axis_values: Vec<(wl_pointer::Axis, f64)>,
        axis_v120s: Vec<(wl_pointer::Axis, i32)>,
    }
    impl Dispatch<WlRegistry, ()> for ScaledClient {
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
                            Some(reg.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()))
                    }
                    "wl_shm" => {
                        state.shm = Some(reg.bind::<WlShm, _, _>(name, version.min(1), qh, ()))
                    }
                    "xdg_wm_base" => {
                        state.wm_base =
                            Some(reg.bind::<XdgWmBase, _, _>(name, version.min(3), qh, ()))
                    }
                    "wl_seat" => {
                        state.seat = Some(reg.bind::<WlSeat, _, _>(name, version.min(9), qh, ()))
                    }
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<WlCompositor, ()> for ScaledClient {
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
    impl Dispatch<WlSurface, ()> for ScaledClient {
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
    impl Dispatch<WlShm, ()> for ScaledClient {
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
    impl Dispatch<WlShmPool, ()> for ScaledClient {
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
    impl Dispatch<WlBuffer, ()> for ScaledClient {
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
    impl Dispatch<XdgWmBase, ()> for ScaledClient {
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
    impl Dispatch<XdgSurface, ()> for ScaledClient {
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
    impl Dispatch<XdgToplevel, ()> for ScaledClient {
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
    impl Dispatch<WlSeat, ()> for ScaledClient {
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
    impl Dispatch<WlPointer, ()> for ScaledClient {
        fn event(
            state: &mut Self,
            _: &WlPointer,
            ev: wl_pointer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match ev {
                wl_pointer::Event::Axis {
                    axis: WEnum::Value(ax),
                    value,
                    ..
                } => {
                    state.axis_values.push((ax, value));
                }
                wl_pointer::Event::AxisValue120 {
                    axis: WEnum::Value(ax),
                    value120,
                } => {
                    state.axis_v120s.push((ax, value120));
                }
                _ => {}
            }
        }
    }

    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-scroll-factor-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    state.headless_mode = true;

    let (srv, sock) = UnixStream::pair().expect("pair");
    let _sc = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert");
    let conn = Connection::from_socket(sock).expect("conn");
    let mut eq = conn.new_event_queue::<ScaledClient>();
    let qh = eq.handle();
    let mut cli = ScaledClient::default();
    let _reg = conn.display().get_registry(&qh, ());

    let pump = |display: &mut Display<KylverState>,
                state: &mut KylverState,
                conn: &Connection,
                eq: &mut wayland_client::EventQueue<ScaledClient>,
                cli: &mut ScaledClient| {
        for _ in 0..4 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            if let Some(g) = eq.prepare_read() {
                let _ = g.read();
            }
            let _ = eq.dispatch_pending(cli);
        }
    };

    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    let memfd = memfd_create(c"scaled-win", MemfdFlags::CLOEXEC).expect("memfd");
    let file = std::fs::File::from(memfd);
    file.set_len(640 * 480 * 4).expect("set_len");
    let pool = cli
        .shm
        .as_ref()
        .expect("shm")
        .create_pool(file.as_fd(), 640 * 480 * 4, &qh, ());
    let buf = pool.create_buffer(0, 640, 480, 640 * 4, ShmFormat::Argb8888, &qh, ());
    let surf = cli
        .compositor
        .as_ref()
        .expect("comp")
        .create_surface(&qh, ());
    let xdg = cli
        .wm_base
        .as_ref()
        .expect("wm")
        .get_xdg_surface(&surf, &qh, ());
    let _tl = xdg.get_toplevel(&qh, ());
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    state.apply_pointer_motion((200.0, 200.0).into(), 10);
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    let mut factors = HashMap::new();
    factors.insert("mouse-scaled".to_owned(), 2.0);
    state.sync_device_registry_state(Vec::new(), factors, HashMap::new());

    state.handle_input_event::<ScaledBackend>(InputEvent::PointerAxis {
        event: ScaledAxisEvent,
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    assert!(
        cli.axis_values
            .iter()
            .any(|&(ax, v)| ax == wl_pointer::Axis::VerticalScroll && (v - 30.0).abs() < 0.01),
        "expected scaled axis value 30.0, got {:?}",
        cli.axis_values
    );
    assert!(
        cli.axis_v120s
            .contains(&(wl_pointer::Axis::VerticalScroll, 240)),
        "expected scaled v120=240, got {:?}",
        cli.axis_v120s
    );
}
