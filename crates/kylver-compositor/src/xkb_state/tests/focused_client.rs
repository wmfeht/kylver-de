// SPDX-License-Identifier: MIT

use std::{os::unix::net::UnixStream, sync::Arc};

use smithay::reexports::wayland_server::Client;
use wayland_client::{
    Connection, EventQueue, QueueHandle, WEnum, delegate_dispatch,
    protocol::{wl_compositor, wl_keyboard, wl_registry, wl_seat, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use super::{Display, KylverState, new_test_state};
use crate::{
    shell_protocol::test_client::{HandleEvent, TestDispatch},
    state::ClientState,
};

#[derive(Default)]
enum Binding {
    #[default]
    OnCapabilities,
    Immediate,
}

#[derive(Default)]
pub(super) struct KbdClient {
    compositor: Option<wl_compositor::WlCompositor>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pub(super) last_modifiers: Option<(u32, u32, u32, u32)>,
    pub(super) modifiers_events: usize,
    binding: Binding,
    pub(super) key_count: usize,
    pub(super) key_events: Vec<(u32, wl_keyboard::KeyState)>,
    pub(super) last_enter_keys: Option<Vec<u32>>,
}

delegate_dispatch!(KbdClient: [wl_registry::WlRegistry: ()] => TestDispatch);
delegate_dispatch!(KbdClient: [xdg_wm_base::XdgWmBase: ()] => TestDispatch);
delegate_dispatch!(KbdClient: [xdg_surface::XdgSurface: ()] => TestDispatch);
delegate_dispatch!(KbdClient: [wl_seat::WlSeat: ()] => TestDispatch);
delegate_dispatch!(KbdClient: [wl_keyboard::WlKeyboard: ()] => TestDispatch);

impl HandleEvent<wl_registry::WlRegistry> for KbdClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&wl_registry::WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    self.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "xdg_wm_base" => {
                    let max_version = match self.binding {
                        Binding::OnCapabilities => 6,
                        Binding::Immediate => 5,
                    };
                    self.wm_base = Some(registry.bind(name, version.min(max_version), qh, ()));
                }
                "wl_seat" => {
                    let seat: wl_seat::WlSeat = registry.bind(name, version.min(7), qh, ());
                    if matches!(self.binding, Binding::Immediate) {
                        self.keyboard = Some(seat.get_keyboard(qh, ()));
                    }
                    self.seat = Some(seat);
                }
                _ => {}
            }
        }
    }
}

wayland_client::delegate_noop!(KbdClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(KbdClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(KbdClient: ignore xdg_toplevel::XdgToplevel);

impl HandleEvent<xdg_wm_base::XdgWmBase> for KbdClient {
    fn handle(
        &mut self,
        event: xdg_wm_base::Event,
        (): &(),
        (wm_base, _): (&xdg_wm_base::XdgWmBase, &QueueHandle<Self>),
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl HandleEvent<xdg_surface::XdgSurface> for KbdClient {
    fn handle(
        &mut self,
        event: xdg_surface::Event,
        (): &(),
        (xdg_surf, _): (&xdg_surface::XdgSurface, &QueueHandle<Self>),
    ) {
        let xdg_surface::Event::Configure { serial } = event else {
            return;
        };
        xdg_surf.ack_configure(serial);
    }
}

impl HandleEvent<wl_seat::WlSeat> for KbdClient {
    fn handle(
        &mut self,
        event: wl_seat::Event,
        (): &(),
        (seat, qh): (&wl_seat::WlSeat, &QueueHandle<Self>),
    ) {
        if matches!(event, wl_seat::Event::Capabilities { .. }) && self.keyboard.is_none() {
            self.keyboard = Some(seat.get_keyboard(qh, ()));
        }
    }
}

impl HandleEvent<wl_keyboard::WlKeyboard> for KbdClient {
    fn handle(
        &mut self,
        event: wl_keyboard::Event,
        (): &(),
        _: (&wl_keyboard::WlKeyboard, &QueueHandle<Self>),
    ) {
        match event {
            wl_keyboard::Event::Enter { keys, .. } => {
                let decoded = keys
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(u32::from_ne_bytes)
                    .collect();
                self.last_enter_keys = Some(decoded);
            }
            wl_keyboard::Event::Key {
                key, state: value, ..
            } => {
                self.key_count += 1;
                if let WEnum::Value(key_state) = value {
                    self.key_events.push((key, key_state));
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                self.last_modifiers = Some((mods_depressed, mods_latched, mods_locked, group));
                self.modifiers_events += 1;
            }
            _ => {}
        }
    }
}

pub(super) struct FocusedClient {
    _toplevel: xdg_toplevel::XdgToplevel,
    _xdg_surface: xdg_surface::XdgSurface,
    _surface: wl_surface::WlSurface,
    _registry: wl_registry::WlRegistry,
    pub(super) client: KbdClient,
    transport: Transport,
}

struct Transport {
    queue: EventQueue<KbdClient>,
    conn: Connection,
    _server_client: Client,
    display: Display<KylverState>,
}

impl FocusedClient {
    pub(super) fn for_resume() -> (Self, KylverState) {
        Self::connect(Binding::OnCapabilities)
    }

    pub(super) fn for_pause() -> (Self, KylverState) {
        Self::connect(Binding::Immediate)
    }

    fn connect(binding: Binding) -> (Self, KylverState) {
        let (display, mut state) = new_test_state();
        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");

        let conn = Connection::from_socket(client_sock).expect("connect client");
        let queue = conn.new_event_queue::<KbdClient>();
        let qh = queue.handle();
        let mut client = KbdClient {
            binding,
            ..KbdClient::default()
        };
        let _registry = conn.display().get_registry(&qh, ());
        let mut transport = Transport {
            queue,
            conn,
            _server_client,
            display,
        };
        transport.pump(&mut state, &mut client);
        let compositor = client.compositor.clone().expect("wl_compositor bound");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base bound");
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let _toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        transport.pump(&mut state, &mut client);
        (
            Self {
                _toplevel,
                _xdg_surface: xdg_surface,
                _surface: surface,
                _registry,
                client,
                transport,
            },
            state,
        )
    }

    pub(super) fn pump(&mut self, state: &mut KylverState) {
        self.transport.pump(state, &mut self.client);
    }
}

impl Transport {
    fn pump(&mut self, state: &mut KylverState, client: &mut KbdClient) {
        let rounds = match client.binding {
            Binding::OnCapabilities => 4,
            Binding::Immediate => 8,
        };
        for _ in 0..rounds {
            let _ = self.conn.flush();
            client
                .binding
                .check(self.display.dispatch_clients(state), "dispatch server");
            client
                .binding
                .check(self.display.flush_clients(), "flush server");
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            let pending = self.queue.dispatch_pending(client);
            client.binding.check(pending, "dispatch client");
        }
    }
}

impl Binding {
    // Resume tests require successful dispatch; the pause test pumps best-effort.
    fn check<T, E: std::fmt::Debug>(&self, result: Result<T, E>, operation: &str) {
        if matches!(self, Self::OnCapabilities) {
            result.expect(operation);
        }
    }
}
