// SPDX-License-Identifier: MIT

use std::collections::{HashSet, VecDeque};
use std::os::unix::net::UnixStream;

use kylver_compositor::state::{ClientState, KylverState};
use smithay::reexports::wayland_server::{Client, Display};
use tear_host::Failure;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_keyboard, wl_pointer, wl_region, wl_registry, wl_seat, wl_shm,
    wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::{
    pointer_constraints::zv1::client::{
        zwp_confined_pointer_v1::{self, ZwpConfinedPointerV1},
        zwp_locked_pointer_v1::{self, ZwpLockedPointerV1},
        zwp_pointer_constraints_v1::ZwpPointerConstraintsV1,
    },
    security_context::v1::client::{
        wp_security_context_manager_v1::WpSecurityContextManagerV1,
        wp_security_context_v1::WpSecurityContextV1,
    },
};
use wayland_protocols::xdg::{
    activation::v1::client::{
        xdg_activation_token_v1::{self, XdgActivationTokenV1},
        xdg_activation_v1::XdgActivationV1,
    },
    shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::XdgWmBase,
    },
};

use kylver_tear_support::wayland::{ShmBuffer, pong_wm_base};
use kylver_tear_support::wl_dispatch;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientRole {
    Normal,
    Sandboxed,
    TrustedShell,
}

pub enum ActiveConstraint {
    Locked(ZwpLockedPointerV1),
    Confined(ZwpConfinedPointerV1),
}

impl ActiveConstraint {
    pub fn destroy(self) {
        match self {
            Self::Locked(l) => l.destroy(),
            Self::Confined(c) => c.destroy(),
        }
    }
}

pub struct SeatWindow {
    pub title: String,
    pub surface: wl_surface::WlSurface,
    pub xdg_surface: XdgSurface,
    pub toplevel: XdgToplevel,
    pub buffer: Option<ShmBuffer>,
    pub mapped: bool,
    pub constraint: Option<ActiveConstraint>,
}

impl SeatWindow {
    pub fn destroy(mut self) {
        if let Some(c) = self.constraint.take() {
            c.destroy();
        }
        self.destroy_surface_only();
    }

    pub fn destroy_surface_only(self) -> Option<ActiveConstraint> {
        self.toplevel.destroy();
        self.xdg_surface.destroy();
        if let Some(buf) = self.buffer {
            buf.destroy();
        }
        self.surface.destroy();
        self.constraint
    }
}

#[derive(Default)]
pub struct ConstraintEvents {
    pub active: bool,
    pub activations: usize,
    pub deactivations: usize,
}

impl ConstraintEvents {
    pub fn mark_active(&mut self, active: bool) {
        self.active = active;
        if active {
            self.activations += 1;
        } else {
            self.deactivations += 1;
        }
    }
}

#[derive(Default)]
pub struct SeatSecClientData {
    pub globals: HashSet<String>,
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub shm: Option<wl_shm::WlShm>,
    pub wm_base: Option<XdgWmBase>,
    pub seat: Option<wl_seat::WlSeat>,
    pub pointer: Option<wl_pointer::WlPointer>,
    pub keyboard: Option<wl_keyboard::WlKeyboard>,
    pub activation: Option<XdgActivationV1>,
    pub pointer_constraints: Option<ZwpPointerConstraintsV1>,
    pub security_ctx_mgr: Option<WpSecurityContextManagerV1>,
    pub pending_configure_serial: Option<u32>,
    pub window_activated: bool,
    pub pointer_entered: bool,
    pub last_button_press_serial: Option<u32>,
    pub keyboard_entered: bool,
    pub minted_tokens: VecDeque<String>,
    pub lock: ConstraintEvents,
    pub confine: ConstraintEvents,
}

pub struct ConnectedSeatClient {
    pub role: ClientRole,
    pub _server_client: Option<Client>,
    pub conn: Connection,
    pub queue: EventQueue<SeatSecClientData>,
    pub qh: QueueHandle<SeatSecClientData>,
    pub data: SeatSecClientData,
    pub window: Option<SeatWindow>,
    pub orphaned_constraints: Vec<ActiveConstraint>,
    pub expected_protocol_error: bool,
}

impl ConnectedSeatClient {
    pub fn connect_pair(
        display: &mut Display<KylverState>,
        role: ClientRole,
    ) -> Result<Self, Failure> {
        let client_state = match role {
            ClientRole::Normal => ClientState::default(),
            ClientRole::TrustedShell => ClientState::trusted_shell(),
            ClientRole::Sandboxed => {
                return Err(Failure::assert(
                    "sandbox-role",
                    "sandboxed clients must connect through security context listener",
                ));
            }
        };
        let (server_client, conn) =
            kylver_tear_support::wayland::insert_pair_client(display, client_state)?;
        Ok(Self::from_connection(role, Some(server_client), conn))
    }

    pub fn connect_stream(role: ClientRole, stream: UnixStream) -> Result<Self, Failure> {
        let conn = Connection::from_socket(stream).map_err(|e| {
            Failure::assert("sandbox-conn", format!("Connection::from_socket: {e}"))
        })?;
        Ok(Self::from_connection(role, None, conn))
    }

    fn from_connection(role: ClientRole, server_client: Option<Client>, conn: Connection) -> Self {
        let queue = conn.new_event_queue::<SeatSecClientData>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        Self {
            role,
            _server_client: server_client,
            conn,
            queue,
            qh,
            data: SeatSecClientData::default(),
            window: None,
            orphaned_constraints: Vec::new(),
            expected_protocol_error: false,
        }
    }
}

wl_dispatch!(SeatSecClientData, wl_registry::WlRegistry, () => on_registry(proxy, queue));
wl_dispatch!(SeatSecClientData, XdgWmBase, () => pong_wm_base(proxy));
wl_dispatch!(SeatSecClientData, XdgSurface, () => on_xdg_surface);
wl_dispatch!(SeatSecClientData, XdgToplevel, () => on_xdg_toplevel);
wl_dispatch!(SeatSecClientData, wl_seat::WlSeat, () => on_seat(proxy, queue));
wl_dispatch!(SeatSecClientData, wl_pointer::WlPointer, () => on_pointer);
wl_dispatch!(SeatSecClientData, wl_keyboard::WlKeyboard, () => on_keyboard);
wl_dispatch!(SeatSecClientData, XdgActivationTokenV1, () => on_activation_token);
wl_dispatch!(SeatSecClientData, ZwpLockedPointerV1, () => on_locked_pointer);
wl_dispatch!(SeatSecClientData, ZwpConfinedPointerV1, () => on_confined_pointer);

fn on_registry(
    state: &mut SeatSecClientData,
    event: wl_registry::Event,
    reg: &wl_registry::WlRegistry,
    qh: &QueueHandle<SeatSecClientData>,
) {
    let wl_registry::Event::Global {
        name,
        interface,
        version,
    } = event
    else {
        return;
    };
    state.globals.insert(interface.clone());
    match interface.as_str() {
        "wl_compositor" => state.compositor = Some(reg.bind(name, version.min(6), qh, ())),
        "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
        "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
        "wl_seat" => state.seat = Some(reg.bind(name, version.min(7), qh, ())),
        "xdg_activation_v1" => state.activation = Some(reg.bind(name, version.min(1), qh, ())),
        "zwp_pointer_constraints_v1" => {
            state.pointer_constraints = Some(reg.bind(name, version.min(1), qh, ()));
        }
        "wp_security_context_manager_v1" => {
            state.security_ctx_mgr = Some(reg.bind(name, version.min(1), qh, ()));
        }
        _ => {}
    }
}

fn on_xdg_surface(state: &mut SeatSecClientData, event: xdg_surface::Event) {
    if let xdg_surface::Event::Configure { serial } = event {
        state.pending_configure_serial = Some(serial);
    }
}

fn on_xdg_toplevel(state: &mut SeatSecClientData, event: xdg_toplevel::Event) {
    if let xdg_toplevel::Event::Configure { states, .. } = event {
        state.window_activated = states
            .as_chunks::<4>()
            .0
            .iter()
            .any(|&chunk| u32::from_ne_bytes(chunk) == xdg_toplevel::State::Activated as u32);
    }
}

fn on_seat(
    state: &mut SeatSecClientData,
    event: wl_seat::Event,
    seat: &wl_seat::WlSeat,
    qh: &QueueHandle<SeatSecClientData>,
) {
    let wl_seat::Event::Capabilities {
        capabilities: WEnum::Value(caps),
    } = event
    else {
        return;
    };
    if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
        state.pointer = Some(seat.get_pointer(qh, ()));
    }
    if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
        state.keyboard = Some(seat.get_keyboard(qh, ()));
    }
}

fn on_pointer(state: &mut SeatSecClientData, event: wl_pointer::Event) {
    match event {
        wl_pointer::Event::Enter { .. } => state.pointer_entered = true,
        wl_pointer::Event::Leave { .. } => state.pointer_entered = false,
        wl_pointer::Event::Button {
            serial,
            state: WEnum::Value(wl_pointer::ButtonState::Pressed),
            ..
        } => state.last_button_press_serial = Some(serial),
        _ => {}
    }
}

fn on_keyboard(state: &mut SeatSecClientData, event: wl_keyboard::Event) {
    match event {
        wl_keyboard::Event::Enter { .. } => state.keyboard_entered = true,
        wl_keyboard::Event::Leave { .. } => state.keyboard_entered = false,
        _ => {}
    }
}

fn on_activation_token(state: &mut SeatSecClientData, event: xdg_activation_token_v1::Event) {
    if let xdg_activation_token_v1::Event::Done { token } = event {
        state.minted_tokens.push_back(token);
    }
}

fn on_locked_pointer(state: &mut SeatSecClientData, event: zwp_locked_pointer_v1::Event) {
    match event {
        zwp_locked_pointer_v1::Event::Locked => state.lock.mark_active(true),
        zwp_locked_pointer_v1::Event::Unlocked => state.lock.mark_active(false),
        _ => {}
    }
}

fn on_confined_pointer(state: &mut SeatSecClientData, event: zwp_confined_pointer_v1::Event) {
    match event {
        zwp_confined_pointer_v1::Event::Confined => state.confine.mark_active(true),
        zwp_confined_pointer_v1::Event::Unconfined => state.confine.mark_active(false),
        _ => {}
    }
}

delegate_noop!(SeatSecClientData: ignore wl_compositor::WlCompositor);
delegate_noop!(SeatSecClientData: ignore wl_surface::WlSurface);
delegate_noop!(SeatSecClientData: ignore wl_region::WlRegion);
delegate_noop!(SeatSecClientData: ignore wl_shm::WlShm);
delegate_noop!(SeatSecClientData: ignore wl_shm_pool::WlShmPool);
delegate_noop!(SeatSecClientData: ignore wl_buffer::WlBuffer);
delegate_noop!(SeatSecClientData: ignore XdgActivationV1);
delegate_noop!(SeatSecClientData: ignore ZwpPointerConstraintsV1);
delegate_noop!(SeatSecClientData: ignore WpSecurityContextManagerV1);
delegate_noop!(SeatSecClientData: ignore WpSecurityContextV1);
