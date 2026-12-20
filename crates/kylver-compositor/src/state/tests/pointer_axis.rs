// SPDX-License-Identifier: MIT

use super::pointer_focus::wayland::{ShmGlobals, TestClient, ack_configure, dispatch_event, pong};
use super::*;
use smithay::backend::input::{AxisRelativeDirection, Device, DeviceCapability, UnusedEvent};

use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_pointer::{self, WlPointer},
    wl_registry::WlRegistry,
    wl_seat::{self, WlSeat},
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{QueueHandle, WEnum};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel, xdg_wm_base::XdgWmBase,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct WheelDevice {
    id: &'static str,
    name: &'static str,
}

impl Device for WheelDevice {
    fn id(&self) -> String {
        self.id.to_owned()
    }

    fn name(&self) -> String {
        self.name.to_owned()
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
    device: WheelDevice,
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
        self.device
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
    globals: ShmGlobals,
    pointer: Option<WlPointer>,
    axis_sources: Vec<wl_pointer::AxisSource>,
    axis_values: Vec<(wl_pointer::Axis, f64)>,
    axis_v120s: Vec<(wl_pointer::Axis, i32)>,
    axis_directions: Vec<(wl_pointer::Axis, wl_pointer::AxisRelativeDirection)>,
}

dispatch_event!(WheelClient, WlRegistry, |client, proxy, event, qh| client
    .globals
    .bind(proxy, &event, qh));
wayland_client::delegate_noop!(WheelClient: ignore WlCompositor);
wayland_client::delegate_noop!(WheelClient: ignore WlSurface);
wayland_client::delegate_noop!(WheelClient: ignore WlShm);
wayland_client::delegate_noop!(WheelClient: ignore WlShmPool);
wayland_client::delegate_noop!(WheelClient: ignore WlBuffer);
wayland_client::delegate_noop!(WheelClient: ignore XdgToplevel);
dispatch_event!(WheelClient, XdgWmBase, |_, wm, event, _| pong(wm, event));
dispatch_event!(WheelClient, XdgSurface, |_, surface, event, _| {
    ack_configure(surface, event)
});
dispatch_event!(WheelClient, WlSeat, |client, proxy, event, qh| client
    .seat_event(proxy, event, qh));
dispatch_event!(WheelClient, WlPointer, |client, _, event, _| client
    .pointer_event(event));

impl WheelClient {
    fn seat_event(&mut self, seat: &WlSeat, event: wl_seat::Event, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
            && caps.contains(wl_seat::Capability::Pointer)
            && self.pointer.is_none()
        {
            self.pointer = Some(seat.get_pointer(qh, ()));
        }
    }

    fn pointer_event(&mut self, event: wl_pointer::Event) {
        match event {
            wl_pointer::Event::AxisSource {
                axis_source: WEnum::Value(src),
            } => self.axis_sources.push(src),
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => self.axis_values.push((axis, value)),
            wl_pointer::Event::AxisValue120 {
                axis: WEnum::Value(axis),
                value120,
            } => self.axis_v120s.push((axis, value120)),
            wl_pointer::Event::AxisRelativeDirection {
                axis: WEnum::Value(axis),
                direction: WEnum::Value(dir),
            } => self.axis_directions.push((axis, dir)),
            _ => {}
        }
    }
}

struct WheelTest {
    display: Display<KylverState>,
    state: KylverState,
    client: TestClient<WheelClient>,
}

impl WheelTest {
    fn new(name: &str, track_renderer_buffers: bool) -> Self {
        let display: Display<KylverState> = Display::new().expect("create Display");
        let state = KylverState::new(
            display.handle(),
            name.to_owned(),
            Size::new(1280, 720),
            track_renderer_buffers,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        let client = TestClient::new(&display, WheelClient::default());
        Self {
            display,
            state,
            client,
        }
    }

    fn pump(&mut self) {
        self.client.pump(&mut self.display, &mut self.state, 4);
    }

    fn focus_window(&mut self, name: &std::ffi::CStr) {
        let data = &self.client.data;
        let qh = self.client.handle();
        let (_pool, buf) = data.globals.buffer(&qh, name, (640, 480));
        let window = data.globals.window(&qh);
        window.attach(&buf);
        self.pump();
        self.state.apply_pointer_motion((200.0, 200.0).into(), 10);
        self.pump();
    }

    fn scroll(&mut self, event: WheelAxisEvent) -> &WheelClient {
        self.state
            .handle_input_event::<WheelBackend>(InputEvent::PointerAxis { event });
        self.pump();
        &self.client.data
    }
}

#[test]
fn pointer_axis_wheel_emits_axis_value120_and_relative_direction_to_wayland_clients() {
    let mut test = WheelTest::new("kylver-state-wheel-v120-test", true);
    test.pump();
    assert!(
        test.client.data.pointer.is_some(),
        "client must bind wl_pointer v9"
    );
    test.focus_window(c"kylver-wheel-test");
    let cstate = test.scroll(WheelAxisEvent {
        device: WheelDevice {
            id: "wheel-test",
            name: "Wheel Test Mouse",
        },
        time_us: 20_000,
        vert: Some(15.0),
        vert_v120: Some(120.0),
        horiz: Some(-7.5),
        horiz_v120: Some(-60.0),
        source: AxisSource::Wheel,
    });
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
    let mut test = WheelTest::new("kylver-scroll-factor-test", false);
    test.state.headless_mode = true;
    test.pump();
    test.focus_window(c"scaled-win");
    let device = WheelDevice {
        id: "mouse-scaled",
        name: "Scaled Mouse",
    };
    let mut factors = HashMap::new();
    factors.insert(device.id(), 2.0);
    test.state
        .sync_device_registry_state(Vec::new(), factors, HashMap::new());
    let cli = test.scroll(WheelAxisEvent {
        device,
        time_us: 20_000,
        vert: Some(15.0),
        vert_v120: Some(120.0),
        horiz: None,
        horiz_v120: None,
        source: AxisSource::Wheel,
    });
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
