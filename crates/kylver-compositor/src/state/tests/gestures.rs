// SPDX-License-Identifier: MIT

use super::pointer_focus::wayland::{ShmGlobals, TestClient, ack_configure, dispatch_event, pong};
use super::*;
use smithay::backend::input::{
    Device, DeviceCapability, Event as InputEventTrait, GestureBeginEvent, GestureEndEvent,
    GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent,
    GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent,
    InputBackend, UnusedEvent,
};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_pointer::WlPointer,
    wl_registry::{self, WlRegistry},
    wl_seat::{self, WlSeat},
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
    wl_touch::{self, WlTouch},
};
use wayland_client::{QueueHandle, WEnum};
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_hold_v1::{self, ZwpPointerGestureHoldV1},
    zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1},
    zwp_pointer_gesture_swipe_v1::{self, ZwpPointerGestureSwipeV1},
    zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel, xdg_wm_base::XdgWmBase,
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
pub(super) struct GestClient {
    bind_touch: bool,
    touch: Option<WlTouch>,
    pub(super) touch_cancels: usize,
    globals: ShmGlobals,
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
    pub(super) pinch_ends: Vec<i32>,
    hold_begins: Vec<u32>,
    hold_ends: Vec<i32>,
}

dispatch_event!(GestClient, WlRegistry, |client, proxy, event, qh| client
    .bind_global(proxy, event, qh));
wayland_client::delegate_noop!(GestClient: ignore WlCompositor);
wayland_client::delegate_noop!(GestClient: ignore WlSurface);
wayland_client::delegate_noop!(GestClient: ignore WlShm);
wayland_client::delegate_noop!(GestClient: ignore WlShmPool);
wayland_client::delegate_noop!(GestClient: ignore WlBuffer);
wayland_client::delegate_noop!(GestClient: ignore XdgToplevel);
wayland_client::delegate_noop!(GestClient: ignore WlPointer);
wayland_client::delegate_noop!(GestClient: ignore ZwpPointerGesturesV1);
dispatch_event!(GestClient, XdgWmBase, |_, wm, event, _| pong(wm, event));
dispatch_event!(
    GestClient,
    XdgSurface,
    |_, surface, event, _| ack_configure(surface, event)
);
dispatch_event!(GestClient, WlSeat, |client, proxy, event, qh| client
    .seat_event(proxy, event, qh));
dispatch_event!(GestClient, WlTouch, |client, _, event, _| client
    .touch_event(event));
dispatch_event!(
    GestClient,
    ZwpPointerGestureSwipeV1,
    |client, _, event, _| client.record_swipe(event)
);
dispatch_event!(
    GestClient,
    ZwpPointerGesturePinchV1,
    |client, _, event, _| client.record_pinch(event)
);
dispatch_event!(
    GestClient,
    ZwpPointerGestureHoldV1,
    |client, _, event, _| client.record_hold(event)
);

impl GestClient {
    fn bind_global(&mut self, reg: &WlRegistry, ev: wl_registry::Event, qh: &QueueHandle<Self>) {
        self.globals.bind(reg, &ev, qh);
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
            && interface == "zwp_pointer_gestures_v1"
        {
            self.gestures = Some(reg.bind(name, version.min(3), qh, ()));
        }
    }

    fn seat_event(&mut self, seat: &WlSeat, ev: wl_seat::Event, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = ev
        {
            if caps.contains(wl_seat::Capability::Pointer) && self.pointer.is_none() {
                self.pointer = Some(seat.get_pointer(qh, ()));
            }
            if self.needs_touch() && caps.contains(wl_seat::Capability::Touch) {
                self.touch = Some(seat.get_touch(qh, ()));
            }
        }
    }

    fn touch_event(&mut self, ev: wl_touch::Event) {
        if matches!(ev, wl_touch::Event::Cancel) {
            self.touch_cancels += 1;
        }
    }

    fn record_hold(&mut self, ev: zwp_pointer_gesture_hold_v1::Event) {
        match ev {
            zwp_pointer_gesture_hold_v1::Event::Begin { fingers, .. } => {
                self.hold_begins.push(fingers);
            }
            zwp_pointer_gesture_hold_v1::Event::End { cancelled, .. } => {
                self.hold_ends.push(cancelled);
            }
            _ => {}
        }
    }

    fn record_pinch(&mut self, ev: zwp_pointer_gesture_pinch_v1::Event) {
        match ev {
            zwp_pointer_gesture_pinch_v1::Event::Begin { fingers, .. } => {
                self.pinch_begins.push(fingers);
            }
            zwp_pointer_gesture_pinch_v1::Event::Update {
                scale, rotation, ..
            } => {
                self.pinch_updates.push((scale, rotation));
            }
            zwp_pointer_gesture_pinch_v1::Event::End { cancelled, .. } => {
                self.pinch_ends.push(cancelled);
            }
            _ => {}
        }
    }

    fn record_swipe(&mut self, ev: zwp_pointer_gesture_swipe_v1::Event) {
        match ev {
            zwp_pointer_gesture_swipe_v1::Event::Begin { fingers, .. } => {
                self.swipe_begins.push(fingers);
            }
            zwp_pointer_gesture_swipe_v1::Event::Update { dx, dy, .. } => {
                self.swipe_updates.push((dx, dy));
            }
            zwp_pointer_gesture_swipe_v1::Event::End { cancelled, .. } => {
                self.swipe_ends.push(cancelled);
            }
            _ => {}
        }
    }

    fn needs_touch(&self) -> bool {
        self.bind_touch && self.touch.is_none()
    }

    pub(super) fn for_pause(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> TestClient<Self> {
        let mut client = TestClient::new(
            display,
            Self {
                bind_touch: true,
                ..Default::default()
            },
        );
        client.pump(display, state, 4);
        let qh = client.handle();
        let cli = &mut client.data;
        let ptr = cli.pointer.as_ref().expect("pointer");
        let gest = cli.gestures.as_ref().expect("gestures");
        cli.pinch = Some(gest.get_pinch_gesture(ptr, &qh, ()));
        Self::focus_window(&mut client, display, state, c"pause-win");
        client
    }

    fn focus_window(
        client: &mut TestClient<Self>,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        name: &std::ffi::CStr,
    ) {
        let qh = client.handle();
        let data = &client.data;
        let (_pool, buf) = data.globals.buffer(&qh, name, (640, 480));
        let window = data.globals.window(&qh);
        window.attach(&buf);
        client.pump(display, state, 4);
        state.apply_pointer_motion((200.0, 200.0).into(), 10);
        client.pump(display, state, 4);
    }
}

struct GestureTest {
    display: Display<KylverState>,
    state: KylverState,
    client: TestClient<GestClient>,
}

impl GestureTest {
    fn new() -> Self {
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

        let mut client = TestClient::new(&display, GestClient::default());
        client.pump(&mut display, &mut state, 4);
        let qh = client.handle();
        let cli = &mut client.data;
        let ptr = cli.pointer.as_ref().expect("wl_pointer");
        let gest = cli.gestures.as_ref().expect("zwp_pointer_gestures_v1");
        cli.swipe = Some(gest.get_swipe_gesture(ptr, &qh, ()));
        cli.pinch = Some(gest.get_pinch_gesture(ptr, &qh, ()));
        cli.hold = Some(gest.get_hold_gesture(ptr, &qh, ()));
        GestClient::focus_window(&mut client, &mut display, &mut state, c"gest-win");
        Self {
            display,
            state,
            client,
        }
    }

    fn pump(&mut self) {
        self.client.pump(&mut self.display, &mut self.state, 4);
    }

    fn begin_swipe(&mut self, fingers: u32, time_us: u64) {
        self.state
            .handle_input_event::<GestBackend>(InputEvent::GestureSwipeBegin {
                event: MockBegin { fingers, time_us },
            });
    }

    fn update_swipe(&mut self, dx: f64, dy: f64, time_us: u64) {
        self.state
            .handle_input_event::<GestBackend>(InputEvent::GestureSwipeUpdate {
                event: MockSwipeUpdate { dx, dy, time_us },
            });
    }

    fn end_swipe(&mut self, time_us: u64) {
        self.state
            .handle_input_event::<GestBackend>(InputEvent::GestureSwipeEnd {
                event: MockEnd {
                    cancelled: false,
                    time_us,
                },
            });
    }

    fn begin_pinch(&mut self, time_us: u64) {
        self.state
            .handle_input_event::<GestBackend>(InputEvent::GesturePinchBegin {
                event: MockBegin {
                    fingers: 2,
                    time_us,
                },
            });
    }

    fn end_pinch(&mut self, time_us: u64) {
        self.state
            .handle_input_event::<GestBackend>(InputEvent::GesturePinchEnd {
                event: MockEnd {
                    cancelled: false,
                    time_us,
                },
            });
    }

    fn hold(&mut self, fingers: u32, start: u64, end: u64) {
        self.state
            .handle_input_event::<GestBackend>(InputEvent::GestureHoldBegin {
                event: MockBegin {
                    fingers,
                    time_us: start,
                },
            });
        self.state
            .handle_input_event::<GestBackend>(InputEvent::GestureHoldEnd {
                event: MockEnd {
                    cancelled: false,
                    time_us: end,
                },
            });
    }

    fn set_pinch_to_client(&mut self, enabled: bool) {
        self.state
            .update_input_override(|cfg| {
                cfg.gestures
                    .get_or_insert_with(Default::default)
                    .pinch_to_client = Some(enabled);
            })
            .expect("update pinch policy");
    }

    fn check_workspace_swipe(&mut self) {
        // 1. Default 3-finger swipe is compositor-owned (NOT forwarded to client).
        self.begin_swipe(3, 10_000);
        assert_eq!(
            self.state.active_gesture_owner,
            Some(ActiveGestureOwner::CompositorWorkspace)
        );
        self.update_swipe(12.0, 0.0, 20_000);
        self.end_swipe(30_000);
        self.pump();
        assert!(
            self.client.data.swipe_begins.is_empty(),
            "3-finger compositor swipe must not leak to client"
        );
    }

    fn check_overview_swipes(&mut self) {
        // 2. Default 4-finger swipe up opens overview (compositor-owned), swipe down closes it.
        self.begin_swipe(4, 40_000);
        assert_eq!(
            self.state.active_gesture_owner,
            Some(ActiveGestureOwner::CompositorOverview)
        );
        self.update_swipe(0.0, -60.0, 50_000);
        self.end_swipe(60_000);
        assert!(
            self.state.core.is_overview_active(),
            "4-finger swipe up must open overview"
        );
        self.begin_swipe(4, 70_000);
        self.update_swipe(0.0, 60.0, 80_000);
        self.end_swipe(90_000);
        assert!(
            !self.state.core.is_overview_active(),
            "4-finger swipe down must close overview"
        );
        self.pump();
        assert!(self.client.data.swipe_begins.is_empty());
    }

    fn check_client_swipe(&mut self) {
        // 3. Disabling workspace_swipe_fingers (0) forwards 3-finger swipes to the client.
        self.state
            .update_input_override(|cfg| {
                cfg.gestures
                    .get_or_insert_with(Default::default)
                    .workspace_swipe_fingers = Some(0);
            })
            .expect("update gestures");
        self.begin_swipe(3, 100_000);
        assert_eq!(
            self.state.active_gesture_owner,
            Some(ActiveGestureOwner::ClientSwipe)
        );
        self.update_swipe(5.5, -2.0, 110_000);
        self.end_swipe(120_000);
        self.pump();
        assert_eq!(self.client.data.swipe_begins, vec![3]);
        assert_eq!(self.client.data.swipe_updates.len(), 1);
        assert_eq!(self.client.data.swipe_ends, vec![0]);
    }

    fn check_pinch_and_hold(&mut self) {
        // 4. Pinch & hold forward to client when pinch_to_client = true.
        self.begin_pinch(130_000);
        self.state
            .handle_input_event::<GestBackend>(InputEvent::GesturePinchUpdate {
                event: MockPinchUpdate {
                    dx: 1.0,
                    dy: 2.0,
                    scale: 1.5,
                    rot: 15.0,
                    time_us: 140_000,
                },
            });
        self.end_pinch(150_000);
        self.hold(3, 160_000, 170_000);
        self.pump();
        assert_eq!(self.client.data.pinch_begins, vec![2]);
        assert_eq!(self.client.data.pinch_updates.len(), 1);
        assert_eq!(self.client.data.pinch_ends, vec![0]);
        assert_eq!(self.client.data.hold_begins, vec![3]);
        assert_eq!(self.client.data.hold_ends, vec![0]);
    }

    fn check_disabled_pinch(&mut self) {
        // 5. Disabling pinch_to_client suppresses pinch & hold delivery.
        self.client.data.pinch_begins.clear();
        self.client.data.hold_begins.clear();
        self.set_pinch_to_client(false);
        self.begin_pinch(180_000);
        self.end_pinch(190_000);
        self.hold(2, 200_000, 210_000);
        self.pump();
        assert!(self.client.data.pinch_begins.is_empty());
        assert!(self.client.data.hold_begins.is_empty());
    }

    fn check_lock_isolation(&mut self) {
        // 6. Lock-screen isolation: re-enable pinch_to_client and lock; ZERO gestures may fire.
        self.set_pinch_to_client(true);
        self.client.data.swipe_begins.clear();
        self.client.data.pinch_begins.clear();
        self.client.data.hold_begins.clear();
        self.state.dispatch(Action::LockSession);
        self.begin_swipe(4, 220_000);
        self.update_swipe(0.0, -80.0, 230_000);
        self.end_swipe(240_000);
        self.begin_swipe(3, 250_000);
        self.end_swipe(260_000);
        self.begin_pinch(270_000);
        self.end_pinch(280_000);
        self.hold(2, 290_000, 300_000);
        self.pump();
        assert!(
            !self.state.core.is_overview_active(),
            "4-finger swipe must not open overview while locked"
        );
        assert!(self.client.data.swipe_begins.is_empty());
        assert!(self.client.data.pinch_begins.is_empty());
        assert!(self.client.data.hold_begins.is_empty());
    }
}

#[test]
fn pointer_gestures_v1_swipe_arbitration_pinch_hold_and_lock_isolation() {
    let mut test = GestureTest::new();
    test.check_workspace_swipe();
    test.check_overview_swipes();
    test.check_client_swipe();
    test.check_pinch_and_hold();
    test.check_disabled_pinch();
    test.check_lock_isolation();
}
