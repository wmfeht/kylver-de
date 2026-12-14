use super::*;

#[test]
fn pointer_gestures_v1_swipe_arbitration_pinch_hold_and_lock_isolation() {
    use rustix::fs::{MemfdFlags, memfd_create};
    use smithay::backend::input::{
        Device, DeviceCapability, Event as InputEventTrait, GestureBeginEvent, GestureEndEvent,
        GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent,
        GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
        GestureSwipeUpdateEvent, InputBackend, UnusedEvent,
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
    use wayland_protocols::wp::pointer_gestures::zv1::client::{
        zwp_pointer_gesture_hold_v1::{self, ZwpPointerGestureHoldV1},
        zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1},
        zwp_pointer_gesture_swipe_v1::{self, ZwpPointerGestureSwipeV1},
        zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
    };
    use wayland_protocols::xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::{self, XdgWmBase},
    };

    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    struct GestDev;
    impl Device for GestDev {
        fn id(&self) -> String {
            "touchpad0".to_owned()
        }
        fn name(&self) -> String {
            "Test Touchpad".to_owned()
        }
        fn has_capability(&self, cap: DeviceCapability) -> bool {
            cap == DeviceCapability::Gesture
        }
        fn usb_id(&self) -> Option<(u32, u32)> {
            None
        }
        fn syspath(&self) -> Option<std::path::PathBuf> {
            None
        }
    }

    struct MockBegin {
        fingers: u32,
        time_us: u64,
    }
    impl InputEventTrait<GestBackend> for MockBegin {
        fn time(&self) -> u64 {
            self.time_us
        }
        fn device(&self) -> GestDev {
            GestDev
        }
    }
    impl GestureBeginEvent<GestBackend> for MockBegin {
        fn fingers(&self) -> u32 {
            self.fingers
        }
    }
    impl GestureSwipeBeginEvent<GestBackend> for MockBegin {}
    impl GesturePinchBeginEvent<GestBackend> for MockBegin {}
    impl GestureHoldBeginEvent<GestBackend> for MockBegin {}

    struct MockSwipeUpdate {
        dx: f64,
        dy: f64,
        time_us: u64,
    }
    impl InputEventTrait<GestBackend> for MockSwipeUpdate {
        fn time(&self) -> u64 {
            self.time_us
        }
        fn device(&self) -> GestDev {
            GestDev
        }
    }
    impl GestureSwipeUpdateEvent<GestBackend> for MockSwipeUpdate {
        fn delta_x(&self) -> f64 {
            self.dx
        }
        fn delta_y(&self) -> f64 {
            self.dy
        }
    }

    struct MockPinchUpdate {
        dx: f64,
        dy: f64,
        scale: f64,
        rot: f64,
        time_us: u64,
    }
    impl InputEventTrait<GestBackend> for MockPinchUpdate {
        fn time(&self) -> u64 {
            self.time_us
        }
        fn device(&self) -> GestDev {
            GestDev
        }
    }
    impl GesturePinchUpdateEvent<GestBackend> for MockPinchUpdate {
        fn delta_x(&self) -> f64 {
            self.dx
        }
        fn delta_y(&self) -> f64 {
            self.dy
        }
        fn scale(&self) -> f64 {
            self.scale
        }
        fn rotation(&self) -> f64 {
            self.rot
        }
    }

    struct MockEnd {
        cancelled: bool,
        time_us: u64,
    }
    impl InputEventTrait<GestBackend> for MockEnd {
        fn time(&self) -> u64 {
            self.time_us
        }
        fn device(&self) -> GestDev {
            GestDev
        }
    }
    impl GestureEndEvent<GestBackend> for MockEnd {
        fn cancelled(&self) -> bool {
            self.cancelled
        }
    }
    impl GestureSwipeEndEvent<GestBackend> for MockEnd {}
    impl GesturePinchEndEvent<GestBackend> for MockEnd {}
    impl GestureHoldEndEvent<GestBackend> for MockEnd {}

    struct GestBackend;
    impl InputBackend for GestBackend {
        type Device = GestDev;
        type KeyboardKeyEvent = UnusedEvent;
        type PointerAxisEvent = UnusedEvent;
        type PointerButtonEvent = UnusedEvent;
        type PointerMotionEvent = UnusedEvent;
        type PointerMotionAbsoluteEvent = UnusedEvent;
        type GestureSwipeBeginEvent = MockBegin;
        type GestureSwipeUpdateEvent = MockSwipeUpdate;
        type GestureSwipeEndEvent = MockEnd;
        type GesturePinchBeginEvent = MockBegin;
        type GesturePinchUpdateEvent = MockPinchUpdate;
        type GesturePinchEndEvent = MockEnd;
        type GestureHoldBeginEvent = MockBegin;
        type GestureHoldEndEvent = MockEnd;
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
    struct GestClient {
        compositor: Option<WlCompositor>,
        shm: Option<WlShm>,
        wm_base: Option<XdgWmBase>,
        seat: Option<WlSeat>,
        pointer: Option<WlPointer>,
        gestures: Option<ZwpPointerGesturesV1>,
        swipe: Option<ZwpPointerGestureSwipeV1>,
        pinch: Option<ZwpPointerGesturePinchV1>,
        hold: Option<ZwpPointerGestureHoldV1>,
        swipe_begins: Vec<u32>,
        swipe_updates: Vec<(f64, f64)>,
        swipe_ends: Vec<i32>,
        pinch_begins: Vec<u32>,
        pinch_updates: Vec<(f64, f64)>,
        pinch_ends: Vec<i32>,
        hold_begins: Vec<u32>,
        hold_ends: Vec<i32>,
    }

    impl Dispatch<WlRegistry, ()> for GestClient {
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
                    "zwp_pointer_gestures_v1" => {
                        state.gestures = Some(reg.bind::<ZwpPointerGesturesV1, _, _>(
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
    impl Dispatch<WlCompositor, ()> for GestClient {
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
    impl Dispatch<WlSurface, ()> for GestClient {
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
    impl Dispatch<WlShm, ()> for GestClient {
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
    impl Dispatch<WlShmPool, ()> for GestClient {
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
    impl Dispatch<WlBuffer, ()> for GestClient {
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
    impl Dispatch<XdgWmBase, ()> for GestClient {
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
    impl Dispatch<XdgSurface, ()> for GestClient {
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
    impl Dispatch<XdgToplevel, ()> for GestClient {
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
    impl Dispatch<WlSeat, ()> for GestClient {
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
    impl Dispatch<WlPointer, ()> for GestClient {
        fn event(
            _: &mut Self,
            _: &WlPointer,
            _: wl_pointer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ZwpPointerGesturesV1, ()> for GestClient {
        fn event(
            _: &mut Self,
            _: &ZwpPointerGesturesV1,
            _: wayland_protocols::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ZwpPointerGestureSwipeV1, ()> for GestClient {
        fn event(
            state: &mut Self,
            _: &ZwpPointerGestureSwipeV1,
            ev: zwp_pointer_gesture_swipe_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match ev {
                zwp_pointer_gesture_swipe_v1::Event::Begin { fingers, .. } => {
                    state.swipe_begins.push(fingers);
                }
                zwp_pointer_gesture_swipe_v1::Event::Update { dx, dy, .. } => {
                    state.swipe_updates.push((dx, dy));
                }
                zwp_pointer_gesture_swipe_v1::Event::End { cancelled, .. } => {
                    state.swipe_ends.push(cancelled);
                }
                _ => {}
            }
        }
    }
    impl Dispatch<ZwpPointerGesturePinchV1, ()> for GestClient {
        fn event(
            state: &mut Self,
            _: &ZwpPointerGesturePinchV1,
            ev: zwp_pointer_gesture_pinch_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match ev {
                zwp_pointer_gesture_pinch_v1::Event::Begin { fingers, .. } => {
                    state.pinch_begins.push(fingers);
                }
                zwp_pointer_gesture_pinch_v1::Event::Update {
                    scale, rotation, ..
                } => {
                    state.pinch_updates.push((scale, rotation));
                }
                zwp_pointer_gesture_pinch_v1::Event::End { cancelled, .. } => {
                    state.pinch_ends.push(cancelled);
                }
                _ => {}
            }
        }
    }
    impl Dispatch<ZwpPointerGestureHoldV1, ()> for GestClient {
        fn event(
            state: &mut Self,
            _: &ZwpPointerGestureHoldV1,
            ev: zwp_pointer_gesture_hold_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match ev {
                zwp_pointer_gesture_hold_v1::Event::Begin { fingers, .. } => {
                    state.hold_begins.push(fingers);
                }
                zwp_pointer_gesture_hold_v1::Event::End { cancelled, .. } => {
                    state.hold_ends.push(cancelled);
                }
                _ => {}
            }
        }
    }

    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-gestures-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    state.headless_mode = true;

    let (srv, cli_sock) = UnixStream::pair().expect("pair");
    let _server_client = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(cli_sock).expect("conn");
    let mut eq = conn.new_event_queue::<GestClient>();
    let qh = eq.handle();
    let mut cli = GestClient::default();
    let _reg = conn.display().get_registry(&qh, ());

    let pump = |display: &mut Display<KylverState>,
                state: &mut KylverState,
                conn: &Connection,
                eq: &mut wayland_client::EventQueue<GestClient>,
                cli: &mut GestClient| {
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
    let ptr = cli.pointer.clone().expect("wl_pointer");
    let gest = cli.gestures.clone().expect("zwp_pointer_gestures_v1");
    cli.swipe = Some(gest.get_swipe_gesture(&ptr, &qh, ()));
    cli.pinch = Some(gest.get_pinch_gesture(&ptr, &qh, ()));
    cli.hold = Some(gest.get_hold_gesture(&ptr, &qh, ()));

    let memfd = memfd_create(c"gest-win", MemfdFlags::CLOEXEC).expect("memfd");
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

    // 1. Default 3-finger swipe is compositor-owned (NOT forwarded to client).
    state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeBegin {
        event: MockBegin {
            fingers: 3,
            time_us: 10_000,
        },
    });
    assert_eq!(
        state.active_gesture_owner,
        Some(ActiveGestureOwner::CompositorWorkspace)
    );
    state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeUpdate {
        event: MockSwipeUpdate {
            dx: 12.0,
            dy: 0.0,
            time_us: 20_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeEnd {
        event: MockEnd {
            cancelled: false,
            time_us: 30_000,
        },
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(
        cli.swipe_begins.is_empty(),
        "3-finger compositor swipe must not leak to client"
    );

    // 2. Default 4-finger swipe up opens overview (compositor-owned), swipe down closes it.
    state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeBegin {
        event: MockBegin {
            fingers: 4,
            time_us: 40_000,
        },
    });
    assert_eq!(
        state.active_gesture_owner,
        Some(ActiveGestureOwner::CompositorOverview)
    );
    state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeUpdate {
        event: MockSwipeUpdate {
            dx: 0.0,
            dy: -60.0,
            time_us: 50_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeEnd {
        event: MockEnd {
            cancelled: false,
            time_us: 60_000,
        },
    });
    assert!(
        state.core.is_overview_active(),
        "4-finger swipe up must open overview"
    );
    state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeBegin {
        event: MockBegin {
            fingers: 4,
            time_us: 70_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeUpdate {
        event: MockSwipeUpdate {
            dx: 0.0,
            dy: 60.0,
            time_us: 80_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeEnd {
        event: MockEnd {
            cancelled: false,
            time_us: 90_000,
        },
    });
    assert!(
        !state.core.is_overview_active(),
        "4-finger swipe down must close overview"
    );
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(cli.swipe_begins.is_empty());

    // 3. Disabling workspace_swipe_fingers (0) forwards 3-finger swipes to the client.
    state
        .update_input_override(|cfg| {
            cfg.gestures
                .get_or_insert_with(Default::default)
                .workspace_swipe_fingers = Some(0);
        })
        .expect("update gestures");
    state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeBegin {
        event: MockBegin {
            fingers: 3,
            time_us: 100_000,
        },
    });
    assert_eq!(
        state.active_gesture_owner,
        Some(ActiveGestureOwner::ClientSwipe)
    );
    state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeUpdate {
        event: MockSwipeUpdate {
            dx: 5.5,
            dy: -2.0,
            time_us: 110_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeEnd {
        event: MockEnd {
            cancelled: false,
            time_us: 120_000,
        },
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert_eq!(cli.swipe_begins, vec![3]);
    assert_eq!(cli.swipe_updates.len(), 1);
    assert_eq!(cli.swipe_ends, vec![0]);

    // 4. Pinch & hold forward to client when pinch_to_client = true.
    state.handle_input_event::<GestBackend>(InputEvent::GesturePinchBegin {
        event: MockBegin {
            fingers: 2,
            time_us: 130_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GesturePinchUpdate {
        event: MockPinchUpdate {
            dx: 1.0,
            dy: 2.0,
            scale: 1.5,
            rot: 15.0,
            time_us: 140_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GesturePinchEnd {
        event: MockEnd {
            cancelled: false,
            time_us: 150_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GestureHoldBegin {
        event: MockBegin {
            fingers: 3,
            time_us: 160_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GestureHoldEnd {
        event: MockEnd {
            cancelled: false,
            time_us: 170_000,
        },
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert_eq!(cli.pinch_begins, vec![2]);
    assert_eq!(cli.pinch_updates.len(), 1);
    assert_eq!(cli.pinch_ends, vec![0]);
    assert_eq!(cli.hold_begins, vec![3]);
    assert_eq!(cli.hold_ends, vec![0]);

    // 5. Disabling pinch_to_client suppresses pinch & hold delivery.
    cli.pinch_begins.clear();
    cli.hold_begins.clear();
    state
        .update_input_override(|cfg| {
            cfg.gestures
                .get_or_insert_with(Default::default)
                .pinch_to_client = Some(false);
        })
        .expect("disable pinch");
    state.handle_input_event::<GestBackend>(InputEvent::GesturePinchBegin {
        event: MockBegin {
            fingers: 2,
            time_us: 180_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GesturePinchEnd {
        event: MockEnd {
            cancelled: false,
            time_us: 190_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GestureHoldBegin {
        event: MockBegin {
            fingers: 2,
            time_us: 200_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GestureHoldEnd {
        event: MockEnd {
            cancelled: false,
            time_us: 210_000,
        },
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(cli.pinch_begins.is_empty());
    assert!(cli.hold_begins.is_empty());

    // 6. Lock-screen isolation: re-enable pinch_to_client and lock; ZERO gestures may fire.
    state
        .update_input_override(|cfg| {
            cfg.gestures
                .get_or_insert_with(Default::default)
                .pinch_to_client = Some(true);
        })
        .expect("enable pinch");
    cli.swipe_begins.clear();
    cli.pinch_begins.clear();
    cli.hold_begins.clear();
    state.dispatch(Action::LockSession);
    state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeBegin {
        event: MockBegin {
            fingers: 4,
            time_us: 220_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeUpdate {
        event: MockSwipeUpdate {
            dx: 0.0,
            dy: -80.0,
            time_us: 230_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeEnd {
        event: MockEnd {
            cancelled: false,
            time_us: 240_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeBegin {
        event: MockBegin {
            fingers: 3,
            time_us: 250_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GestureSwipeEnd {
        event: MockEnd {
            cancelled: false,
            time_us: 260_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GesturePinchBegin {
        event: MockBegin {
            fingers: 2,
            time_us: 270_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GesturePinchEnd {
        event: MockEnd {
            cancelled: false,
            time_us: 280_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GestureHoldBegin {
        event: MockBegin {
            fingers: 2,
            time_us: 290_000,
        },
    });
    state.handle_input_event::<GestBackend>(InputEvent::GestureHoldEnd {
        event: MockEnd {
            cancelled: false,
            time_us: 300_000,
        },
    });
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    assert!(
        !state.core.is_overview_active(),
        "4-finger swipe must not open overview while locked"
    );
    assert!(cli.swipe_begins.is_empty());
    assert!(cli.pinch_begins.is_empty());
    assert!(cli.hold_begins.is_empty());
}
