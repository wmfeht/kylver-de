// SPDX-License-Identifier: MIT

use super::pointer_focus::wayland::{
    ShmGlobals, TestClient, TestWindow, ack_configure, dispatch_event, pong, settle,
};
use super::*;
use smithay::backend::input::{
    AbsolutePositionEvent, Device, DeviceCapability, Event as InputEventTrait, InputBackend,
    TouchDownEvent, TouchEvent, TouchFrameEvent, TouchMotionEvent, TouchSlot, TouchUpEvent,
    UnusedEvent,
};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_registry::WlRegistry,
    wl_seat::{self, WlSeat},
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
    wl_touch::{self, WlTouch},
};
use wayland_client::{QueueHandle, WEnum};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel, xdg_wm_base::XdgWmBase,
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
    globals: ShmGlobals,
    touch: Option<WlTouch>,
    downs: Vec<(u32, i32, f64, f64)>,
    motions: Vec<(i32, f64, f64)>,
    ups: Vec<i32>,
    frames: usize,
    cancels: usize,
}

dispatch_event!(TouchClient, WlRegistry, |client, proxy, event, qh| client
    .globals
    .bind(proxy, &event, qh));
wayland_client::delegate_noop!(TouchClient: ignore WlCompositor);
wayland_client::delegate_noop!(TouchClient: ignore WlSurface);
wayland_client::delegate_noop!(TouchClient: ignore WlShm);
wayland_client::delegate_noop!(TouchClient: ignore WlShmPool);
wayland_client::delegate_noop!(TouchClient: ignore WlBuffer);
wayland_client::delegate_noop!(TouchClient: ignore XdgToplevel);
dispatch_event!(TouchClient, XdgWmBase, |_, wm, event, _| pong(wm, event));
dispatch_event!(TouchClient, XdgSurface, |_, surface, event, _| {
    ack_configure(surface, event)
});
dispatch_event!(TouchClient, WlSeat, |client, proxy, event, qh| client
    .seat_event(proxy, event, qh));
dispatch_event!(TouchClient, WlTouch, |client, _, event, _| client
    .touch_event(event));

impl TouchClient {
    fn seat_event(&mut self, seat: &WlSeat, ev: wl_seat::Event, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = ev
            && caps.contains(wl_seat::Capability::Touch)
            && self.touch.is_none()
        {
            self.touch = Some(seat.get_touch(qh, ()));
        }
    }

    fn touch_event(&mut self, ev: wl_touch::Event) {
        match ev {
            wl_touch::Event::Down {
                serial, id, x, y, ..
            } => {
                self.downs.push((serial, id, x, y));
            }
            wl_touch::Event::Motion { id, x, y, .. } => {
                self.motions.push((id, x, y));
            }
            wl_touch::Event::Up { id, .. } => {
                self.ups.push(id);
            }
            wl_touch::Event::Frame => {
                self.frames += 1;
            }
            wl_touch::Event::Cancel => {
                self.cancels += 1;
            }
            _ => {}
        }
    }
}

fn map_window(client: &TestClient<TouchClient>, name: &std::ffi::CStr) -> TestWindow {
    let qh = client.handle();
    let data = &client.data;
    let (_pool, buffer) = data.globals.buffer(&qh, name, (400, 300));
    let window = data.globals.window(&qh);
    window.attach(&buffer);
    window
}

struct TouchTest {
    display: Display<KylverState>,
    state: KylverState,
    a: TestClient<TouchClient>,
    b: TestClient<TouchClient>,
    win_a: WindowId,
    window: TestWindow,
    dev: TouchDev,
}

impl TouchTest {
    fn new() -> Self {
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

        let mut a = TestClient::new(&display, TouchClient::default());
        let mut b = TestClient::new(&display, TouchClient::default());
        a.pump_pair(&mut b, &mut display, &mut state);
        assert!(a.data.touch.is_some(), "wl_seat must advertise Touch");
        assert!(b.data.touch.is_some());
        let window = map_window(&a, c"touch-a");
        a.pump_pair(&mut b, &mut display, &mut state);
        let win_a = *state.windows.keys().next().expect("win_a");
        let _other = map_window(&b, c"touch-b");
        a.pump_pair(&mut b, &mut display, &mut state);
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
        settle(&mut state);
        assert_eq!(state.core.focused_window(), Some(win_b));

        // Map touch device explicitly to kylver-0.
        let mut mapped_outputs = HashMap::new();
        mapped_outputs.insert("touch0".to_owned(), "kylver-0".to_owned());
        state.sync_device_registry_state(Vec::new(), HashMap::new(), mapped_outputs);

        let dev = TouchDev("touch0".to_owned());
        Self {
            display,
            state,
            a,
            b,
            win_a,
            window,
            dev,
        }
    }

    fn pump(&mut self) {
        self.a
            .pump_pair(&mut self.b, &mut self.display, &mut self.state);
    }

    fn position(&self, slot: u32, (x, y): (f64, f64), time_us: u64) -> MockTouchPos {
        MockTouchPos {
            dev: self.dev.clone(),
            slot: TouchSlot::from(Some(slot)),
            x: x / 1280.0,
            y: y / 720.0,
            time_us,
        }
    }

    fn down(&mut self, slot: u32, point: (f64, f64), time_us: u64) {
        let event = self.position(slot, point, time_us);
        self.state
            .handle_input_event::<TouchTestBackend>(InputEvent::TouchDown { event });
    }

    fn motion(&mut self, point: (f64, f64), time_us: u64) {
        let event = self.position(0, point, time_us);
        self.state
            .handle_input_event::<TouchTestBackend>(InputEvent::TouchMotion { event });
    }

    fn up(&mut self, slot: u32, time_us: u64) {
        let event = MockTouchUp {
            dev: self.dev.clone(),
            slot: TouchSlot::from(Some(slot)),
            time_us,
        };
        self.state
            .handle_input_event::<TouchTestBackend>(InputEvent::TouchUp { event });
    }

    fn frame(&mut self, time_us: u64) {
        let event = MockTouchFrame {
            dev: self.dev.clone(),
            time_us,
        };
        self.state
            .handle_input_event::<TouchTestBackend>(InputEvent::TouchFrame { event });
    }

    fn assert_serial_for_a_only(&self, index: usize) {
        let serial = Serial::from(self.a.data.downs[index].0);
        assert!(
            self.state
                .is_recent_input_serial(serial, &self.a.server.id(), Instant::now()),
            "TouchDown serial must validate for receiving Client A"
        );
        assert!(
            !self
                .state
                .is_recent_input_serial(serial, &self.b.server.id(), Instant::now()),
            "TouchDown serial must not validate for Client B"
        );
    }

    fn check_forwarding(&mut self) {
        // Normalized (250/1280, 250/720) lands inside Client A's window (100..500, 100..400).
        self.down(0, (250.0, 250.0), 10_000);
        self.frame(10_000);
        self.motion((270.0, 260.0), 20_000);
        self.up(0, 30_000);
        self.frame(30_000);
        self.pump();

        assert_eq!(
            self.a.data.downs.len(),
            1,
            "Client A must receive wl_touch::down"
        );
        assert_eq!(
            self.a.data.motions.len(),
            1,
            "Client A must receive wl_touch::motion"
        );
        assert_eq!(
            self.a.data.ups.len(),
            1,
            "Client A must receive wl_touch::up"
        );
        assert!(self.a.data.frames >= 2);
        assert!(
            self.b.data.downs.is_empty(),
            "Client B must not receive Client A touch"
        );
        assert_eq!(
            self.state.core.focused_window(),
            Some(self.win_a),
            "TouchDown must focus tapped window"
        );

        self.assert_serial_for_a_only(0);
    }

    fn check_empty_desktop_recovery(&mut self) {
        // Regression 1a: tapping empty desktop (10, 10) must NOT install an un-releasable
        // Smithay TouchDownGrab that bricks subsequent window touches.
        self.a.data.downs.clear();
        self.a.data.motions.clear();
        self.a.data.ups.clear();
        self.down(0, (10.0, 10.0), 32_000);
        assert!(
            !self.state.touch.is_grabbed(),
            "empty-desktop touch must NOT install a Smithay TouchDownGrab"
        );
        self.up(0, 33_000);
        self.frame(33_000);
        // Subsequent tap on Client A must succeed cleanly!
        self.down(0, (250.0, 250.0), 34_000);
        self.frame(34_000);
        self.pump();
        assert_eq!(
            self.a.data.downs.len(),
            1,
            "Client A must receive touch after an empty-desktop tap"
        );
    }

    fn check_second_finger(&mut self) {
        // Regression 2a: secondary finger landing over Client B while finger 0 holds Client A
        // must stay bound to Client A (no focus steal, no serial for Client B, serial for Client A).

        self.down(1, (800.0, 250.0), 35_000);
        self.frame(35_000);
        self.pump();
        assert_eq!(
            self.state.core.focused_window(),
            Some(self.win_a),
            "secondary finger over Client B must not steal focus mid-touch"
        );
        assert_eq!(
            self.a.data.downs.len(),
            2,
            "Client A must receive secondary finger"
        );
        assert!(
            self.b.data.downs.is_empty(),
            "Client B must receive zero touch events"
        );
        self.assert_serial_for_a_only(1);
    }

    fn check_lock_before_frame(&mut self) {
        // Release both fingers with TouchUp right before lock (WITHOUT sending TouchFrame yet).
        self.up(1, 36_000);
        self.up(0, 36_500);
        self.pump();

        // Regression 1b & Lock-screen isolation: engage session lock immediately after TouchUp,
        // then deliver TouchFrame + TouchDown/Motion/Up/Frame while locked -> ZERO frames or
        // touch events may leak to background Client A.
        self.a.data.downs.clear();
        self.a.data.motions.clear();
        self.a.data.ups.clear();
        self.a.data.frames = 0;
        self.state.dispatch(Action::LockSession);
        assert!(self.state.core.is_locked());
        self.frame(37_000);
        self.down(0, (250.0, 250.0), 40_000);
        self.motion((260.0, 260.0), 50_000);
        self.up(0, 60_000);
        self.frame(60_000);
        self.pump();
        assert!(
            self.a.data.downs.is_empty()
                && self.a.data.motions.is_empty()
                && self.a.data.ups.is_empty()
                && self.a.data.frames == 0,
            "ZERO touch or frame events may leak to background clients while locked (frames={})",
            self.a.data.frames
        );
    }

    fn check_overview(&mut self) {
        // Regression 3: overview isolation — touch in overview closes/selects overview and NEVER
        // forwards wl_touch::down to background windows.
        self.state.dispatch(Action::SessionUnlocked);
        assert!(!self.state.core.is_locked());
        self.state.dispatch(Action::OpenOverview);
        assert!(self.state.core.is_overview_active());
        self.a.data.downs.clear();
        self.down(0, (250.0, 250.0), 70_000);
        self.pump();
        assert!(
            !self.state.core.is_overview_active(),
            "tap in overview must exit/select overview"
        );
        assert!(
            self.a.data.downs.is_empty(),
            "tap in overview must NOT forward wl_touch::down to background window"
        );
    }

    fn check_toplevel_destruction(mut self) {
        // Regression 2b: destroying a touched toplevel mid-touch prunes active_touch_points and
        // unsets Smithay's touch grab so subsequent touches work cleanly.
        self.down(0, (250.0, 250.0), 80_000);
        assert!(!self.state.active_touch_points.is_empty());
        assert!(self.state.touch.is_grabbed());
        self.window.destroy();
        self.a
            .pump_pair(&mut self.b, &mut self.display, &mut self.state);
        assert!(
            self.state.active_touch_points.is_empty(),
            "destroying touched toplevel must prune active_touch_points"
        );
        assert!(
            !self.state.touch.is_grabbed(),
            "destroying touched toplevel must unset Smithay touch grab"
        );
    }
}

#[test]
fn wl_touch_hit_testing_forwarding_serial_recording_and_lock_isolation() {
    let mut test = TouchTest::new();
    test.check_forwarding();
    test.check_empty_desktop_recovery();
    test.check_second_finger();
    test.check_lock_before_frame();
    test.check_overview();
    test.check_toplevel_destruction();
}
