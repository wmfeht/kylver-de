// SPDX-License-Identifier: MIT

use std::{os::unix::net::UnixStream, sync::Arc};

use kylver_core::{Size, WindowId};
use smithay::reexports::wayland_server::{Client, Display};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_registry, wl_subcompositor, wl_subsurface,
        wl_surface,
    },
};
use wayland_protocols::wp::{
    single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1,
    viewporter::client::{wp_viewport, wp_viewporter},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use crate::state::{ClientState, KylverState};

#[derive(Default)]
struct MiniClient {
    compositor: Option<wl_compositor::WlCompositor>,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    spb: Option<wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1>,
    last_configure_serial: Option<u32>,
    frame_done_count: usize,
}

// As in the nested backend tests, adapt Wayland's unit-data callbacks to client methods.
macro_rules! dispatch_event {
    ($proxy:ty, $handler:ident) => {
        impl Dispatch<$proxy, ()> for MiniClient {
            fn event(
                state: &mut Self,
                proxy: &$proxy,
                event: <$proxy as wayland_client::Proxy>::Event,
                _: &(),
                _: &Connection,
                queue: &QueueHandle<Self>,
            ) {
                state.$handler(proxy, event, queue);
            }
        }
    };
}

dispatch_event!(wl_registry::WlRegistry, bind_global);
dispatch_event!(xdg_wm_base::XdgWmBase, reply_to_ping);
dispatch_event!(xdg_surface::XdgSurface, ack_configure);
dispatch_event!(wl_callback::WlCallback, count_frame);
delegate_noop!(MiniClient: ignore wl_compositor::WlCompositor);
delegate_noop!(MiniClient: ignore wl_subcompositor::WlSubcompositor);
delegate_noop!(MiniClient: ignore wl_surface::WlSurface);
delegate_noop!(MiniClient: ignore wl_subsurface::WlSubsurface);
delegate_noop!(MiniClient: ignore xdg_toplevel::XdgToplevel);
delegate_noop!(MiniClient: ignore wp_viewporter::WpViewporter);
delegate_noop!(MiniClient: ignore wp_viewport::WpViewport);
delegate_noop!(MiniClient: ignore wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1);
delegate_noop!(MiniClient: ignore wl_buffer::WlBuffer);

impl MiniClient {
    fn bind_global(
        &mut self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => {
                self.compositor = Some(registry.bind(name, version.min(6), qh, ()));
            }
            "wl_subcompositor" => {
                self.subcompositor = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "xdg_wm_base" => {
                self.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
            }
            "wp_viewporter" => {
                self.viewporter = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "wp_single_pixel_buffer_manager_v1" => {
                self.spb = Some(registry.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }

    fn reply_to_ping(
        &mut self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }

    fn ack_configure(
        &mut self,
        xdg_surf: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surf.ack_configure(serial);
            self.last_configure_serial = Some(serial);
        }
    }

    fn count_frame(
        &mut self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            self.frame_done_count += 1;
        }
    }
}

struct ViewportFixture {
    _registry: wl_registry::WlRegistry,
    client: MiniClient,
    queue: EventQueue<MiniClient>,
    conn: Connection,
    _server_client: Client,
    state: KylverState,
    display: Display<KylverState>,
}

impl ViewportFixture {
    fn new() -> Self {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let state = KylverState::new(
            display.handle(),
            "kylver-viewport-committed-size-test".to_owned(),
            Size::new(3840, 2160),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");

        let conn = Connection::from_socket(client_sock).expect("connect client");
        let queue = conn.new_event_queue::<MiniClient>();
        let qh = queue.handle();
        let client = MiniClient::default();

        let _registry = conn.display().get_registry(&qh, ());
        let mut fixture = Self {
            _registry,
            client,
            queue,
            conn,
            _server_client,
            state,
            display,
        };
        fixture.pump();
        fixture
    }

    fn pump(&mut self) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            self.display
                .dispatch_clients(&mut self.state)
                .expect("dispatch server");
            self.display.flush_clients().expect("flush server");
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            self.queue
                .dispatch_pending(&mut self.client)
                .expect("dispatch client");
        }
    }

    fn committed_size(&self, id: WindowId) -> Size {
        self.state
            .core
            .window(id)
            .expect("core window")
            .committed_size
    }

    fn check_child_frame_callback(
        &mut self,
        surface: &wl_surface::WlSurface,
        compositor: &wl_compositor::WlCompositor,
        subcompositor: &wl_subcompositor::WlSubcompositor,
    ) {
        assert!(!self.state.has_pending_frame_callbacks());
        let qh = self.queue.handle();
        let child_surface = compositor.create_surface(&qh, ());
        let _subsurface = subcompositor.get_subsurface(&child_surface, surface, &qh, ());
        let _cb = child_surface.frame(&qh, ());
        child_surface.commit();
        surface.commit();
        self.pump();

        assert!(
            self.state.has_pending_frame_callbacks(),
            "has_pending_frame_callbacks must detect pending callbacks on child subsurfaces"
        );
        self.state.send_frame_callbacks();
        assert!(
            !self.state.has_pending_frame_callbacks(),
            "has_pending_frame_callbacks must clear once send_frame_callbacks drains them"
        );
        self.pump();
        assert_eq!(self.client.frame_done_count, 1);
    }
}

#[test]
fn committed_size_honors_viewport_and_xdg_geometry_over_single_pixel_buffer() {
    let mut fixture = ViewportFixture::new();
    let qh = fixture.queue.handle();
    let client = &fixture.client;
    let compositor = client.compositor.clone().expect("wl_compositor bound");
    let subcompositor = client
        .subcompositor
        .clone()
        .expect("wl_subcompositor bound");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base bound");
    let viewporter = client.viewporter.clone().expect("wp_viewporter bound");
    let spb = client
        .spb
        .clone()
        .expect("wp_single_pixel_buffer_manager_v1 bound");

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    fixture.pump();
    assert!(
        fixture.client.last_configure_serial.is_some(),
        "initial xdg_surface configure must be sent"
    );

    // Simulate Chromium delegated overlay mode: attach a 1x1 `wp_single_pixel_buffer_v1`
    // stretched to 1920x1080 via `wp_viewport.set_destination`.
    let viewport = viewporter.get_viewport(&surface, &qh, ());
    viewport.set_destination(1920, 1080);
    let one_px = spb.create_u32_rgba_buffer(0, 0, 0, u32::MAX, &qh, ());
    surface.attach(Some(&one_px), 0, 0);
    surface.commit();
    fixture.pump();

    let win_id = *fixture
        .state
        .windows
        .keys()
        .next()
        .expect("toplevel registered");
    assert_eq!(
        fixture.committed_size(win_id),
        Size::new(1920, 1080),
        "committed_size must use wp_viewport destination size instead of 1x1 raw buffer size"
    );

    // When `xdg_surface.set_window_geometry` is set, it takes precedence even with a 1x1 buffer.
    xdg_surface.set_window_geometry(10, 10, 1600, 900);
    surface.commit();
    fixture.pump();
    assert_eq!(
        fixture.committed_size(win_id),
        Size::new(1600, 900),
        "committed_size must honor xdg_surface.set_window_geometry"
    );

    fixture.check_child_frame_callback(&surface, &compositor, &subcompositor);
}
