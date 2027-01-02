// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

use kylver_compositor::security_context::SecurityContextHost;
use kylver_compositor::state::{ClientState, KylverState};
use kylver_protocol::wayland::client::{
    xdg_session_manager_v1::{Reason, Request as ManagerRequest, XdgSessionManagerV1},
    xdg_session_v1::{self, XdgSessionV1},
    xdg_toplevel_session_v1::{self, XdgToplevelSessionV1},
};
use smithay::reexports::wayland_server::{Client, Display};
use tear_host::Failure;
use wayland_client::backend::protocol::ProtocolError;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
    wl_data_source, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::security_context::v1::client::wp_security_context_manager_v1::WpSecurityContextManagerV1;
use wayland_protocols::xdg::dialog::v1::client::{
    xdg_dialog_v1::XdgDialogV1, xdg_wm_dialog_v1::XdgWmDialogV1,
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::XdgWmBase,
};
use wayland_protocols::xdg::toplevel_drag::v1::client::{
    xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1, xdg_toplevel_drag_v1::XdgToplevelDragV1,
};
use wayland_protocols::xdg::toplevel_tag::v1::client::xdg_toplevel_tag_manager_v1::XdgToplevelTagManagerV1;

use kylver_tear_support::wayland::{
    ShmBuffer, create_shm_buffer, insert_pair_client, pong_wm_base, pump_client_once,
    pump_server_only,
};

pub const APP_PLAIN: &str = "org.tear.SessionPlain";
pub const APP_TILED_RULE: &str = "org.tear.SessionTiledRule";
pub const APP_FLOAT_RULE: &str = "org.tear.SessionFloatRule";
pub const APP_SETTINGS: &str = "org.kylver.Settings";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireEvent {
    SessionCreated {
        tag: u64,
        session_id: String,
    },
    SessionRestored {
        tag: u64,
    },
    SessionReplaced {
        tag: u64,
    },
    ToplevelRestored {
        tl_tag: u64,
    },
    ToplevelConfigure {
        xdg_surface_id: u32,
        width: i32,
        height: i32,
        states: Vec<u32>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigureSnapshot {
    pub serial: u32,
    pub width: i32,
    pub height: i32,
    pub states: Vec<u32>,
    pub count: u32,
}

#[derive(Default)]
pub struct SessionClientData {
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub shm: Option<wl_shm::WlShm>,
    pub wm_base: Option<XdgWmBase>,
    pub wm_dialog: Option<XdgWmDialogV1>,
    pub tag_mgr: Option<XdgToplevelTagManagerV1>,
    pub sec_ctx_mgr: Option<WpSecurityContextManagerV1>,
    pub seat: Option<wl_seat::WlSeat>,
    pub pointer: Option<wl_pointer::WlPointer>,
    pub ddm: Option<wl_data_device_manager::WlDataDeviceManager>,
    pub drag_mgr: Option<XdgToplevelDragManagerV1>,
    pub last_press_serial: Option<u32>,
    pub session_mgr_global: Option<(u32, u32)>,
    pub session_mgr: Option<XdgSessionManagerV1>,
    pub events: Vec<WireEvent>,
    pub created_by_tag: HashMap<u64, String>,
    pub restored_sessions: HashMap<u64, u32>,
    pub replaced_sessions: HashMap<u64, u32>,
    pub restored_toplevels: HashMap<u64, u32>,
    pending_tl_cfg: HashMap<u32, (i32, i32, Vec<u32>)>,
    pub configures_by_xdg_surface: HashMap<u32, ConfigureSnapshot>,
    pub first_configure_by_xdg_surface: HashMap<u32, (i32, i32, Vec<u32>)>,
    xdg_surface_to_toplevel: HashMap<u32, u32>,
    toplevel_to_xdg_surface: HashMap<u32, u32>,
}

impl SessionClientData {
    pub fn register_toplevel_ids(&mut self, xdg_surface_id: u32, toplevel_id: u32) {
        self.xdg_surface_to_toplevel
            .insert(xdg_surface_id, toplevel_id);
        self.toplevel_to_xdg_surface
            .insert(toplevel_id, xdg_surface_id);
    }

    pub fn unregister_toplevel_ids(&mut self, xdg_surface_id: u32) {
        if let Some(tl_id) = self.xdg_surface_to_toplevel.remove(&xdg_surface_id) {
            self.toplevel_to_xdg_surface.remove(&tl_id);
            self.pending_tl_cfg.remove(&tl_id);
        }
        self.configures_by_xdg_surface.remove(&xdg_surface_id);
        self.first_configure_by_xdg_surface.remove(&xdg_surface_id);
    }
}

fn on_registry(
    state: &mut SessionClientData,
    event: wl_registry::Event,
    reg: &wl_registry::WlRegistry,
    qh: &QueueHandle<SessionClientData>,
) {
    if let wl_registry::Event::Global {
        name,
        interface,
        version,
    } = event
    {
        match interface.as_str() {
            "wl_compositor" => state.compositor = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
            "xdg_wm_dialog_v1" => state.wm_dialog = Some(reg.bind(name, version.min(1), qh, ())),
            "xdg_toplevel_tag_manager_v1" => {
                state.tag_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "wp_security_context_manager_v1" => {
                state.sec_ctx_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "wl_seat" => {
                state.seat = Some(reg.bind(name, version.min(5), qh, ()));
            }
            "wl_data_device_manager" => {
                state.ddm = Some(reg.bind(name, version.min(3), qh, ()));
            }
            "xdg_toplevel_drag_manager_v1" => {
                state.drag_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "xdg_session_manager_v1" => {
                state.session_mgr_global = Some((name, version));
                state.session_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

fn on_seat(
    state: &mut SessionClientData,
    event: wl_seat::Event,
    seat: &wl_seat::WlSeat,
    qh: &QueueHandle<SessionClientData>,
) {
    if let wl_seat::Event::Capabilities { capabilities } = event
        && let WEnum::Value(caps) = capabilities
        && caps.contains(wl_seat::Capability::Pointer)
        && state.pointer.is_none()
    {
        state.pointer = Some(seat.get_pointer(qh, ()));
    }
}

fn on_pointer(state: &mut SessionClientData, event: wl_pointer::Event) {
    if let wl_pointer::Event::Button {
        serial,
        state: WEnum::Value(wl_pointer::ButtonState::Pressed),
        ..
    } = event
    {
        state.last_press_serial = Some(serial);
    }
}

fn on_xdg_surface(state: &mut SessionClientData, event: xdg_surface::Event, proxy: &XdgSurface) {
    if let xdg_surface::Event::Configure { serial } = event {
        let xs_id = proxy.id().protocol_id();
        let tl_cfg = state
            .xdg_surface_to_toplevel
            .get(&xs_id)
            .and_then(|tl_id| state.pending_tl_cfg.remove(tl_id));
        let entry = state.configures_by_xdg_surface.entry(xs_id).or_default();
        entry.serial = serial;
        if let Some((w, h, states)) = tl_cfg {
            state
                .first_configure_by_xdg_surface
                .entry(xs_id)
                .or_insert_with(|| (w, h, states.clone()));
            entry.width = w;
            entry.height = h;
            entry.states = states;
        }
        entry.count = entry.count.saturating_add(1);
        proxy.ack_configure(serial);
    }
}

fn on_xdg_toplevel(state: &mut SessionClientData, event: xdg_toplevel::Event, proxy: &XdgToplevel) {
    if let xdg_toplevel::Event::Configure {
        width,
        height,
        states,
    } = event
    {
        let parsed: Vec<u32> = states
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_ne_bytes(*c))
            .collect();
        let tl_id = proxy.id().protocol_id();
        state
            .pending_tl_cfg
            .insert(tl_id, (width, height, parsed.clone()));
        let xdg_surface_id = state
            .toplevel_to_xdg_surface
            .get(&tl_id)
            .copied()
            .unwrap_or(0);
        state.events.push(WireEvent::ToplevelConfigure {
            xdg_surface_id,
            width,
            height,
            states: parsed,
        });
    }
}

impl wayland_client::Dispatch<XdgSessionV1, u64> for SessionClientData {
    fn event(
        state: &mut Self,
        _proxy: &XdgSessionV1,
        event: xdg_session_v1::Event,
        tag: &u64,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            xdg_session_v1::Event::Created { session_id } => {
                state.created_by_tag.insert(*tag, session_id.clone());
                state.events.push(WireEvent::SessionCreated {
                    tag: *tag,
                    session_id,
                });
            }
            xdg_session_v1::Event::Restored => {
                *state.restored_sessions.entry(*tag).or_default() += 1;
                state.events.push(WireEvent::SessionRestored { tag: *tag });
            }
            xdg_session_v1::Event::Replaced => {
                *state.replaced_sessions.entry(*tag).or_default() += 1;
                state.events.push(WireEvent::SessionReplaced { tag: *tag });
            }
            _ => {}
        }
    }
}

impl wayland_client::Dispatch<XdgToplevelSessionV1, u64> for SessionClientData {
    fn event(
        state: &mut Self,
        _proxy: &XdgToplevelSessionV1,
        event: xdg_toplevel_session_v1::Event,
        tl_tag: &u64,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel_session_v1::Event::Restored = event {
            *state.restored_toplevels.entry(*tl_tag).or_default() += 1;
            state
                .events
                .push(WireEvent::ToplevelRestored { tl_tag: *tl_tag });
        }
    }
}

kylver_tear_support::wl_dispatch!(SessionClientData, wl_registry::WlRegistry, () => on_registry(proxy, queue));
kylver_tear_support::wl_dispatch!(SessionClientData, wl_seat::WlSeat, () => on_seat(proxy, queue));
kylver_tear_support::wl_dispatch!(SessionClientData, wl_pointer::WlPointer, () => on_pointer);
kylver_tear_support::wl_dispatch!(SessionClientData, XdgWmBase, () => pong_wm_base(proxy));
kylver_tear_support::wl_dispatch!(SessionClientData, XdgSurface, () => on_xdg_surface(proxy));
kylver_tear_support::wl_dispatch!(SessionClientData, XdgToplevel, () => on_xdg_toplevel(proxy));

delegate_noop!(SessionClientData: ignore wl_compositor::WlCompositor);
delegate_noop!(SessionClientData: ignore wl_shm::WlShm);
delegate_noop!(SessionClientData: ignore wl_shm_pool::WlShmPool);
delegate_noop!(SessionClientData: ignore wl_buffer::WlBuffer);
delegate_noop!(SessionClientData: ignore wl_surface::WlSurface);
delegate_noop!(SessionClientData: ignore wl_data_device_manager::WlDataDeviceManager);
delegate_noop!(SessionClientData: ignore wl_data_device::WlDataDevice);
delegate_noop!(SessionClientData: ignore wl_data_source::WlDataSource);
delegate_noop!(SessionClientData: ignore wl_data_offer::WlDataOffer);
delegate_noop!(SessionClientData: ignore XdgWmDialogV1);
delegate_noop!(SessionClientData: ignore XdgDialogV1);
delegate_noop!(SessionClientData: ignore XdgToplevelTagManagerV1);
delegate_noop!(SessionClientData: ignore XdgToplevelDragManagerV1);
delegate_noop!(SessionClientData: ignore XdgToplevelDragV1);
delegate_noop!(SessionClientData: ignore WpSecurityContextManagerV1);
delegate_noop!(
    SessionClientData: ignore
        wayland_protocols::wp::security_context::v1::client::wp_security_context_v1::WpSecurityContextV1
);
delegate_noop!(SessionClientData: ignore XdgSessionManagerV1);

pub struct ToplevelHandle {
    pub surface: wl_surface::WlSurface,
    pub xdg_surface: XdgSurface,
    pub toplevel: XdgToplevel,
    pub dialog: Option<XdgDialogV1>,
    pub shm: Option<ShmBuffer>,
    pub xdg_surface_id: u32,
}

impl ToplevelHandle {
    pub fn destroy_all(mut self, data: &mut SessionClientData) {
        data.unregister_toplevel_ids(self.xdg_surface_id);
        if let Some(dialog) = self.dialog.take() {
            dialog.destroy();
        }
        self.toplevel.destroy();
        self.xdg_surface.destroy();
        self.surface.destroy();
        if let Some(shm) = self.shm.take() {
            shm.destroy();
        }
    }
}

pub struct SandboxSpec<'a> {
    pub sock_path: &'a Path,
    pub engine: &'a str,
    pub app_id: &'a str,
    pub instance_id: &'a str,
}

pub struct ConnectedSessionClient {
    pub _server_client: Option<Client>,
    pub _close_write: Option<UnixStream>,
    pub conn: Connection,
    pub queue: EventQueue<SessionClientData>,
    pub qh: QueueHandle<SessionClientData>,
    pub data: SessionClientData,
    pub registry: wl_registry::WlRegistry,
    next_tag: u64,
}

impl ConnectedSessionClient {
    pub fn connect_pair(display: &mut Display<KylverState>) -> Result<Self, Failure> {
        let (server_client, conn) = insert_pair_client(display, ClientState::default())?;
        Ok(Self::from_connection(Some(server_client), None, conn))
    }

    pub fn connect_stream(stream: UnixStream, close_write: UnixStream) -> Result<Self, Failure> {
        let conn = Connection::from_socket(stream)
            .map_err(|e| Failure::assert("client-conn", format!("Connection::from_socket: {e}")))?;
        Ok(Self::from_connection(None, Some(close_write), conn))
    }

    fn from_connection(
        server_client: Option<Client>,
        close_write: Option<UnixStream>,
        conn: Connection,
    ) -> Self {
        let queue: EventQueue<SessionClientData> = conn.new_event_queue();
        let qh = queue.handle();
        let display_proxy = conn.display();
        let registry = display_proxy.get_registry(&qh, ());
        Self {
            _server_client: server_client,
            _close_write: close_write,
            conn,
            queue,
            qh,
            data: SessionClientData::default(),
            registry,
            next_tag: 1,
        }
    }

    pub fn connect_sandboxed(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        sec_host: &mut SecurityContextHost,
        creator: &mut Self,
        spec: SandboxSpec<'_>,
    ) -> Result<Self, Failure> {
        let sec_mgr = creator.data.sec_ctx_mgr.clone().ok_or_else(|| {
            Failure::assert("sec-ctx-mgr", "missing wp_security_context_manager_v1")
        })?;
        let listener = UnixListener::bind(spec.sock_path)
            .map_err(|e| Failure::assert("sec-bind", format!("bind {:?}: {e}", spec.sock_path)))?;
        let (close_read, close_write) = UnixStream::pair()
            .map_err(|e| Failure::assert("sec-pair", format!("UnixStream::pair: {e}")))?;
        let ctx = sec_mgr.create_listener(listener.as_fd(), close_read.as_fd(), &creator.qh, ());
        ctx.set_sandbox_engine(spec.engine.to_owned());
        ctx.set_app_id(spec.app_id.to_owned());
        ctx.set_instance_id(spec.instance_id.to_owned());
        ctx.commit();
        ctx.destroy();
        drop(listener);
        drop(close_read);

        let dh = display.handle();
        sec_host.poll(state, &dh);
        if let Some(err) = creator.pump_with(display, state) {
            return Err(Failure::assert(
                "sec-creator-err",
                format!("creator error: {err}"),
            ));
        }
        sec_host.poll(state, &dh);

        let stream = UnixStream::connect(spec.sock_path).map_err(|e| {
            Failure::assert("sec-connect", format!("connect {:?}: {e}", spec.sock_path))
        })?;
        let mut sbx = Self::connect_stream(stream, close_write)?;
        for _ in 0..8 {
            sec_host.poll(state, &dh);
            let _ = sbx.conn.flush();
            pump_server_only(display, state);
            if let Some(err) = pump_client_once(&sbx.conn, &mut sbx.queue, &mut sbx.data) {
                return Err(Failure::assert("sec-client-err", err));
            }
        }
        Ok(sbx)
    }

    pub fn alloc_tag(&mut self) -> u64 {
        let tag = self.next_tag;
        self.next_tag = self.next_tag.saturating_add(1);
        tag
    }

    pub fn rebind_session_manager(&mut self) -> Result<XdgSessionManagerV1, Failure> {
        let (name, version) = self.data.session_mgr_global.ok_or_else(|| {
            Failure::assert(
                "missing-session-mgr-global",
                "xdg_session_manager_v1 global not advertised",
            )
        })?;
        let mgr: XdgSessionManagerV1 = self.registry.bind(name, version.min(1), &self.qh, ());
        self.data.session_mgr = Some(mgr.clone());
        Ok(mgr)
    }

    pub fn get_session(
        &mut self,
        reason: Reason,
        session_id: Option<&str>,
    ) -> Result<(u64, XdgSessionV1), Failure> {
        let mgr = self.data.session_mgr.clone().ok_or_else(|| {
            Failure::assert("missing-session-mgr", "xdg_session_manager_v1 not bound")
        })?;
        let tag = self.alloc_tag();
        let sess = mgr.get_session(reason, session_id.map(str::to_owned), &self.qh, tag);
        Ok((tag, sess))
    }

    pub fn get_session_raw_reason(
        &mut self,
        raw_reason: u32,
        session_id: Option<&str>,
    ) -> Result<(u64, XdgSessionV1), Failure> {
        let mgr = self.data.session_mgr.clone().ok_or_else(|| {
            Failure::assert("missing-session-mgr", "xdg_session_manager_v1 not bound")
        })?;
        let tag = self.alloc_tag();
        let sess = mgr
            .send_constructor::<XdgSessionV1>(
                ManagerRequest::GetSession {
                    reason: WEnum::Unknown(raw_reason),
                    session_id: session_id.map(str::to_owned),
                },
                self.qh.make_data::<XdgSessionV1, _>(tag),
            )
            .map_err(|e| Failure::assert("send-raw-reason", format!("{e}")))?;
        Ok((tag, sess))
    }

    pub fn create_toplevel(
        &mut self,
        app_id: Option<&str>,
        title: Option<&str>,
        tag: Option<&str>,
    ) -> Result<ToplevelHandle, Failure> {
        let comp = self
            .data
            .compositor
            .as_ref()
            .ok_or_else(|| Failure::assert("no-comp", "missing wl_compositor"))?;
        let wm = self
            .data
            .wm_base
            .as_ref()
            .ok_or_else(|| Failure::assert("no-wm", "missing xdg_wm_base"))?;
        let surface = comp.create_surface(&self.qh, ());
        let xdg_surface = wm.get_xdg_surface(&surface, &self.qh, ());
        let toplevel = xdg_surface.get_toplevel(&self.qh, ());
        if let Some(app_id) = app_id {
            toplevel.set_app_id(app_id.to_owned());
        }
        if let Some(title) = title {
            toplevel.set_title(title.to_owned());
        }
        if let Some(tag) = tag
            && let Some(tag_mgr) = self.data.tag_mgr.as_ref()
        {
            tag_mgr.set_toplevel_tag(&toplevel, tag.to_owned());
        }
        let xdg_surface_id = xdg_surface.id().protocol_id();
        self.data
            .register_toplevel_ids(xdg_surface_id, toplevel.id().protocol_id());
        Ok(ToplevelHandle {
            surface,
            xdg_surface,
            toplevel,
            dialog: None,
            shm: None,
            xdg_surface_id,
        })
    }

    pub fn attach_and_commit(
        &mut self,
        handle: &mut ToplevelHandle,
        width: i32,
        height: i32,
    ) -> Result<(), Failure> {
        let shm = self
            .data
            .shm
            .as_ref()
            .ok_or_else(|| Failure::assert("no-shm", "missing wl_shm"))?;
        let old = handle.shm.take();
        let next = create_shm_buffer(shm, &self.qh, width, height)?;
        handle.surface.attach(Some(&next.buffer), 0, 0);
        handle.surface.damage_buffer(0, 0, next.width, next.height);
        handle.surface.commit();
        handle.shm = Some(next);
        if let Some(prev) = old {
            prev.destroy();
        }
        Ok(())
    }

    pub fn pump_with(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> Option<String> {
        let mut err = None;
        for _ in 0..8 {
            let _ = self.conn.flush();
            pump_server_only(display, state);
            if let Some(e) = pump_client_once(&self.conn, &mut self.queue, &mut self.data)
                && err.is_none()
            {
                err = Some(e);
            }
        }
        err
    }

    pub fn protocol_error(&self) -> Option<ProtocolError> {
        self.conn.protocol_error()
    }
}

pub fn pump_many(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    sec_host: &mut SecurityContextHost,
    clients: &mut [&mut ConnectedSessionClient],
) -> Option<String> {
    let mut err = None;
    let dh = display.handle();
    for _ in 0..8 {
        for cli in clients.iter() {
            let _ = cli.conn.flush();
        }
        sec_host.poll(state, &dh);
        pump_server_only(display, state);
        for cli in clients.iter_mut() {
            if let Some(e) = pump_client_once(&cli.conn, &mut cli.queue, &mut cli.data)
                && err.is_none()
            {
                err = Some(e);
            }
        }
    }
    err
}
