// SPDX-License-Identifier: MIT

use super::*;
use std::os::unix::net::UnixStream;

use wayland_client::{
    Connection, QueueHandle, WEnum,
    protocol::{
        wl_compositor::WlCompositor,
        wl_pointer::WlPointer,
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_surface::WlSurface,
        wl_touch::{self, WlTouch},
    },
};
use wayland_protocols::{
    wp::pointer_gestures::zv1::client::{
        zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1},
        zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
    },
    xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::XdgToplevel,
        xdg_wm_base::{self, XdgWmBase},
    },
};
use winit::event::TouchPhase;

use crate::state::ClientState;
#[derive(Default)]
struct TestClient {
    compositor: Option<WlCompositor>,
    wm_base: Option<XdgWmBase>,
    seat: Option<WlSeat>,
    pointer: Option<WlPointer>,
    touch: Option<WlTouch>,
    gestures: Option<ZwpPointerGesturesV1>,
    pinch: Option<ZwpPointerGesturePinchV1>,
    touch_downs: usize,
    touch_ups: usize,
    touch_frames: usize,
    pinch_begins: usize,
    pinch_scales: Vec<f64>,
    pinch_ends: Vec<i32>,
}

dispatch_event!(TestClient, WlRegistry, on_wl_registry);

impl TestClient {
    fn on_wl_registry(&mut self, reg: &WlRegistry, ev: wl_registry::Event, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_compositor" => {
                    self.compositor =
                        Some(reg.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                }
                "xdg_wm_base" => {
                    self.wm_base = Some(reg.bind::<XdgWmBase, _, _>(name, version.min(3), qh, ()));
                }
                "wl_seat" => {
                    self.seat = Some(reg.bind::<WlSeat, _, _>(name, version.min(9), qh, ()));
                }
                "zwp_pointer_gestures_v1" => {
                    self.gestures =
                        Some(reg.bind::<ZwpPointerGesturesV1, _, _>(name, version.min(3), qh, ()));
                }
                _ => {}
            }
        }
    }
}

wayland_client::delegate_noop!(TestClient: ignore WlCompositor);
wayland_client::delegate_noop!(TestClient: ignore WlSurface);
wayland_client::delegate_noop!(TestClient: ignore XdgToplevel);
wayland_client::delegate_noop!(TestClient: ignore WlPointer);
wayland_client::delegate_noop!(TestClient: ignore ZwpPointerGesturesV1);
dispatch_event!(TestClient, XdgWmBase, on_xdg_wm_base);

impl TestClient {
    fn on_xdg_wm_base(&mut self, wm: &XdgWmBase, ev: xdg_wm_base::Event, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

dispatch_event!(TestClient, XdgSurface, on_xdg_surface);

impl TestClient {
    fn on_xdg_surface(&mut self, xdg: &XdgSurface, ev: xdg_surface::Event, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = ev {
            xdg.ack_configure(serial);
        }
    }
}

dispatch_event!(TestClient, WlSeat, on_wl_seat);

impl TestClient {
    fn on_wl_seat(&mut self, seat: &WlSeat, ev: wl_seat::Event, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = ev
        {
            if caps.contains(wl_seat::Capability::Pointer) && self.pointer.is_none() {
                self.pointer = Some(seat.get_pointer(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Touch) && self.touch.is_none() {
                self.touch = Some(seat.get_touch(qh, ()));
            }
        }
    }
}

dispatch_event!(TestClient, WlTouch, on_wl_touch);

impl TestClient {
    fn on_wl_touch(&mut self, _: &WlTouch, ev: wl_touch::Event, _: &QueueHandle<Self>) {
        match ev {
            wl_touch::Event::Down { .. } => self.touch_downs += 1,
            wl_touch::Event::Up { .. } => self.touch_ups += 1,
            wl_touch::Event::Frame => self.touch_frames += 1,
            _ => {}
        }
    }
}

dispatch_event!(
    TestClient,
    ZwpPointerGesturePinchV1,
    on_zwp_pointer_gesture_pinch_v1
);

impl TestClient {
    fn on_zwp_pointer_gesture_pinch_v1(
        &mut self,
        _: &ZwpPointerGesturePinchV1,
        ev: zwp_pointer_gesture_pinch_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            zwp_pointer_gesture_pinch_v1::Event::Begin { .. } => self.pinch_begins += 1,
            zwp_pointer_gesture_pinch_v1::Event::Update { scale, .. } => {
                self.pinch_scales.push(scale);
            }
            zwp_pointer_gesture_pinch_v1::Event::End { cancelled, .. } => {
                self.pinch_ends.push(cancelled);
            }
            _ => {}
        }
    }
}

struct TouchConnection<'a> {
    display: &'a mut Display<KylverState>,
    conn: Connection,
    queue: wayland_client::EventQueue<TestClient>,
    cli: TestClient,
}

impl TouchConnection<'_> {
    fn pump(&mut self, state: &mut KylverState) {
        let Self {
            display,
            conn,
            queue,
            cli,
        } = self;
        for _ in 0..4 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            if let Some(g) = queue.prepare_read() {
                let _ = g.read();
            }
            let _ = queue.dispatch_pending(cli);
        }
    }
}

fn touch_state() -> (Display<KylverState>, KylverState) {
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-nested-touch-pinch-test".to_owned(),
        Size::new(1000, 600),
        true,
        None,
        None,
        None,
    )
    .expect("init state");
    state.headless_mode = true;
    (display, state)
}

fn position_touch_window(state: &mut KylverState) {
    let win_id = *state.windows.keys().next().expect("window id");
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(0.0, 0.0, 1000.0, 600.0),
    });
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
}

#[test]
fn nested_touch_and_pinch_honor_dpms_wake_lockscreen_and_wl_touch_framing() {
    let (mut display, mut state) = touch_state();
    let (srv, cli_sock) = UnixStream::pair().expect("pair");
    let _server_client = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(cli_sock).expect("conn");
    let queue = conn.new_event_queue::<TestClient>();
    let qh = queue.handle();
    let cli = TestClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    let mut client = TouchConnection {
        display: &mut display,
        conn,
        queue,
        cli,
    };
    client.pump(&mut state);
    let cli = &mut client.cli;
    let comp = cli.compositor.clone().expect("wl_compositor");
    let wm = cli.wm_base.clone().expect("xdg_wm_base");
    let ptr = cli.pointer.clone().expect("wl_pointer");
    let gest = cli.gestures.clone().expect("zwp_pointer_gestures_v1");
    cli.pinch = Some(gest.get_pinch_gesture(&ptr, &qh, ()));
    let surf = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surf, &qh, ());
    let _top = xdg.get_toplevel(&qh, ());
    surf.commit();
    client.pump(&mut state);
    position_touch_window(&mut state);

    let mut adapter = NestedInputAdapter::new(1000, 600, false);
    let mut input = PoweredInput::default();
    let t0 = Instant::now();

    // Focus pointer over the window so pinch gestures have a focused pointer surface.
    let move_ev = adapter.translate_cursor_moved(PhysicalPosition::new(500.0, 300.0), 1_000);
    let _ = input.apply(&mut state, move_ev, t0);
    client.pump(&mut state);
    check_touch_wake(&mut state, &mut input, &mut adapter, t0);
    client.pump(&mut state);
    assert_eq!(client.cli.touch_downs, 1);
    assert_eq!(client.cli.touch_ups, 1);
    assert!(client.cli.touch_frames >= 2);
    let mut pinch = PinchSequence {
        input: &mut input,
        adapter: &mut adapter,
        t0,
    };
    pinch.check_unlocked(&mut state, &mut client);
    pinch.check_focus_loss(&mut state, &mut client);
    pinch.check_wake(&mut state, &mut client);
    pinch.check_locked(&mut state, &mut client);
}

fn check_touch_wake(
    state: &mut KylverState,
    input: &mut PoweredInput,
    adapter: &mut NestedInputAdapter,
    t0: Instant,
) {
    // Turn DPMS off: TouchUp, TouchMotion, and GesturePinchUpdate must NOT wake DPMS
    // (preventing resting-finger jitter from waking a sleeping display), whereas TouchDown
    // MUST wake DPMS and deliver both wl_touch::down and wl_touch::frame.
    state.dispatch(Action::SetDpms(DpmsMode::Off));
    let _ = input.dpms.apply_mode(DpmsMode::Off, t0);
    for (non_wake_ev, offset_ms) in [
        (
            adapter.translate_touch_parts(
                1,
                TouchPhase::Ended,
                PhysicalPosition::new(500.0, 300.0),
                2_000,
            ),
            5,
        ),
        (
            adapter.translate_touch_parts(
                1,
                TouchPhase::Moved,
                PhysicalPosition::new(502.0, 301.0),
                2_100,
            ),
            6,
        ),
        (
            adapter.translate_pinch_gesture(0.05, TouchPhase::Moved, 2_200),
            7,
        ),
    ] {
        let outcome = input.apply(state, non_wake_ev, t0 + Duration::from_millis(offset_ms));
        assert!(!outcome.dpms_woken);
        assert!(!state.core.is_dpms_on());
    }

    let touch_down = adapter.translate_touch_parts(
        1,
        TouchPhase::Started,
        PhysicalPosition::new(500.0, 300.0),
        3_000,
    );
    let down_outcome = input.apply(state, touch_down, t0 + Duration::from_millis(10));
    assert!(down_outcome.dpms_woken);
    assert!(state.core.is_dpms_on());

    let touch_up = adapter.translate_touch_parts(
        1,
        TouchPhase::Ended,
        PhysicalPosition::new(500.0, 300.0),
        4_000,
    );
    let _ = input.apply(state, touch_up, t0 + Duration::from_millis(15));
}

struct PinchSequence<'a> {
    input: &'a mut PoweredInput,
    adapter: &'a mut NestedInputAdapter,
    t0: Instant,
}

impl PinchSequence<'_> {
    fn check_unlocked(&mut self, state: &mut KylverState, client: &mut TouchConnection<'_>) {
        // Unlocked PinchGesture forwards begin -> update(scale = 1.25) -> end(cancelled = 0).
        for ev in [
            self.adapter
                .translate_pinch_gesture(0.0, TouchPhase::Started, 5_000),
            self.adapter
                .translate_pinch_gesture(0.25, TouchPhase::Moved, 6_000),
            self.adapter
                .translate_pinch_gesture(0.0, TouchPhase::Ended, 7_000),
        ] {
            let _ = self
                .input
                .apply(state, ev, self.t0 + Duration::from_millis(20));
        }
        client.pump(state);
        assert_eq!(client.cli.pinch_begins, 1);
        assert_eq!(client.cli.pinch_scales.len(), 1);
        assert!(
            (client.cli.pinch_scales[0] - 1.25).abs() < 1e-4,
            "expected scale 1.25, got {}",
            client.cli.pinch_scales[0]
        );
        assert_eq!(client.cli.pinch_ends, vec![0]);
    }

    fn check_focus_loss(&mut self, state: &mut KylverState, client: &mut TouchConnection<'_>) {
        // Losing host window focus mid-pinch MUST cancel the active pinch cleanly
        // (`end(cancelled = 1)` delivered and gesture owner cleared so future pinches work).
        let _ = self.input.apply(
            state,
            self.adapter
                .translate_pinch_gesture(0.0, TouchPhase::Started, 7_500),
            self.t0 + Duration::from_millis(25),
        );
        let _ = self.input.apply(
            state,
            NestedEvent::FocusChanged(false),
            self.t0 + Duration::from_millis(26),
        );
        client.pump(state);
        assert_eq!(client.cli.pinch_begins, 2);
        assert_eq!(
            client.cli.pinch_ends,
            vec![0, 1],
            "FocusChanged(false) mid-pinch must emit end(cancelled = 1)"
        );
    }

    fn check_wake(&mut self, state: &mut KylverState, client: &mut TouchConnection<'_>) {
        // Verify GesturePinchBegin wakes DPMS while off and starts cleanly after prior cancel.
        state.dispatch(Action::SetDpms(DpmsMode::Off));
        let _ = self
            .input
            .dpms
            .apply_mode(DpmsMode::Off, self.t0 + Duration::from_millis(27));
        let pinch_wake_outcome = self.input.apply(
            state,
            self.adapter
                .translate_pinch_gesture(0.0, TouchPhase::Started, 7_700),
            self.t0 + Duration::from_millis(28),
        );
        assert!(pinch_wake_outcome.dpms_woken);
        assert!(state.core.is_dpms_on());
        let _ = self.input.apply(
            state,
            self.adapter
                .translate_pinch_gesture(0.0, TouchPhase::Ended, 7_800),
            self.t0 + Duration::from_millis(29),
        );
        client.pump(state);
        assert_eq!(client.cli.pinch_begins, 3);
        assert_eq!(client.cli.pinch_ends, vec![0, 1, 0]);
    }

    fn check_locked(&mut self, state: &mut KylverState, client: &mut TouchConnection<'_>) {
        // Locked session MUST suppress all pinch forwarding to pre-lock clients.
        state.dispatch(Action::LockSession);
        for ev in [
            self.adapter
                .translate_pinch_gesture(0.0, TouchPhase::Started, 8_000),
            self.adapter
                .translate_pinch_gesture(0.2, TouchPhase::Moved, 9_000),
            self.adapter
                .translate_pinch_gesture(0.0, TouchPhase::Ended, 10_000),
        ] {
            let _ = self
                .input
                .apply(state, ev, self.t0 + Duration::from_millis(30));
        }
        client.pump(state);
        assert_eq!(
            client.cli.pinch_begins, 3,
            "locked pinch must never reach client"
        );
    }
}
