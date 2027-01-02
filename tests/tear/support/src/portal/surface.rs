// SPDX-License-Identifier: MIT

use kylver_compositor::state::ClientState;
use kylver_core::Action;
use smithay::reexports::wayland_server::Resource;
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_keyboard::{self, KeyState as WlKeyState, WlKeyboard},
    wl_pointer::{self, ButtonState as WlButtonState, WlPointer},
    wl_registry::{self, WlRegistry},
    wl_seat::{self, WlSeat},
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
    zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1},
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
    xdg_wm_base::XdgWmBase,
};

use super::{CompositorServer, PortalPeer};
use crate::wayland::{OwnedShmBuffer, ShmSpec, create_owned_shm_buffer, pong_wm_base};

#[derive(Clone, Copy)]
pub struct SurfaceSpec {
    pub app_id: &'static str,
    pub title: &'static str,
    pub buffer: ShmSpec,
    pub pointer: (f64, f64),
}

#[derive(Default)]
pub struct SurfaceClientData {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    seat: Option<WlSeat>,
    inhibit_mgr: Option<ZwpKeyboardShortcutsInhibitManagerV1>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    pub configured: bool,
    pub key_events: Vec<(u32, bool)>,
    pub button_events: Vec<(u32, bool)>,
    pub motion_events: Vec<(f64, f64)>,
    pub axis_events: Vec<(u32, f64)>,
    pub axis_discrete_events: Vec<(u32, i32)>,
    pub pointer_frames: usize,
    pub inhibitor_active: bool,
}

impl Dispatch<WlRegistry, ()> for SurfaceClientData {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wl_shm" if state.shm.is_none() => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" if state.wm_base.is_none() => {
                    state.wm_base = Some(registry.bind(name, version.min(2), qh, ()));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "zwp_keyboard_shortcuts_inhibit_manager_v1" if state.inhibit_mgr.is_none() => {
                    state.inhibit_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

crate::wl_dispatch!(SurfaceClientData, XdgWmBase, () => pong_wm_base(proxy));

impl Dispatch<XdgSurface, ()> for SurfaceClientData {
    fn event(
        state: &mut Self,
        surf: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surf.ack_configure(serial);
            state.configured = true;
        }
    }
}

impl Dispatch<WlSeat, ()> for SurfaceClientData {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
        }
    }
}

impl Dispatch<WlKeyboard, ()> for SurfaceClientData {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key {
            key,
            state: WEnum::Value(st),
            ..
        } = event
        {
            state.key_events.push((key, st == WlKeyState::Pressed));
        }
    }
}

impl Dispatch<WlPointer, ()> for SurfaceClientData {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => state.motion_events.push((surface_x, surface_y)),
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(st),
                ..
            } => state
                .button_events
                .push((button, st == WlButtonState::Pressed)),
            wl_pointer::Event::Axis {
                axis: WEnum::Value(ax),
                value,
                ..
            } => state.axis_events.push((ax as u32, value)),
            wl_pointer::Event::AxisDiscrete {
                axis: WEnum::Value(ax),
                discrete,
            } => state.axis_discrete_events.push((ax as u32, discrete)),
            wl_pointer::Event::Frame => state.pointer_frames += 1,
            _ => {}
        }
    }
}

impl Dispatch<ZwpKeyboardShortcutsInhibitorV1, ()> for SurfaceClientData {
    fn event(
        state: &mut Self,
        _: &ZwpKeyboardShortcutsInhibitorV1,
        event: zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => state.inhibitor_active = true,
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => state.inhibitor_active = false,
            _ => {}
        }
    }
}

delegate_noop!(SurfaceClientData: ignore WlCompositor);
delegate_noop!(SurfaceClientData: ignore WlShm);
delegate_noop!(SurfaceClientData: ignore WlShmPool);
delegate_noop!(SurfaceClientData: ignore WlBuffer);
delegate_noop!(SurfaceClientData: ignore WlSurface);
delegate_noop!(SurfaceClientData: ignore XdgToplevel);
delegate_noop!(SurfaceClientData: ignore ZwpKeyboardShortcutsInhibitManagerV1);

impl SurfaceClientData {
    pub fn clear(&mut self) {
        self.motion_events.clear();
        self.button_events.clear();
        self.axis_events.clear();
        self.axis_discrete_events.clear();
        self.pointer_frames = 0;
        self.key_events.clear();
    }
}

pub struct SurfacePeer {
    peer: PortalPeer<SurfaceClientData>,
    surface: WlSurface,
    xdg_surface: XdgSurface,
    toplevel: XdgToplevel,
    buffer: OwnedShmBuffer,
    inhibitor: Option<ZwpKeyboardShortcutsInhibitorV1>,
}

fn map_toplevel(
    peer: &mut PortalPeer<SurfaceClientData>,
    server: &mut CompositorServer,
    spec: SurfaceSpec,
) -> Result<(WlSurface, XdgSurface, XdgToplevel, OwnedShmBuffer), String> {
    let compositor = peer
        .data
        .compositor
        .clone()
        .ok_or("missing wl_compositor")?;
    let shm = peer.data.shm.clone().ok_or("missing wl_shm")?;
    let wm = peer.data.wm_base.clone().ok_or("missing xdg_wm_base")?;
    let surface = compositor.create_surface(&peer.qh, ());
    let xdg_surface = wm.get_xdg_surface(&surface, &peer.qh, ());
    let toplevel = xdg_surface.get_toplevel(&peer.qh, ());
    toplevel.set_app_id(spec.app_id.to_owned());
    toplevel.set_title(spec.title.to_owned());
    surface.commit();
    for _ in 0..6 {
        peer.pump_round(server)?;
        if peer.data.configured {
            break;
        }
    }
    let buffer = create_owned_shm_buffer(&shm, &peer.qh, spec.buffer)?;
    surface.attach(Some(&buffer.buffer), 0, 0);
    surface.damage_buffer(0, 0, buffer.width, buffer.height);
    surface.commit();
    peer.pump_rounds(server, 6)?;
    Ok((surface, xdg_surface, toplevel, buffer))
}

fn focus_surface(
    peer: &PortalPeer<SurfaceClientData>,
    server: &mut CompositorServer,
    surface: &WlSurface,
) -> Result<(), String> {
    let target_proto_id = surface.id().protocol_id();
    let target_client_id = peer.server_client.id();
    let window_id = server
        .state
        .windows
        .iter()
        .find_map(|(&wid, w)| {
            let surf = w.wl_surface()?;
            let same_client = surf.client().is_some_and(|c| c.id() == target_client_id);
            (same_client && surf.id().protocol_id() == target_proto_id).then_some(wid)
        })
        .ok_or_else(|| "mapped surface window not found in compositor".to_owned())?;
    server.state.dispatch(Action::FocusWindow { id: window_id });
    Ok(())
}

impl SurfacePeer {
    pub fn connect_and_focus(
        server: &mut CompositorServer,
        spec: SurfaceSpec,
    ) -> Result<Self, String> {
        let mut peer =
            PortalPeer::connect(server, ClientState::default(), SurfaceClientData::default())?;
        let (surface, xdg_surface, toplevel, buffer) = map_toplevel(&mut peer, server, spec)?;
        focus_surface(&peer, server, &surface)?;
        server.state.apply_pointer_motion(spec.pointer.into(), 1);
        peer.pump_rounds(server, 4)?;
        peer.data.clear();
        Ok(Self {
            peer,
            surface,
            xdg_surface,
            toplevel,
            buffer,
            inhibitor: None,
        })
    }

    pub fn set_inhibit(&mut self, enable: bool) -> Result<(), String> {
        if enable {
            if self.inhibitor.is_none() {
                let mgr = self
                    .peer
                    .data
                    .inhibit_mgr
                    .as_ref()
                    .ok_or("missing zwp_keyboard_shortcuts_inhibit_manager_v1")?;
                let seat = self.peer.data.seat.as_ref().ok_or("missing wl_seat")?;
                self.inhibitor =
                    Some(mgr.inhibit_shortcuts(&self.surface, seat, &self.peer.qh, ()));
            }
        } else if let Some(inh) = self.inhibitor.take() {
            inh.destroy();
            self.peer.data.inhibitor_active = false;
        }
        Ok(())
    }

    pub fn clear(&mut self) {
        self.peer.data.clear();
    }

    pub fn teardown(&mut self, server: &mut CompositorServer) {
        if let Some(inh) = self.inhibitor.take() {
            inh.destroy();
        }
        self.surface.attach(None, 0, 0);
        self.surface.commit();
        self.toplevel.destroy();
        self.xdg_surface.destroy();
        self.surface.destroy();
        self.buffer.buffer.destroy();
        self.buffer.pool.destroy();
        self.peer.flush_out();
        let _ = server.pump_once();
    }
}

impl std::ops::Deref for SurfacePeer {
    type Target = PortalPeer<SurfaceClientData>;

    fn deref(&self) -> &Self::Target {
        &self.peer
    }
}

impl std::ops::DerefMut for SurfacePeer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.peer
    }
}
