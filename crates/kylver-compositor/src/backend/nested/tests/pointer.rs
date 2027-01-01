// SPDX-License-Identifier: MIT

use super::*;

#[derive(Default)]
struct MockShellAndPointerClient {
    compositor: Option<wayland_client::protocol::wl_compositor::WlCompositor>,
    seat: Option<wayland_client::protocol::wl_seat::WlSeat>,
    pointer: Option<wayland_client::protocol::wl_pointer::WlPointer>,
    manager:
        Option<kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1>,
    pointer_buttons: Vec<(u32, u32)>,
}

dispatch_event!(
    MockShellAndPointerClient,
    wayland_client::protocol::wl_registry::WlRegistry,
    on_wl_registry
);

impl MockShellAndPointerClient {
    fn on_wl_registry(
        &mut self,
        registry: &wayland_client::protocol::wl_registry::WlRegistry,
        event: wayland_client::protocol::wl_registry::Event,
        qh: &wayland_client::QueueHandle<Self>,
    ) {
        use wayland_client::protocol::{wl_compositor::WlCompositor, wl_registry, wl_seat::WlSeat};
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    self.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(6), qh, ()));
                }
                "wl_seat" => {
                    self.seat = Some(registry.bind::<WlSeat, _, _>(name, version.min(8), qh, ()));
                }
                "kylver_shell_manager_v1" => {
                    use kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1;
                    self.manager = Some(registry.bind::<KylverShellManagerV1, _, _>(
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

wayland_client::delegate_noop!(MockShellAndPointerClient: ignore wayland_client::protocol::wl_compositor::WlCompositor);
wayland_client::delegate_noop!(MockShellAndPointerClient: ignore wayland_client::protocol::wl_surface::WlSurface);
wayland_client::delegate_noop!(MockShellAndPointerClient: ignore kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1);
wayland_client::delegate_noop!(MockShellAndPointerClient: ignore kylver_protocol::wayland::client::kylver_shell_panel_v1::KylverShellPanelV1);
dispatch_event!(
    MockShellAndPointerClient,
    wayland_client::protocol::wl_seat::WlSeat,
    on_wl_seat
);

impl MockShellAndPointerClient {
    fn on_wl_seat(
        &mut self,
        seat: &wayland_client::protocol::wl_seat::WlSeat,
        event: wayland_client::protocol::wl_seat::Event,
        qh: &wayland_client::QueueHandle<Self>,
    ) {
        if let wayland_client::protocol::wl_seat::Event::Capabilities { .. } = event
            && self.pointer.is_none()
        {
            self.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

dispatch_event!(
    MockShellAndPointerClient,
    wayland_client::protocol::wl_pointer::WlPointer,
    on_wl_pointer
);

impl MockShellAndPointerClient {
    fn on_wl_pointer(
        &mut self,
        _: &wayland_client::protocol::wl_pointer::WlPointer,
        event: wayland_client::protocol::wl_pointer::Event,
        _: &wayland_client::QueueHandle<Self>,
    ) {
        if let wayland_client::protocol::wl_pointer::Event::Button {
            button,
            state: btn_state,
            ..
        } = event
        {
            self.pointer_buttons.push((button, btn_state.into()));
        }
    }
}

struct ShellConnection {
    conn: wayland_client::Connection,
    queue: wayland_client::EventQueue<MockShellAndPointerClient>,
    client: MockShellAndPointerClient,
}

impl ShellConnection {
    fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        let Self {
            conn,
            queue,
            client,
        } = self;
        for _ in 0..4 {
            conn.flush().expect("client flush");
            display.dispatch_clients(state).expect("server dispatch");
            display.flush_clients().expect("server flush");
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(client).expect("client dispatch");
        }
    }

    fn ready(&self) -> bool {
        self.client.compositor.is_some()
            && self.client.manager.is_some()
            && self.client.pointer.is_some()
    }
}

fn connect_mock_shell_and_pointer(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> ShellConnection {
    let (server_sock, client_sock) =
        std::os::unix::net::UnixStream::pair().expect("UnixStream::pair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell client");

    let conn = wayland_client::Connection::from_socket(client_sock).expect("client conn");
    let queue = conn.new_event_queue::<MockShellAndPointerClient>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let client = MockShellAndPointerClient::default();
    let mut shell = ShellConnection {
        conn,
        queue,
        client,
    };
    for _ in 0..8 {
        shell.pump(display, state);
        if shell.ready() {
            break;
        }
    }
    let client = &shell.client;
    assert!(client.compositor.is_some(), "wl_compositor must bind");
    assert!(
        client.manager.is_some(),
        "kylver_shell_manager_v1 must bind"
    );
    assert!(client.pointer.is_some(), "wl_pointer must bind");
    shell
}

fn mount_background(
    shell: &ShellConnection,
) -> (
    wayland_client::protocol::wl_surface::WlSurface,
    kylver_protocol::wayland::client::kylver_shell_panel_v1::KylverShellPanelV1,
) {
    use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
        PanelLayer as ClientLayer, PanelRole as ClientRole,
    };

    let qh = shell.queue.handle();
    let client = &shell.client;
    // Mount a Background shell panel covering the entire output so the mock Wayland client's
    // `wl_pointer` has live pointer focus beneath the floating windows.
    let bg_surface = client
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&qh, ());
    let bg_panel = client.manager.as_ref().expect("manager").create_panel(
        &bg_surface,
        None,
        ClientRole::Panel,
        ClientLayer::Background,
        "wallpaper".to_owned(),
        &qh,
        (),
    );
    bg_panel.set_geometry(0, 0, 1280, 720);
    bg_panel.set_visible(1);
    (bg_surface, bg_panel)
}

#[test]
fn ssd_non_grabbing_press_release_and_non_left_click_never_leak_to_clients() {
    let (mut display, mut state) = create_test_state(Size::new(1280, 720));
    state.dispatch(Action::SetAvailableLayouts {
        layouts: vec![
            kylver_core::DEFAULT_LAYOUT_ID.to_owned(),
            kylver_core::FLOATING_LAYOUT_ID.to_owned(),
        ],
        default_layout: kylver_core::FLOATING_LAYOUT_ID.to_owned(),
    });
    let mut shell = connect_mock_shell_and_pointer(&mut display, &mut state);
    let _background = mount_background(&shell);
    shell.pump(&mut display, &mut state);
    // Two non-overlapping floating windows: w1 (unfocused) and w2 (focused).
    let rect1 = Rect::new(80.0, 80.0, 420.0, 280.0);
    let w1 = add_floating_window(&mut state, rect1);
    let rect2 = Rect::new(560.0, 80.0, 420.0, 280.0);
    let w2 = add_floating_window(&mut state, rect2);
    assert_eq!(state.core.focused_window(), Some(w2));

    let tokens = state.theme_store.snapshot().tokens.clone();
    let metrics = SsdMetrics::from_tokens(&tokens);
    let layout1 = compute_titlebar_layout(rect1.width, SsdWindowState::Normal, &metrics);
    let layout2 = compute_titlebar_layout(rect2.width, SsdWindowState::Focused, &metrics);

    let mut input = TestInput::default();
    let adapter = NestedInputAdapter::new(1280, 720, false);

    // 1. Non-left (right) click on unfocused window w1's titlebar focuses w1 and consumes both
    //    press and release without leaking any `wl_pointer::button` event to the client.
    let w1_title_x = f64::from(rect1.x + layout1.title_rect.x + 12.0);
    let w1_title_y = f64::from(rect1.y + layout1.bar_rect.y + layout1.bar_rect.height * 0.5);
    let title = PhysicalPosition::new(w1_title_x, w1_title_y);
    input.apply(&mut state, adapter.translate_cursor_moved(title, 10_000));
    check_click(&mut state, &mut input, &adapter, Click::Titlebar(w1));
    shell.pump(&mut display, &mut state);
    assert!(
        shell.client.pointer_buttons.is_empty(),
        "non-left SSD press/release must not leak wl_pointer::button events to clients: {:?}",
        shell.client.pointer_buttons
    );

    // 2. Non-grabbing left click on w2's SSD float toggle button toggles floating state on
    //    press and consumes its matching release so zero stray `Released` events leak.
    let float_btn = layout2.float_button().expect("float button must fit");
    let float_x = f64::from(rect2.x + float_btn.x + float_btn.width * 0.5);
    let float_y = f64::from(rect2.y + float_btn.y + float_btn.height * 0.5);
    let toggle = PhysicalPosition::new(float_x, float_y);
    input.apply(&mut state, adapter.translate_cursor_moved(toggle, 40_000));
    check_click(&mut state, &mut input, &adapter, Click::FloatToggle(w2));
    shell.pump(&mut display, &mut state);
    assert!(
        shell.client.pointer_buttons.is_empty(),
        "SSD float button press/release must not leak stray wl_pointer::button events: {:?}",
        shell.client.pointer_buttons
    );

    // 3. FocusChanged(false) clears any tracked SSD buttons cleanly.
    input.buttons.record_consumed(BTN_LEFT);
    assert!(!input.buttons.is_empty());
    let _ = input.apply(&mut state, NestedEvent::FocusChanged(false));
    assert!(input.buttons.is_empty());
}

enum Click {
    Titlebar(WindowId),
    FloatToggle(WindowId),
}

fn check_click(
    state: &mut KylverState,
    input: &mut TestInput,
    adapter: &NestedInputAdapter,
    target: Click,
) {
    let (button, press_time, release_time) = match target {
        Click::Titlebar(_) => (MouseButton::Right, 20_000, 30_000),
        Click::FloatToggle(_) => (MouseButton::Left, 50_000, 60_000),
    };
    let press = input.apply(
        state,
        adapter.translate_mouse_button(button, ElementState::Pressed, press_time),
    );
    assert!(press.ssd_consumed);
    match target {
        Click::Titlebar(w1) => {
            assert_eq!(state.core.focused_window(), Some(w1));
            assert!(state.core.active_grab().is_none());
        }
        Click::FloatToggle(w2) => assert!(!state.core.window(w2).expect("w2").floating),
    }

    let release = input.apply(
        state,
        adapter.translate_mouse_button(button, ElementState::Released, release_time),
    );
    assert!(release.ssd_consumed);
    assert!(input.buttons.is_empty());
}

#[test]
fn ssd_pointer_obstruction_distinguishes_above_and_below_window_shell_layers() {
    use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
        PanelLayer as ClientLayer, PanelRole as ClientRole,
    };

    let (mut display, mut state) = create_test_state(Size::new(1280, 720));
    let mut shell = connect_mock_shell_and_pointer(&mut display, &mut state);
    let qh = shell.queue.handle();
    let client = &shell.client;
    let compositor = client.compositor.as_ref().expect("compositor").clone();
    let manager = client.manager.as_ref().expect("manager").clone();

    let mut mounted = Vec::new();
    let specs = [
        (
            "bg",
            ClientLayer::Background,
            ClientRole::Panel,
            (0, 0, 1280, 720),
        ),
        (
            "bottom",
            ClientLayer::Bottom,
            ClientRole::Panel,
            (0, 0, 400, 400),
        ),
        ("bar", ClientLayer::Bar, ClientRole::Panel, (0, 0, 1280, 36)),
        (
            "top",
            ClientLayer::Top,
            ClientRole::Panel,
            (100, 100, 200, 200),
        ),
        (
            "overlay",
            ClientLayer::Overlay,
            ClientRole::Panel,
            (500, 100, 200, 200),
        ),
        (
            "hud",
            ClientLayer::Overlay,
            ClientRole::Hud,
            (800, 100, 200, 200),
        ),
    ];
    for (key, layer, role, (x, y, w, h)) in specs {
        let surf = compositor.create_surface(&qh, ());
        let panel = manager.create_panel(&surf, None, role, layer, key.to_owned(), &qh, ());
        panel.set_geometry(x, y, w, h);
        panel.set_visible(1);
        mounted.push((surf, panel));
    }
    shell.pump(&mut display, &mut state);
    check_shell_obstruction(&mut state);
    drop(mounted);
}

fn check_shell_obstruction(state: &mut KylverState) {
    // Background-only area does NOT obstruct SSD chrome.
    state.pointer_location = (450.0, 500.0).into();
    assert!(!is_ssd_pointer_obstructed(state));

    // Bottom + Background area does NOT obstruct SSD chrome.
    state.pointer_location = (50.0, 200.0).into();
    assert!(!is_ssd_pointer_obstructed(state));

    // Bar, Top, and Overlay panels DO obstruct SSD chrome.
    state.pointer_location = (200.0, 16.0).into();
    assert!(is_ssd_pointer_obstructed(state));

    state.pointer_location = (150.0, 150.0).into();
    assert!(is_ssd_pointer_obstructed(state));

    state.pointer_location = (550.0, 150.0).into();
    assert!(is_ssd_pointer_obstructed(state));

    // Click-through HUD overlay does NOT obstruct SSD chrome.
    state.pointer_location = (850.0, 150.0).into();
    assert!(!is_ssd_pointer_obstructed(state));

    // While a fullscreen window is active, Bar/Top are hidden and do not obstruct, whereas
    // Overlay panels still obstruct.
    let win_id = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: win_id });
    state.dispatch(Action::SetFullscreen {
        id: win_id,
        fullscreen: true,
    });
    state.pointer_location = (200.0, 16.0).into();
    assert!(!is_ssd_pointer_obstructed(state));
    state.pointer_location = (150.0, 150.0).into();
    assert!(!is_ssd_pointer_obstructed(state));
    state.pointer_location = (550.0, 150.0).into();
    assert!(is_ssd_pointer_obstructed(state));
}
