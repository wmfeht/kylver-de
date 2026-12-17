// SPDX-License-Identifier: MIT

pub(super) mod backend;

use super::pointer_focus::wayland::{
    ShmGlobals, TestClient, TestWindow, ack_configure, dispatch_event, pong, settle,
};
use super::*;
use backend::Sample;
use smithay::backend::input::{
    ButtonState::{Pressed, Released},
    ProximityState::{In, Out},
    TabletToolTipState::{Down, Up},
};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_pointer::{self, WlPointer},
    wl_registry::{self, WlRegistry},
    wl_seat::{self, WlSeat},
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{QueueHandle, WEnum};
use wayland_protocols::wp::tablet::zv2::client::{
    zwp_tablet_manager_v2::ZwpTabletManagerV2,
    zwp_tablet_pad_v2::ZwpTabletPadV2,
    zwp_tablet_seat_v2::{self, ZwpTabletSeatV2},
    zwp_tablet_tool_v2::{Event as ToolEvent, ZwpTabletToolV2},
    zwp_tablet_v2::ZwpTabletV2,
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel, xdg_wm_base::XdgWmBase,
};

#[derive(Default)]
pub(super) struct TabletClient {
    bind_pointer: bool,
    pub(super) events: Vec<ToolEvent>,
    bind_tablet: bool,
    globals: ShmGlobals,
    pointer: Option<WlPointer>,
    tablet_manager: Option<ZwpTabletManagerV2>,
    tablet_seat: Option<ZwpTabletSeatV2>,
    tablets: Vec<ZwpTabletV2>,
    tools: Vec<ZwpTabletToolV2>,
    pointer_motions: Vec<(f64, f64)>,
    pointer_buttons: Vec<(u32, wl_pointer::ButtonState)>,
}

dispatch_event!(TabletClient, WlRegistry, |client, proxy, event, qh| client
    .bind_global(proxy, event, qh));
dispatch_event!(TabletClient, XdgWmBase, |_, wm, event, _| pong(wm, event));
dispatch_event!(TabletClient, XdgSurface, |_, surface, event, _| {
    ack_configure(surface, event)
});
dispatch_event!(TabletClient, WlSeat, |client, proxy, event, qh| client
    .seat_event(proxy, event, qh));
dispatch_event!(TabletClient, WlPointer, |client, _, event, _| client
    .pointer_event(event));
dispatch_event!(
    TabletClient,
    ZwpTabletSeatV2,
    |client, _, event, _| client.tablet_seat_event(event),
    [
        zwp_tablet_seat_v2::EVT_TABLET_ADDED_OPCODE => ZwpTabletV2,
        zwp_tablet_seat_v2::EVT_TOOL_ADDED_OPCODE => ZwpTabletToolV2,
        zwp_tablet_seat_v2::EVT_PAD_ADDED_OPCODE => ZwpTabletPadV2,
    ]
);
dispatch_event!(TabletClient, ZwpTabletToolV2, |client, _, event, _| client
    .events
    .push(event));
wayland_client::delegate_noop!(TabletClient: ignore WlCompositor);
wayland_client::delegate_noop!(TabletClient: ignore WlSurface);
wayland_client::delegate_noop!(TabletClient: ignore WlShm);
wayland_client::delegate_noop!(TabletClient: ignore WlShmPool);
wayland_client::delegate_noop!(TabletClient: ignore WlBuffer);
wayland_client::delegate_noop!(TabletClient: ignore XdgToplevel);
wayland_client::delegate_noop!(TabletClient: ignore ZwpTabletManagerV2);
wayland_client::delegate_noop!(TabletClient: ignore ZwpTabletV2);
wayland_client::delegate_noop!(TabletClient: ignore ZwpTabletPadV2);

impl TabletClient {
    fn bind_global(&mut self, reg: &WlRegistry, ev: wl_registry::Event, qh: &QueueHandle<Self>) {
        self.globals.bind(reg, &ev, qh);
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
            && interface == "zwp_tablet_manager_v2"
            && self.bind_tablet
        {
            self.tablet_manager = Some(reg.bind(name, version.min(1), qh, ()));
        }
    }

    fn seat_event(&mut self, seat: &WlSeat, ev: wl_seat::Event, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = ev
            && caps.contains(wl_seat::Capability::Pointer)
            && self.bind_pointer
            && self.pointer.is_none()
        {
            self.pointer = Some(seat.get_pointer(qh, ()));
        }
    }

    fn pointer_event(&mut self, ev: wl_pointer::Event) {
        match ev {
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => self.pointer_motions.push((surface_x, surface_y)),
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(st),
                ..
            } => self.pointer_buttons.push((button, st)),
            _ => {}
        }
    }

    fn tablet_seat_event(&mut self, ev: zwp_tablet_seat_v2::Event) {
        match ev {
            zwp_tablet_seat_v2::Event::TabletAdded { id } => self.tablets.push(id),
            zwp_tablet_seat_v2::Event::ToolAdded { id } => self.tools.push(id),
            _ => {}
        }
    }

    pub(super) fn tablet_only() -> Self {
        Self {
            bind_tablet: true,
            ..Self::default()
        }
    }

    pub(super) fn bind_tablet_seat(&mut self, qh: &QueueHandle<Self>) {
        let mgr = self.tablet_manager.as_ref().expect("tablet manager");
        let seat = self.globals.seat();
        self.tablet_seat = Some(mgr.get_tablet_seat(seat, qh, ()));
    }

    pub(super) fn window(&self, qh: &QueueHandle<Self>) -> TestWindow {
        self.globals.window(qh)
    }

    pub(super) fn buffer(
        &self,
        qh: &QueueHandle<Self>,
        name: &std::ffi::CStr,
    ) -> (WlShmPool, WlBuffer) {
        self.globals.buffer(qh, name, (500, 400))
    }

    fn map_window(&self, qh: &QueueHandle<Self>, name: &std::ffi::CStr) {
        let (_pool, buffer) = self.buffer(qh, name);
        self.window(qh).attach(&buffer);
    }

    fn assert_button_pair(&self, button: u32) {
        for action in [
            wl_pointer::ButtonState::Pressed,
            wl_pointer::ButtonState::Released,
        ] {
            assert!(
                self.pointer_buttons.contains(&(button, action)),
                "missing fallback button {button:#x} {action:?}: {:?}",
                self.pointer_buttons
            );
        }
    }

    fn assert_no_tablet_input(&self) {
        assert!(
            !self.events.iter().any(|event| matches!(
                event,
                ToolEvent::ProximityIn { .. } | ToolEvent::Motion { .. } | ToolEvent::Down { .. }
            )),
            "unexpected tablet input: {:?}",
            self.events
        );
    }
}

struct Delivery {
    display: Display<KylverState>,
    state: KylverState,
    tablet: TestClient<TabletClient>,
    fallback: TestClient<TabletClient>,
}

impl Delivery {
    fn new() -> Self {
        let display: Display<KylverState> = Display::new().expect("display");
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

        let tablet = TestClient::new(
            &display,
            TabletClient {
                bind_pointer: true,
                ..TabletClient::tablet_only()
            },
        );
        let fallback = TestClient::new(
            &display,
            TabletClient {
                bind_pointer: true,
                ..Default::default()
            },
        );
        let mut test = Self {
            display,
            state,
            tablet,
            fallback,
        };
        test.pump();
        test.tablet.data.bind_tablet_seat(&test.tablet.handle());
        test.pump();
        test.tablet
            .data
            .map_window(&test.tablet.handle(), c"tablet-a");
        test.pump();
        let win_a = *test.state.windows.keys().next().expect("win_a");
        test.fallback
            .data
            .map_window(&test.fallback.handle(), c"tablet-b");
        test.pump();
        let state = &mut test.state;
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
        settle(state);
        test
    }

    fn pump(&mut self) {
        self.tablet
            .pump_pair(&mut self.fallback, &mut self.display, &mut self.state);
    }

    fn check_tablet_delivery(&mut self) {
        Sample::at(200.0, 200.0, 10_000).proximity(&mut self.state, In);
        Sample::at(220.0, 210.0, 20_000).axis(&mut self.state, Up);
        Sample::at(220.0, 210.0, 30_000).tip(&mut self.state, Down);
        Sample::at(220.0, 210.0, 35_000).side_button(&mut self.state, Down, Pressed);
        Sample::at(220.0, 210.0, 40_000).tip(&mut self.state, Up);
        Sample::at(220.0, 210.0, 50_000).proximity(&mut self.state, Out);
        self.pump();
        let cli_a = &self.tablet.data;
        assert!(
            !cli_a.tablets.is_empty(),
            "Client A must receive tablet_added"
        );
        assert!(!cli_a.tools.is_empty(), "Client A must receive tool_added");
        let events = &cli_a.events;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ToolEvent::ProximityIn { .. }))
        );
        assert!(events.iter().any(|e| matches!(e, ToolEvent::ProximityOut)));
        assert!(events.iter().any(|e| matches!(e, ToolEvent::Motion { .. })));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ToolEvent::Pressure { .. }))
        );
        assert!(events.iter().any(|e| matches!(e, ToolEvent::Tilt { .. })));
        let mut downs = events.iter().filter_map(|e| match e {
            ToolEvent::Down { serial } => Some(*serial),
            _ => None,
        });
        let serial = downs.next().expect("tablet down");
        assert!(downs.next().is_none());
        assert_eq!(
            events.iter().filter(|e| matches!(e, ToolEvent::Up)).count(),
            1
        );
        assert!(events.iter().any(|e| matches!(
            e,
            ToolEvent::Button {
                state: WEnum::Value(_),
                ..
            }
        )));
        assert!((self.state.pointer_location.x - 220.0).abs() < 1.0);
        assert!(
            self.state.is_recent_input_serial(
                Serial::from(serial),
                &self.tablet.server.id(),
                Instant::now()
            ),
            "Tablet tip down serial must validate for receiving Client A"
        );
    }

    fn check_fallback_click(&mut self) {
        Sample::at(800.0, 200.0, 60_000).proximity(&mut self.state, In);
        Sample::at(820.0, 220.0, 70_000).axis(&mut self.state, Up);
        Sample::at(820.0, 220.0, 80_000).tip(&mut self.state, Down);
        Sample::at(820.0, 220.0, 90_000).tip(&mut self.state, Up);
        self.pump();
        assert!(
            !self.fallback.data.pointer_motions.is_empty(),
            "missing fallback pointer motion"
        );
        self.fallback.data.assert_button_pair(0x110);
    }

    fn check_cross_surface_releases(&mut self) {
        // Regression 4a & 4b: fallback tip-down drag & side button press started over Client B,
        // dragged onto tablet-aware Client A, and released over Client A must pair cleanly on the
        // fallback pointer path without sticking BTN_LEFT/BTN_RIGHT or leaking tablet events to A.
        self.tablet.data.events.clear();
        self.fallback.data.pointer_buttons.clear();
        Sample::at(820.0, 220.0, 91_000).tip(&mut self.state, Down);
        assert!(self.state.tablet_fallback_tip_down);
        Sample::at(200.0, 200.0, 92_000).axis(&mut self.state, Down);
        Sample::at(200.0, 200.0, 93_000).tip(&mut self.state, Up);
        // Press side button (BTN_STYLUS -> BTN_RIGHT=0x111) over Client B, move onto Client A, release.
        Sample::at(820.0, 220.0, 94_000).axis(&mut self.state, Up);
        Sample::at(820.0, 220.0, 95_000).side_button(&mut self.state, Up, Pressed);
        assert!(self.state.tablet_fallback_buttons.contains(&0x111));
        Sample::at(200.0, 200.0, 96_000).axis(&mut self.state, Up);
        Sample::at(200.0, 200.0, 97_000).side_button(&mut self.state, Up, Released);
        self.pump();
        assert!(
            !self.state.tablet_fallback_tip_down,
            "fallback tip-down must clear after cross-surface tip-up"
        );
        assert!(
            self.state.tablet_fallback_buttons.is_empty(),
            "fallback buttons must clear after cross-surface button release"
        );
        assert!(
            !self
                .tablet
                .data
                .events
                .iter()
                .any(|e| matches!(e, ToolEvent::Up)),
            "unexpected tablet up after fallback drag"
        );
        self.fallback.data.assert_button_pair(0x110);
        self.fallback.data.assert_button_pair(0x111);
    }

    fn check_overview_isolation(&mut self) {
        self.state.dispatch(Action::OpenOverview);
        assert!(self.state.core.is_overview_active());
        self.tablet.data.events.clear();
        Sample::at(200.0, 200.0, 98_000).proximity(&mut self.state, In);
        Sample::at(210.0, 210.0, 98_500).axis(&mut self.state, Up);
        Sample::at(210.0, 210.0, 99_000).tip(&mut self.state, Down);
        Sample::at(210.0, 210.0, 99_500).tip(&mut self.state, Up);
        self.pump();
        self.tablet.data.assert_no_tablet_input();
    }

    fn check_lock_isolation(&mut self) {
        self.tablet.data.events.clear();
        self.fallback.data.pointer_motions.clear();
        self.fallback.data.pointer_buttons.clear();
        self.state.dispatch(Action::LockSession);
        Sample::at(200.0, 200.0, 100_000).proximity(&mut self.state, In);
        Sample::at(200.0, 200.0, 110_000).tip(&mut self.state, Down);
        Sample::at(820.0, 220.0, 120_000).tip(&mut self.state, Down);
        self.pump();
        self.tablet.data.assert_no_tablet_input();
        assert!(self.fallback.data.pointer_motions.is_empty());
        assert!(self.fallback.data.pointer_buttons.is_empty());
    }
}

#[test]
fn tablet_v2_stylus_delivery_and_fallback_pointer_synthesis() {
    let mut delivery = Delivery::new();
    delivery.check_tablet_delivery();
    delivery.check_fallback_click();
    delivery.check_cross_surface_releases();
    delivery.check_overview_isolation();
    delivery.check_lock_isolation();
}
