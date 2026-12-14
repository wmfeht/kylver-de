use super::*;

#[test]
fn wl_touch_hit_testing_forwarding_serial_recording_and_lock_isolation() {
    use rustix::fs::{MemfdFlags, memfd_create};
    use smithay::backend::input::{
        AbsolutePositionEvent, Device, DeviceCapability, Event as InputEventTrait, InputBackend,
        TouchDownEvent, TouchEvent, TouchFrameEvent, TouchMotionEvent, TouchSlot, TouchUpEvent,
        UnusedEvent,
    };
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;
    use wayland_client::protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::{Format as ShmFormat, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
        wl_touch::{self, WlTouch},
    };
    use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
    use wayland_protocols::xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::{self, XdgWmBase},
    };

    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    struct TouchDev(String);
    impl Device for TouchDev {
        fn id(&self) -> String {
            self.0.clone()
        }
        fn name(&self) -> String {
            "Test Touchscreen".to_owned()
        }
        fn has_capability(&self, cap: DeviceCapability) -> bool {
            cap == DeviceCapability::Touch
        }
        fn usb_id(&self) -> Option<(u32, u32)> {
            None
        }
        fn syspath(&self) -> Option<std::path::PathBuf> {
            None
        }
    }

    struct MockTouchPos {
        dev: TouchDev,
        slot: TouchSlot,
        x: f64,
        y: f64,
        time_us: u64,
    }
    impl InputEventTrait<TouchTestBackend> for MockTouchPos {
        fn time(&self) -> u64 {
            self.time_us
        }
        fn device(&self) -> TouchDev {
            self.dev.clone()
        }
    }
    impl TouchEvent<TouchTestBackend> for MockTouchPos {
        fn slot(&self) -> TouchSlot {
            self.slot
        }
    }
    impl AbsolutePositionEvent<TouchTestBackend> for MockTouchPos {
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
    impl TouchDownEvent<TouchTestBackend> for MockTouchPos {}
    impl TouchMotionEvent<TouchTestBackend> for MockTouchPos {}

    struct MockTouchUp {
        dev: TouchDev,
        slot: TouchSlot,
        time_us: u64,
    }
    impl InputEventTrait<TouchTestBackend> for MockTouchUp {
        fn time(&self) -> u64 {
            self.time_us
        }
        fn device(&self) -> TouchDev {
            self.dev.clone()
        }
    }
    impl TouchEvent<TouchTestBackend> for MockTouchUp {
        fn slot(&self) -> TouchSlot {
            self.slot
        }
    }
    impl TouchUpEvent<TouchTestBackend> for MockTouchUp {}

    struct MockTouchFrame {
        dev: TouchDev,
        time_us: u64,
    }
    impl InputEventTrait<TouchTestBackend> for MockTouchFrame {
        fn time(&self) -> u64 {
            self.time_us
        }
        fn device(&self) -> TouchDev {
            self.dev.clone()
        }
    }
    impl TouchFrameEvent<TouchTestBackend> for MockTouchFrame {}

    struct TouchTestBackend;
    impl InputBackend for TouchTestBackend {
        type Device = TouchDev;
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
        type TouchDownEvent = MockTouchPos;
        type TouchUpEvent = MockTouchUp;
        type TouchMotionEvent = MockTouchPos;
        type TouchCancelEvent = UnusedEvent;
        type TouchFrameEvent = MockTouchFrame;
        type TabletToolAxisEvent = UnusedEvent;
        type TabletToolProximityEvent = UnusedEvent;
        type TabletToolTipEvent = UnusedEvent;
        type TabletToolButtonEvent = UnusedEvent;
        type SwitchToggleEvent = UnusedEvent;
        type SpecialEvent = UnusedEvent;
    }

    #[derive(Default)]
    struct TouchClient {
        compositor: Option<WlCompositor>,
        shm: Option<WlShm>,
        wm_base: Option<XdgWmBase>,
        seat: Option<WlSeat>,
        touch: Option<WlTouch>,
        downs: Vec<(u32, i32, f64, f64)>,
        motions: Vec<(i32, f64, f64)>,
        ups: Vec<i32>,
        frames: usize,
        cancels: usize,
    }

    impl Dispatch<WlRegistry, ()> for TouchClient {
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
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<WlCompositor, ()> for TouchClient {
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
    impl Dispatch<WlSurface, ()> for TouchClient {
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
    impl Dispatch<WlShm, ()> for TouchClient {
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
    impl Dispatch<WlShmPool, ()> for TouchClient {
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
    impl Dispatch<WlBuffer, ()> for TouchClient {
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
    impl Dispatch<XdgWmBase, ()> for TouchClient {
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
    impl Dispatch<XdgSurface, ()> for TouchClient {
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
    impl Dispatch<XdgToplevel, ()> for TouchClient {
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
    impl Dispatch<WlSeat, ()> for TouchClient {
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
                && caps.contains(wl_seat::Capability::Touch)
                && state.touch.is_none()
            {
                state.touch = Some(seat.get_touch(qh, ()));
            }
        }
    }
    impl Dispatch<WlTouch, ()> for TouchClient {
        fn event(
            state: &mut Self,
            _: &WlTouch,
            ev: wl_touch::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match ev {
                wl_touch::Event::Down {
                    serial, id, x, y, ..
                } => {
                    state.downs.push((serial, id, x, y));
                }
                wl_touch::Event::Motion { id, x, y, .. } => {
                    state.motions.push((id, x, y));
                }
                wl_touch::Event::Up { id, .. } => {
                    state.ups.push(id);
                }
                wl_touch::Event::Frame => {
                    state.frames += 1;
                }
                wl_touch::Event::Cancel => {
                    state.cancels += 1;
                }
                _ => {}
            }
        }
    }

    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-touch-test".to_owned(),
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
                    eq_a: &mut wayland_client::EventQueue<TouchClient>,
                    cli_a: &mut TouchClient,
                    conn_b: &Connection,
                    eq_b: &mut wayland_client::EventQueue<TouchClient>,
                    cli_b: &mut TouchClient| {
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

    let (srv_a, cli_sock_a) = UnixStream::pair().expect("pair A");
    let server_client_a = display
        .handle()
        .insert_client(srv_a, Arc::new(ClientState::default()))
        .expect("insert A");
    let conn_a = Connection::from_socket(cli_sock_a).expect("conn A");
    let mut eq_a = conn_a.new_event_queue::<TouchClient>();
    let qh_a = eq_a.handle();
    let mut cli_a = TouchClient::default();
    let _reg_a = conn_a.display().get_registry(&qh_a, ());

    let (srv_b, cli_sock_b) = UnixStream::pair().expect("pair B");
    let server_client_b = display
        .handle()
        .insert_client(srv_b, Arc::new(ClientState::default()))
        .expect("insert B");
    let conn_b = Connection::from_socket(cli_sock_b).expect("conn B");
    let mut eq_b = conn_b.new_event_queue::<TouchClient>();
    let qh_b = eq_b.handle();
    let mut cli_b = TouchClient::default();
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
    assert!(cli_a.touch.is_some(), "wl_seat must advertise Touch");
    assert!(cli_b.touch.is_some());

    // Map Client A's window at (100, 100, 400, 300) and Client B's at (700, 100, 400, 300).
    let make_window = |cli: &TouchClient, qh: &QueueHandle<TouchClient>, name: &std::ffi::CStr| {
        let memfd = memfd_create(name, MemfdFlags::CLOEXEC).expect("memfd");
        let file = std::fs::File::from(memfd);
        file.set_len(400 * 300 * 4).expect("set_len");
        let pool = cli
            .shm
            .as_ref()
            .expect("shm")
            .create_pool(file.as_fd(), 400 * 300 * 4, qh, ());
        let buf = pool.create_buffer(0, 400, 300, 400 * 4, ShmFormat::Argb8888, qh, ());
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
    let _win_a_objs = make_window(&cli_a, &qh_a, c"touch-a");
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

    let _win_b_objs = make_window(&cli_b, &qh_b, c"touch-b");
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
        rect: Rect::new(100.0, 100.0, 400.0, 300.0),
    });
    state.dispatch(Action::SetFloatingRect {
        id: win_b,
        rect: Rect::new(700.0, 100.0, 400.0, 300.0),
    });
    state.dispatch(Action::FocusWindow { id: win_b });
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
    assert_eq!(state.core.focused_window(), Some(win_b));

    // Map touch device explicitly to kylver-0.
    let mut mapped_outputs = HashMap::new();
    mapped_outputs.insert("touch0".to_owned(), "kylver-0".to_owned());
    state.sync_device_registry_state(Vec::new(), HashMap::new(), mapped_outputs);

    let dev = TouchDev("touch0".to_owned());
    let slot = TouchSlot::from(Some(0));
    // Normalized (250/1280, 250/720) lands inside Client A's window (100..500, 100..400).
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchDown {
        event: MockTouchPos {
            dev: dev.clone(),
            slot,
            x: 250.0 / 1280.0,
            y: 250.0 / 720.0,
            time_us: 10_000,
        },
    });
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchFrame {
        event: MockTouchFrame {
            dev: dev.clone(),
            time_us: 10_000,
        },
    });
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchMotion {
        event: MockTouchPos {
            dev: dev.clone(),
            slot,
            x: 270.0 / 1280.0,
            y: 260.0 / 720.0,
            time_us: 20_000,
        },
    });
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchUp {
        event: MockTouchUp {
            dev: dev.clone(),
            slot,
            time_us: 30_000,
        },
    });
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchFrame {
        event: MockTouchFrame {
            dev: dev.clone(),
            time_us: 30_000,
        },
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

    assert_eq!(cli_a.downs.len(), 1, "Client A must receive wl_touch::down");
    assert_eq!(
        cli_a.motions.len(),
        1,
        "Client A must receive wl_touch::motion"
    );
    assert_eq!(cli_a.ups.len(), 1, "Client A must receive wl_touch::up");
    assert!(cli_a.frames >= 2);
    assert!(
        cli_b.downs.is_empty(),
        "Client B must not receive Client A touch"
    );
    assert_eq!(
        state.core.focused_window(),
        Some(win_a),
        "TouchDown must focus tapped window"
    );

    // Verify xdg_activation_v1 serial was recorded ONLY for Client A (not Client B).
    let touch_serial = Serial::from(cli_a.downs[0].0);
    assert!(
        state.is_recent_input_serial(touch_serial, &server_client_a.id(), Instant::now()),
        "TouchDown serial must validate for receiving Client A"
    );
    assert!(
        !state.is_recent_input_serial(touch_serial, &server_client_b.id(), Instant::now()),
        "TouchDown serial must NOT validate for non-receiving Client B"
    );

    // Regression 1a: tapping empty desktop (10, 10) must NOT install an un-releasable
    // Smithay TouchDownGrab that bricks subsequent window touches.
    cli_a.downs.clear();
    cli_a.motions.clear();
    cli_a.ups.clear();
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchDown {
        event: MockTouchPos {
            dev: dev.clone(),
            slot,
            x: 10.0 / 1280.0,
            y: 10.0 / 720.0,
            time_us: 32_000,
        },
    });
    assert!(
        !state.touch.is_grabbed(),
        "empty-desktop touch must NOT install a Smithay TouchDownGrab"
    );
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchUp {
        event: MockTouchUp {
            dev: dev.clone(),
            slot,
            time_us: 33_000,
        },
    });
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchFrame {
        event: MockTouchFrame {
            dev: dev.clone(),
            time_us: 33_000,
        },
    });
    // Subsequent tap on Client A must succeed cleanly!
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchDown {
        event: MockTouchPos {
            dev: dev.clone(),
            slot,
            x: 250.0 / 1280.0,
            y: 250.0 / 720.0,
            time_us: 34_000,
        },
    });
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchFrame {
        event: MockTouchFrame {
            dev: dev.clone(),
            time_us: 34_000,
        },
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
        cli_a.downs.len(),
        1,
        "Client A must receive touch after an empty-desktop tap"
    );

    // Regression 2a: secondary finger landing over Client B while finger 0 holds Client A
    // must stay bound to Client A (no focus steal, no serial for Client B, serial for Client A).
    let slot1 = TouchSlot::from(Some(1));
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchDown {
        event: MockTouchPos {
            dev: dev.clone(),
            slot: slot1,
            x: 800.0 / 1280.0,
            y: 250.0 / 720.0,
            time_us: 35_000,
        },
    });
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchFrame {
        event: MockTouchFrame {
            dev: dev.clone(),
            time_us: 35_000,
        },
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
        state.core.focused_window(),
        Some(win_a),
        "secondary finger over Client B must not steal focus mid-touch"
    );
    assert_eq!(
        cli_a.downs.len(),
        2,
        "Client A must receive secondary finger"
    );
    assert!(
        cli_b.downs.is_empty(),
        "Client B must receive zero touch events"
    );
    let second_serial = Serial::from(cli_a.downs[1].0);
    assert!(
        state.is_recent_input_serial(second_serial, &server_client_a.id(), Instant::now()),
        "secondary finger serial must validate for actual receiving Client A"
    );
    assert!(
        !state.is_recent_input_serial(second_serial, &server_client_b.id(), Instant::now()),
        "secondary finger serial must NOT validate for Client B"
    );

    // Release both fingers with TouchUp right before lock (WITHOUT sending TouchFrame yet).
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchUp {
        event: MockTouchUp {
            dev: dev.clone(),
            slot: slot1,
            time_us: 36_000,
        },
    });
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchUp {
        event: MockTouchUp {
            dev: dev.clone(),
            slot,
            time_us: 36_500,
        },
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

    // Regression 1b & Lock-screen isolation: engage session lock immediately after TouchUp,
    // then deliver TouchFrame + TouchDown/Motion/Up/Frame while locked -> ZERO frames or
    // touch events may leak to background Client A.
    cli_a.downs.clear();
    cli_a.motions.clear();
    cli_a.ups.clear();
    cli_a.frames = 0;
    state.dispatch(Action::LockSession);
    assert!(state.core.is_locked());
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchFrame {
        event: MockTouchFrame {
            dev: dev.clone(),
            time_us: 37_000,
        },
    });
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchDown {
        event: MockTouchPos {
            dev: dev.clone(),
            slot,
            x: 250.0 / 1280.0,
            y: 250.0 / 720.0,
            time_us: 40_000,
        },
    });
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchMotion {
        event: MockTouchPos {
            dev: dev.clone(),
            slot,
            x: 260.0 / 1280.0,
            y: 260.0 / 720.0,
            time_us: 50_000,
        },
    });
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchUp {
        event: MockTouchUp {
            dev: dev.clone(),
            slot,
            time_us: 60_000,
        },
    });
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchFrame {
        event: MockTouchFrame {
            dev: dev.clone(),
            time_us: 60_000,
        },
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
        cli_a.downs.is_empty()
            && cli_a.motions.is_empty()
            && cli_a.ups.is_empty()
            && cli_a.frames == 0,
        "ZERO touch or frame events may leak to background clients while locked (frames={})",
        cli_a.frames
    );

    // Regression 3: overview isolation — touch in overview closes/selects overview and NEVER
    // forwards wl_touch::down to background windows.
    state.dispatch(Action::SessionUnlocked);
    assert!(!state.core.is_locked());
    state.dispatch(Action::OpenOverview);
    assert!(state.core.is_overview_active());
    cli_a.downs.clear();
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchDown {
        event: MockTouchPos {
            dev: dev.clone(),
            slot,
            x: 250.0 / 1280.0,
            y: 250.0 / 720.0,
            time_us: 70_000,
        },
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
        !state.core.is_overview_active(),
        "tap in overview must exit/select overview"
    );
    assert!(
        cli_a.downs.is_empty(),
        "tap in overview must NOT forward wl_touch::down to background window"
    );

    // Regression 2b: destroying a touched toplevel mid-touch prunes active_touch_points and
    // unsets Smithay's touch grab so subsequent touches work cleanly.
    state.handle_input_event::<TouchTestBackend>(InputEvent::TouchDown {
        event: MockTouchPos {
            dev,
            slot,
            x: 250.0 / 1280.0,
            y: 250.0 / 720.0,
            time_us: 80_000,
        },
    });
    assert!(!state.active_touch_points.is_empty());
    assert!(state.touch.is_grabbed());
    _win_a_objs.5.destroy();
    _win_a_objs.4.destroy();
    _win_a_objs.3.destroy();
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
        state.active_touch_points.is_empty(),
        "destroying touched toplevel must prune active_touch_points"
    );
    assert!(
        !state.touch.is_grabbed(),
        "destroying touched toplevel must unset Smithay touch grab"
    );
}
