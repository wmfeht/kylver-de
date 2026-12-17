// SPDX-License-Identifier: MIT

use super::pointer_focus::wayland::{
    ShmGlobals, TestClient, TestWindow, ack_configure, dispatch_event, pong, settle,
};
use super::*;
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_data_device::{self, WlDataDevice},
    wl_data_device_manager::WlDataDeviceManager,
    wl_data_offer::WlDataOffer,
    wl_data_source::WlDataSource,
    wl_pointer::{self, WlPointer},
    wl_registry::{self, WlRegistry},
    wl_seat::{self, WlSeat},
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{QueueHandle, WEnum};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel, xdg_wm_base::XdgWmBase,
};

#[derive(Default)]
struct DndFocusClient {
    globals: ShmGlobals,
    pointer: Option<WlPointer>,
    ddm: Option<WlDataDeviceManager>,
    data_device: Option<WlDataDevice>,
    last_button_press_serial: Option<u32>,
}

dispatch_event!(DndFocusClient, WlRegistry, |client, proxy, event, qh| {
    client.bind_global(proxy, event, qh)
});
wayland_client::delegate_noop!(DndFocusClient: ignore WlCompositor);
wayland_client::delegate_noop!(DndFocusClient: ignore WlSurface);
wayland_client::delegate_noop!(DndFocusClient: ignore WlShm);
wayland_client::delegate_noop!(DndFocusClient: ignore WlShmPool);
wayland_client::delegate_noop!(DndFocusClient: ignore WlBuffer);
wayland_client::delegate_noop!(DndFocusClient: ignore XdgToplevel);
wayland_client::delegate_noop!(DndFocusClient: ignore WlDataDeviceManager);
wayland_client::delegate_noop!(DndFocusClient: ignore WlDataOffer);
wayland_client::delegate_noop!(DndFocusClient: ignore WlDataSource);
dispatch_event!(DndFocusClient, XdgWmBase, |_, wm, event, _| pong(wm, event));
dispatch_event!(DndFocusClient, XdgSurface, |_, surface, event, _| {
    ack_configure(surface, event)
});
dispatch_event!(DndFocusClient, WlSeat, |client, proxy, event, qh| client
    .seat_event(proxy, event, qh));
dispatch_event!(DndFocusClient, WlPointer, |client, _, event, _| client
    .pointer_event(event));
dispatch_event!(
    DndFocusClient,
    WlDataDevice,
    |_, _, _, _| (),
    [wl_data_device::EVT_DATA_OFFER_OPCODE => WlDataOffer]
);

impl DndFocusClient {
    fn bind_global(&mut self, reg: &WlRegistry, ev: wl_registry::Event, qh: &QueueHandle<Self>) {
        self.globals.bind(reg, &ev, qh);
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
            && interface == "wl_data_device_manager"
        {
            self.ddm = Some(reg.bind(name, version.min(3), qh, ()));
        }
    }

    fn seat_event(&mut self, seat: &WlSeat, ev: wl_seat::Event, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = ev
            && caps.contains(wl_seat::Capability::Pointer)
            && self.pointer.is_none()
        {
            self.pointer = Some(seat.get_pointer(qh, ()));
        }
    }

    fn pointer_event(&mut self, ev: wl_pointer::Event) {
        if let wl_pointer::Event::Button {
            serial,
            state: WEnum::Value(wl_pointer::ButtonState::Pressed),
            ..
        } = ev
        {
            self.last_button_press_serial = Some(serial);
        }
    }
}

struct DragTest {
    display: Display<KylverState>,
    state: KylverState,
    client: TestClient<DndFocusClient>,
    out1: OutputId,
    out2: OutputId,
}

struct DragOrigin {
    window: TestWindow,
    id: WindowId,
}

impl DragTest {
    fn new() -> Self {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-dnd-focus-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("state");
        let out1 = state.primary_output().expect("out1").id;
        let out2 = state.add_output(OutputSummary {
            name: "DP-2".to_owned(),
            width: 1280,
            height: 720,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 1280,
            y: 0,
            enabled: true,
            ..OutputSummary::default()
        });

        let mut client = TestClient::new(&display, DndFocusClient::default());
        client.pump(&mut display, &mut state, 8);
        let qh = client.handle();
        let cli = &mut client.data;
        let seat = cli.globals.seat();
        let ddm = cli.ddm.as_ref().expect("ddm");
        cli.data_device = Some(ddm.get_data_device(seat, &qh, ()));
        client.pump(&mut display, &mut state, 8);
        Self {
            display,
            state,
            client,
            out1,
            out2,
        }
    }

    fn pump(&mut self) {
        self.client.pump(&mut self.display, &mut self.state, 8);
    }

    fn create_window(&mut self) -> (TestWindow, WindowId) {
        let before: HashSet<WindowId> = self.state.windows.keys().copied().collect();
        let qh = self.client.handle();
        let cli = &self.client.data;
        let window = cli.globals.window(&qh);
        window.surface.commit();
        self.pump();
        let (pool, buf) = self
            .client
            .data
            .globals
            .buffer(&qh, c"kylver-dnd-focus-buf", (400, 300));
        pool.destroy();
        window.attach(&buf);
        self.pump();
        let id = self
            .state
            .windows
            .keys()
            .copied()
            .find(|id| !before.contains(id))
            .expect("mapped window id");
        (window, id)
    }

    fn map_drag_targets(&mut self) -> (DragOrigin, WindowId, WindowId) {
        self.state.dispatch(Action::FocusOutput { id: self.out1 });
        let (window, win_a) = self.create_window();
        let (_b, win_b) = self.create_window();
        self.state.dispatch(Action::FocusOutput { id: self.out2 });
        let (_c, win_c) = self.create_window();
        // Place each window at deterministic non-overlapping floating coordinates.
        for (id, rect) in [
            (win_a, Rect::new(50.0, 50.0, 400.0, 300.0)),
            (win_b, Rect::new(500.0, 50.0, 400.0, 300.0)),
            (win_c, Rect::new(1350.0, 50.0, 400.0, 300.0)),
        ] {
            self.state.dispatch(Action::ToggleFloating { id });
            self.state.dispatch(Action::SetFloatingRect { id, rect });
        }
        settle(&mut self.state);
        (DragOrigin { window, id: win_a }, win_b, win_c)
    }

    fn start_drag(&mut self, origin: &DragOrigin, time_ms: u32) -> WlDataSource {
        self.state.dispatch(Action::FocusWindow { id: origin.id });
        self.client.data.last_button_press_serial = None;
        self.state
            .apply_pointer_motion((200.0, 200.0).into(), time_ms);
        self.state
            .apply_pointer_button(0x110, ButtonState::Pressed, time_ms + 1);
        self.pump();
        let cli = &self.client.data;
        let serial = cli
            .last_button_press_serial
            .expect("press serial on Window A");
        let source = cli
            .ddm
            .as_ref()
            .expect("ddm")
            .create_data_source(&self.client.handle(), ());
        source.offer("text/plain".to_owned());
        cli.data_device.as_ref().expect("data_device").start_drag(
            Some(&source),
            &origin.window.surface,
            None,
            serial,
        );
        self.pump();
        assert!(
            self.state.dnd_active,
            "DnD grab must be active after start_drag"
        );
        source
    }

    fn drop_at_pointer(&mut self, time: u32) {
        self.state
            .apply_pointer_button(0x110, ButtonState::Released, time);
        self.pump();
        assert!(!self.state.dnd_active);
    }

    fn assert_drop_focus(&self, output: OutputId, window: WindowId) {
        assert_eq!(
            self.state.core.focused_output(),
            output,
            "drop must focus the target output"
        );
        assert_eq!(
            self.state.core.focused_window(),
            Some(window),
            "drop must focus the target window"
        );
        assert_eq!(
            self.state.keyboard.current_focus(),
            self.state.focused_window_target(),
            "keyboard focus must follow the drop"
        );
    }

    fn check_window_drops(&mut self, origin: &DragOrigin, win_b: WindowId, win_c: WindowId) {
        let same_output = self.start_drag(origin, 100);
        self.state.apply_pointer_motion((650.0, 200.0).into(), 110);
        assert_eq!(
            self.state.core.focused_window(),
            Some(origin.id),
            "focus must stay on Window A during drag"
        );
        self.drop_at_pointer(120);
        self.assert_drop_focus(self.out1, win_b);
        same_output.destroy();
        let cross_output = self.start_drag(origin, 200);
        self.state.apply_pointer_motion((1500.0, 200.0).into(), 210);
        assert_eq!(
            self.state.core.focused_output(),
            self.out1,
            "focus must stay on out1 during drag"
        );
        assert_eq!(self.state.core.focused_window(), Some(origin.id));
        self.drop_at_pointer(220);
        self.assert_drop_focus(self.out2, win_c);
        cross_output.destroy();
    }

    fn check_empty_workspace_drop(&mut self, origin: &DragOrigin) {
        self.state.dispatch(Action::SwitchWorkspaceOnOutput {
            output: self.out2,
            workspace: 3,
        });
        let source = self.start_drag(origin, 300);
        self.state.apply_pointer_motion((2000.0, 500.0).into(), 310);
        assert_eq!(self.state.core.focused_output(), self.out1);
        self.drop_at_pointer(320);
        assert_eq!(
            self.state.core.focused_output(),
            self.out2,
            "dropping on an empty workspace must switch outputs"
        );
        assert_eq!(
            self.state.core.focused_window(),
            None,
            "empty drop must clear Window A focus"
        );
        source.destroy();
    }

    fn check_cancel(&mut self, origin: &DragOrigin) {
        let source = self.start_drag(origin, 400);
        self.state.apply_pointer_motion((650.0, 200.0).into(), 410);
        self.state.cancel_dnd(SERIAL_COUNTER.next_serial(), 420);
        self.pump();
        assert!(!self.state.dnd_active);
        assert_eq!(self.state.core.focused_output(), self.out1);
        assert_eq!(
            self.state.core.focused_window(),
            Some(origin.id),
            "cancelling DnD via Escape must preserve Window A focus"
        );
        source.destroy();
    }
}

#[test]
fn dnd_drop_updates_output_and_window_focus_across_and_within_outputs() {
    let mut test = DragTest::new();
    let (origin, win_b, win_c) = test.map_drag_targets();
    test.check_window_drops(&origin, win_b, win_c);
    test.check_empty_workspace_drop(&origin);
    test.check_cancel(&origin);
}

#[derive(Default)]
struct FocusClient {
    compositor: Option<WlCompositor>,
    wm_base: Option<XdgWmBase>,
    seat: Option<WlSeat>,
    pointer: Option<WlPointer>,
    entered_coords: Vec<(f64, f64)>,
}

dispatch_event!(FocusClient, WlRegistry, |client, proxy, event, qh| client
    .bind_global(proxy, event, qh));
dispatch_event!(FocusClient, XdgWmBase, |_, wm, event, _| pong(wm, event));
dispatch_event!(FocusClient, XdgSurface, |_, surface, event, _| {
    ack_configure(surface, event)
});
dispatch_event!(FocusClient, WlPointer, |client, _, event, _| client
    .pointer_event(event));
wayland_client::delegate_noop!(FocusClient: ignore WlCompositor);
wayland_client::delegate_noop!(FocusClient: ignore WlSurface);
wayland_client::delegate_noop!(FocusClient: ignore WlSeat);
wayland_client::delegate_noop!(FocusClient: ignore XdgToplevel);

impl FocusClient {
    fn bind_global(&mut self, reg: &WlRegistry, event: wl_registry::Event, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    self.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                }
                "xdg_wm_base" => {
                    self.wm_base = Some(reg.bind(name, version.min(6), qh, ()));
                }
                "wl_seat" => {
                    let seat: WlSeat = reg.bind(name, version.min(7), qh, ());
                    self.pointer = Some(seat.get_pointer(qh, ()));
                    self.seat = Some(seat);
                }
                _ => {}
            }
        }
    }

    fn pointer_event(&mut self, event: wl_pointer::Event) {
        if let wl_pointer::Event::Enter {
            surface_x,
            surface_y,
            ..
        } = event
        {
            self.entered_coords.push((surface_x, surface_y));
        }
    }
}

fn monitor(name: &str, (width, height): (u32, u32), (x, y): (i32, i32)) -> OutputSummary {
    OutputSummary {
        name: name.to_owned(),
        width,
        height,
        x,
        y,
        enabled: true,
        scale_120: 120,
        refresh_mhz: 60_000,
        ..OutputSummary::default()
    }
}

fn assert_center(state: &KylverState, center: (f64, f64)) {
    assert_eq!(state.pointer_location, Point::from(center));
    assert_eq!(state.pointer.current_location(), Point::from(center));
}

fn check_first_enabled_output(state: &mut KylverState) {
    // 2. Removing the initial output so zero independent outputs remain, adding a disabled
    //    output (must NOT center on it), then adding the first independent output at (0, 0)
    //    1600x900 centers on (800.0, 450.0).
    let primary_id = state.primary_output().expect("primary").id;
    assert!(state.remove_output(primary_id).is_some());
    let disabled_id = state.add_output(OutputSummary {
        enabled: false,
        ..monitor("DP-disabled", (800, 600), (5000, 5000))
    });
    assert_eq!(
        state.pointer_location,
        Point::from((800.0, 450.0)),
        "disabled output must not move initial pointer"
    );
    let first_id = state.add_output(monitor("DP-1", (1600, 900), (0, 0)));
    assert_center(state, (800.0, 450.0));
    assert!(state.remove_output(disabled_id).is_some());
    assert!(state.remove_output(first_id).is_some());
}

fn check_explicit_motion(state: &mut KylverState, offset_id: OutputId) {
    // 5. Once user moves the pointer, subsequent add_output and reconfigure_output must NOT
    //    recenter it.
    state.apply_pointer_motion(Point::from((2050.0, 220.0)), 10);
    assert_eq!(state.pointer_location, Point::from((2050.0, 220.0)));
    state.add_output(monitor("DP-3", (1600, 900), (5040, 100)));
    assert_eq!(state.pointer_location, Point::from((2050.0, 220.0)));
    state
        .reconfigure_output(offset_id, monitor("DP-offset", (1400, 800), (1920, 100)))
        .expect("reconfigure primary");
    assert_eq!(
        state.pointer_location,
        Point::from((2050.0, 220.0)),
        "reconfiguring primary output after explicit pointer motion must preserve position"
    );
}

#[test]
fn initial_pointer_centers_on_first_output_and_preserves_explicit_motion() {
    // 1. Fresh KylverState::new centers pointer_location and PointerHandle on the initial
    //    output (1600x900 at (0, 0) -> (800.0, 450.0)).
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-initial-pointer-test".to_owned(),
        Size::new(1600, 900),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    assert_center(&state, (800.0, 450.0));
    check_first_enabled_output(&mut state);
    let mut client = TestClient::new(&display, FocusClient::default());
    client.pump(&mut display, &mut state, 4);
    let offset_id = state.add_output(monitor("DP-offset", (1000, 800), (1920, 100)));
    assert_center(&state, (2420.0, 500.0));
    // Map a window covering the offset output and reconfigure primary output while pointer is
    // still untouched -> pointer centers on updated primary output and enters the surface.
    let data = &client.data;
    let window = TestWindow::new(
        data.compositor.as_ref().expect("compositor"),
        data.wm_base.as_ref().expect("wm"),
        &client.handle(),
    );
    window.surface.commit();
    client.pump(&mut display, &mut state, 4);
    state.configure_primary_output(monitor("DP-offset", (1200, 800), (1920, 100)));
    client.pump(&mut display, &mut state, 4);
    assert_center(&state, (2520.0, 500.0));
    assert!(
        state.pointer.current_focus().is_some(),
        "initial pointer placement must synchronize pointer focus on the surface at center"
    );
    assert!(
        !client.data.entered_coords.is_empty(),
        "client must receive wl_pointer.enter at centered pointer position"
    );
    state.add_output(monitor("HDMI-A-1", (1920, 1080), (3120, 100)));
    assert_eq!(
        state.pointer_location,
        Point::from((2520.0, 500.0)),
        "adding a second output must not jump pointer away from first output"
    );
    check_explicit_motion(&mut state, offset_id);
}
