// SPDX-License-Identifier: MIT

use super::*;
use crate::{monitors::TearingPolicy, xwayland::ManagedWindow};
use kylver_core::{
    Action, CloseOverviewMode, GesturePhase, KeyModifiers, OutputInsets, OverviewDirection,
    OverviewItemId, Rect, StashSuspendState,
};
use kylver_luau::{FocusPolicy, WorkspaceLayoutConfig};
use kylver_protocol::ipc::{CaptureAction, CaptureAudioMode, CaptureTarget, OutputSummary};
use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Device, Event, InputBackend,
        InputEvent, KeyState, PointerAxisEvent, ProximityState, TabletToolCapabilities,
        TabletToolEvent, TabletToolProximityEvent, TabletToolTipEvent, TabletToolTipState,
        TouchEvent,
    },
    input::{SeatHandler, keyboard::XkbConfig, pointer::MotionEvent},
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{Display, backend::ClientData, protocol::wl_output},
    },
    utils::{SERIAL_COUNTER, Transform},
    wayland::{
        security_context::SecurityContext,
        xdg_activation::{XdgActivationToken, XdgActivationTokenData},
    },
};
use std::{os::unix::net::UnixStream, sync::Arc, time::Duration};
use wayland_client::{
    Proxy, QueueHandle, delegate_noop,
    protocol::{
        wl_compositor::WlCompositor, wl_registry, wl_seat::WlSeat,
        wl_surface::WlSurface as ClientSurface,
    },
};
use wayland_protocols::xdg::{
    activation::v1::client::{xdg_activation_token_v1, xdg_activation_v1::XdgActivationV1},
    shell::client::{xdg_surface, xdg_toplevel as client_toplevel, xdg_wm_base},
};

// Wayland fixes the six-argument Dispatch::event signature. These synchronous clients
// only need the proxy, event and user data, plus child registration for factory events.
macro_rules! desktop_event {
    ($proxy:ty, $data:ty => $handler:ident $(; $child:item)?) => {
        impl wayland_client::Dispatch<$proxy, $data> for DesktopProtoClient {
            fn event(
                state: &mut Self,
                proxy: &$proxy,
                event: <$proxy as wayland_client::Proxy>::Event,
                data: &$data,
                _: &wayland_client::Connection,
                _: &wayland_client::QueueHandle<Self>,
            ) {
                state.$handler(proxy, event, data);
            }
            $($child)?
        }
    };
}

mod activation;
mod alpha_modifier;
mod background_effect;
mod commits_and_frames;
mod dialog_floating;
mod frame_pacing;
mod gestures;
mod ghost_launch_routing;
mod hdr_input;
mod keyboard;
mod layout_and_config;
mod modal_stash;
mod modals_and_bell;
mod outputs;
mod overview;
mod pointer_axis;
mod pointer_constraints;
mod pointer_dnd_and_init;
mod pointer_focus;
mod pointer_warp;
mod session_management;
mod shortcuts_inhibit;
mod stash;
mod stash_overview_rescue;
mod stash_resume;
mod subsurface_commits;
mod system_bell;
mod tablet_delivery;
mod tablet_pressure;
mod toplevel_drag;
mod toplevel_icon;
mod toplevel_tag;
mod touch;
mod universal_copy_paste;
mod wayland_toplevel;
#[cfg(debug_assertions)]
mod window_binding;

fn test_state(name: &str, size: Size) -> (Display<KylverState>, KylverState) {
    let display = Display::new().expect("display");
    let state = KylverState::new(
        display.handle(),
        name.to_owned(),
        size,
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    (display, state)
}

fn desktop(name: &str, size: Size) -> (Display<KylverState>, KylverState, DesktopClient) {
    let (mut display, mut state) = test_state(name, size);
    let client = DesktopClient::connect(&mut display, &mut state, ClientState::default());
    (display, state, client)
}

type ConfigureEvent = ((i32, i32), Vec<u32>);

#[derive(Default)]
struct DesktopProtoClient {
    globals: HashMap<String, (u32, u32)>,
    configure_count: usize,
    close_count: usize,
    last_size: (i32, i32),
    last_states: Vec<u32>,
    configure_history: Vec<ConfigureEvent>,
    toplevel_configure_history: HashMap<u32, Vec<ConfigureEvent>>,
    shell_commands: Vec<(u32, String, String, String)>,
    tokens: Vec<String>,
    frames: commits_and_frames::FrameEvents,
}

delegate_noop!(DesktopProtoClient: ignore WlCompositor);
delegate_noop!(DesktopProtoClient: ignore ClientSurface);
delegate_noop!(DesktopProtoClient: ignore WlSeat);
delegate_noop!(DesktopProtoClient: ignore XdgActivationV1);
desktop_event!(wl_registry::WlRegistry, () => global);
desktop_event!(xdg_wm_base::XdgWmBase, () => ping);
desktop_event!(xdg_surface::XdgSurface, () => configure);
desktop_event!(client_toplevel::XdgToplevel, () => toplevel_configure);
desktop_event!(xdg_activation_token_v1::XdgActivationTokenV1, () => token_done);

impl DesktopProtoClient {
    fn global(&mut self, _: &wl_registry::WlRegistry, event: wl_registry::Event, (): &()) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            self.globals.insert(interface, (name, version));
        }
    }

    fn ping(&mut self, wm: &xdg_wm_base::XdgWmBase, event: xdg_wm_base::Event, (): &()) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }

    fn configure(&mut self, surface: &xdg_surface::XdgSurface, event: xdg_surface::Event, (): &()) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            self.configure_count += 1;
        }
    }

    fn toplevel_configure(
        &mut self,
        toplevel: &client_toplevel::XdgToplevel,
        event: client_toplevel::Event,
        (): &(),
    ) {
        match event {
            client_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                self.last_size = (width, height);
                let parsed_states: Vec<u32> = states
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(u32::from_ne_bytes)
                    .collect();
                self.configure_history
                    .push(((width, height), parsed_states.clone()));
                self.toplevel_configure_history
                    .entry(toplevel.id().protocol_id())
                    .or_default()
                    .push(((width, height), parsed_states.clone()));
                self.last_states = parsed_states;
            }
            client_toplevel::Event::Close => {
                self.close_count += 1;
            }
            _ => {}
        }
    }

    fn token_done(
        &mut self,
        _: &xdg_activation_token_v1::XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        (): &(),
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            self.tokens.push(token);
        }
    }
}

struct DesktopClient {
    server: smithay::reexports::wayland_server::Client,
    conn: wayland_client::Connection,
    registry: wl_registry::WlRegistry,
    queue: wayland_client::EventQueue<DesktopProtoClient>,
    events: DesktopProtoClient,
}

impl DesktopClient {
    fn connect(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        data: ClientState,
    ) -> Self {
        let (srv, cli) = UnixStream::pair().expect("socketpair");
        let server = display
            .handle()
            .insert_client(srv, Arc::new(data))
            .expect("insert client");
        let conn = wayland_client::Connection::from_socket(cli).expect("connect");
        let queue = conn.new_event_queue();
        let registry = conn.display().get_registry(&queue.handle(), ());
        let mut client = Self {
            server,
            conn,
            registry,
            queue,
            events: DesktopProtoClient::default(),
        };
        client.pump(display, state);
        client
    }

    fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        for _ in 0..5 {
            self.conn.flush().expect("flush client");
            display.dispatch_clients(state).expect("dispatch server");
            state.flush_display_clients(display).expect("flush server");
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            self.queue
                .dispatch_pending(&mut self.events)
                .expect("dispatch client");
        }
    }

    fn bind<I: Proxy + 'static>(&self, max_version: u32) -> I
    where
        DesktopProtoClient: wayland_client::Dispatch<I, ()>,
    {
        let interface = I::interface().name;
        let &(name, version) = self
            .events
            .globals
            .get(interface)
            .unwrap_or_else(|| panic!("missing {interface}"));
        self.registry
            .bind(name, version.min(max_version), &self.queue.handle(), ())
    }

    fn shell(&self, compositor_version: u32, shell_version: u32) -> DesktopShell {
        DesktopShell {
            compositor: self.bind(compositor_version),
            wm_base: self.bind(shell_version),
            qh: self.queue.handle(),
        }
    }

    fn map(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        window: &ClientWindow,
    ) -> WindowId {
        use smithay::reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface};
        window.surface.commit();
        self.pump(display, state);
        let surface: WlSurface = self
            .server
            .object_from_protocol_id(&display.handle(), window.surface.id().protocol_id())
            .expect("server surface");
        state.surface_to_window[&surface.id()]
    }
}

struct DesktopShell {
    compositor: WlCompositor,
    wm_base: xdg_wm_base::XdgWmBase,
    qh: QueueHandle<DesktopProtoClient>,
}

struct ClientWindow {
    surface: ClientSurface,
    xdg: xdg_surface::XdgSurface,
    top: client_toplevel::XdgToplevel,
}

impl DesktopShell {
    fn window(&self) -> ClientWindow {
        let surface = self.compositor.create_surface(&self.qh, ());
        let xdg = self.wm_base.get_xdg_surface(&surface, &self.qh, ());
        let top = xdg.get_toplevel(&self.qh, ());
        ClientWindow { surface, xdg, top }
    }
}
