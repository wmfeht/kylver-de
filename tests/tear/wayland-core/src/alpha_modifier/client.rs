// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::os::unix::net::UnixStream;

use kylver_compositor::state::{ClientState, KylverState};
use smithay::reexports::wayland_server::{Client, Display};
use tear_host::Failure;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_subcompositor, wl_subsurface,
    wl_surface,
};
use wayland_client::{Connection, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::wp::alpha_modifier::v1::client::{
    wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1, wp_alpha_modifier_v1::WpAlphaModifierV1,
};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1::WpSecurityContextManagerV1,
    wp_security_context_v1::WpSecurityContextV1,
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup::{self, XdgPopup},
    xdg_positioner::XdgPositioner,
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
    xdg_wm_base::XdgWmBase,
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::ZwlrLayerShellV1,
    zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
};

use serde::{Deserialize, Serialize};

use kylver_tear_support::wayland::{ShmBuffer, insert_pair_client, pong_wm_base};
use kylver_tear_support::wl_dispatch;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FactorPreset {
    Unset,
    Zero,
    Quarter,
    Half,
    ThreeQuarter,
    NearOne,
    NearOneRoundsToOne,
    Max,
}

impl FactorPreset {
    pub const SETTABLE: [Self; 7] = [
        Self::Zero,
        Self::Quarter,
        Self::Half,
        Self::ThreeQuarter,
        Self::NearOne,
        Self::NearOneRoundsToOne,
        Self::Max,
    ];

    pub const fn raw_arg(self) -> Option<u32> {
        match self {
            Self::Unset => None,
            Self::Zero => Some(0),
            Self::Quarter => Some(0x4000_0000),
            Self::Half => Some(0x8000_0000),
            Self::ThreeQuarter => Some(0xC000_0000),
            Self::NearOne => Some(u32::MAX - 500),
            Self::NearOneRoundsToOne => Some(u32::MAX - 1),
            Self::Max => Some(u32::MAX),
        }
    }
}

pub fn expected_multiplier_f32(raw: Option<u32>) -> f32 {
    match raw {
        None | Some(u32::MAX) => 1.0,
        Some(v) => ((v as f64) / (u32::MAX as f64)).clamp(0.0, 1.0) as f32,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueuedSubCommit {
    pub factor: Option<u32>,
    pub mapped: bool,
}

#[derive(Clone, Debug)]
pub struct SurfaceModel {
    pub has_modifier: bool,
    pub pending_factor: Option<u32>,
    pub committed_factor: Option<u32>,
    pub pending_mapped: bool,
    pub committed_mapped: bool,
    pub queued_commits: Vec<QueuedSubCommit>,
    pub is_sync_subsurface: bool,
}

impl SurfaceModel {
    pub fn new(mapped: bool, is_sync_subsurface: bool) -> Self {
        Self {
            has_modifier: false,
            pending_factor: None,
            committed_factor: None,
            pending_mapped: mapped,
            committed_mapped: mapped,
            queued_commits: Vec::new(),
            is_sync_subsurface,
        }
    }

    pub fn pending_alpha_differs(&self) -> bool {
        self.pending_factor.unwrap_or(u32::MAX) != self.committed_factor.unwrap_or(u32::MAX)
    }

    pub fn expected_committed_f32(&self) -> f32 {
        expected_multiplier_f32(self.committed_factor)
    }

    pub fn is_committed_non_opaque(&self) -> bool {
        self.expected_committed_f32() < 1.0
    }
}

pub struct TrackedToplevel {
    pub wl_surface: wl_surface::WlSurface,
    pub xdg_surface: XdgSurface,
    pub toplevel: XdgToplevel,
    pub buffer: ShmBuffer,
    pub alpha: Option<WpAlphaModifierSurfaceV1>,
    pub model: SurfaceModel,
}

impl TrackedToplevel {
    pub fn destroy(self) {
        if let Some(alpha) = self.alpha {
            alpha.destroy();
        }
        self.toplevel.destroy();
        self.xdg_surface.destroy();
        self.buffer.destroy();
        self.wl_surface.destroy();
    }
}

pub struct TrackedPopup {
    pub wl_surface: wl_surface::WlSurface,
    pub xdg_surface: XdgSurface,
    pub popup: XdgPopup,
    pub positioner: XdgPositioner,
    pub buffer: ShmBuffer,
    pub alpha: Option<WpAlphaModifierSurfaceV1>,
    pub model: SurfaceModel,
}

impl TrackedPopup {
    pub fn destroy(self) {
        if let Some(alpha) = self.alpha {
            alpha.destroy();
        }
        self.popup.destroy();
        self.xdg_surface.destroy();
        self.positioner.destroy();
        self.buffer.destroy();
        self.wl_surface.destroy();
    }
}

pub struct TrackedLayerSurface {
    pub wl_surface: wl_surface::WlSurface,
    pub layer_surface: ZwlrLayerSurfaceV1,
    pub buffer: ShmBuffer,
    pub alpha: Option<WpAlphaModifierSurfaceV1>,
    pub overlay: bool,
    pub model: SurfaceModel,
}

impl TrackedLayerSurface {
    pub fn destroy(self) {
        if let Some(alpha) = self.alpha {
            alpha.destroy();
        }
        self.layer_surface.destroy();
        self.buffer.destroy();
        self.wl_surface.destroy();
    }
}

pub struct TrackedSubsurface {
    pub wl_surface: wl_surface::WlSurface,
    pub subsurface: wl_subsurface::WlSubsurface,
    pub buffer: ShmBuffer,
    pub alpha: Option<WpAlphaModifierSurfaceV1>,
    pub model: SurfaceModel,
}

impl TrackedSubsurface {
    pub fn destroy(self) {
        if let Some(alpha) = self.alpha {
            alpha.destroy();
        }
        self.subsurface.destroy();
        self.buffer.destroy();
        self.wl_surface.destroy();
    }
}

pub struct TrackedBareSurface {
    pub wl_surface: wl_surface::WlSurface,
    pub buffer: ShmBuffer,
    pub alpha: Option<WpAlphaModifierSurfaceV1>,
    pub model: SurfaceModel,
}

impl TrackedBareSurface {
    pub fn destroy(self) {
        if let Some(alpha) = self.alpha {
            alpha.destroy();
        }
        self.buffer.destroy();
        self.wl_surface.destroy();
    }
}

#[derive(Default)]
pub struct AlphaClientData {
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub shm: Option<wl_shm::WlShm>,
    pub subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    pub wm_base: Option<XdgWmBase>,
    pub layer_shell: Option<ZwlrLayerShellV1>,
    pub sec_ctx_mgr: Option<WpSecurityContextManagerV1>,
    pub alpha_global: Option<(u32, u32)>,
    pub alpha_mgr: Option<WpAlphaModifierV1>,
    pub xdg_serials: HashMap<u32, u32>,
    pub layer_serials: HashMap<u32, u32>,
    pub popup_done: bool,
}

pub struct ConnectedAlphaClient {
    pub server_client: Option<Client>,
    pub conn: Connection,
    pub registry: wl_registry::WlRegistry,
    pub queue: EventQueue<AlphaClientData>,
    pub qh: QueueHandle<AlphaClientData>,
    pub data: AlphaClientData,
    pub extra_mgrs: Vec<WpAlphaModifierV1>,
    pub toplevel: Option<TrackedToplevel>,
    pub popup: Option<TrackedPopup>,
    pub layer: Option<TrackedLayerSurface>,
    pub subsurface: Option<TrackedSubsurface>,
    pub bare: Option<TrackedBareSurface>,
}

impl ConnectedAlphaClient {
    pub fn connect_pair(display: &mut Display<KylverState>) -> Result<Self, Failure> {
        let (server_client, conn) = insert_pair_client(display, ClientState::default())?;
        Ok(Self::from_conn(Some(server_client), conn))
    }

    pub fn connect_stream(stream: UnixStream) -> Result<Self, Failure> {
        let conn = Connection::from_socket(stream)
            .map_err(|e| Failure::assert("sbx-conn", format!("Connection::from_socket: {e}")))?;
        Ok(Self::from_conn(None, conn))
    }

    fn from_conn(server_client: Option<Client>, conn: Connection) -> Self {
        let queue = conn.new_event_queue::<AlphaClientData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        Self {
            server_client,
            conn,
            registry,
            queue,
            qh,
            data: AlphaClientData::default(),
            extra_mgrs: Vec::new(),
            toplevel: None,
            popup: None,
            layer: None,
            subsurface: None,
            bare: None,
        }
    }

    pub fn destroy_all_surfaces(&mut self) {
        if let Some(sub) = self.subsurface.take() {
            sub.destroy();
        }
        if let Some(popup) = self.popup.take() {
            popup.destroy();
        }
        if let Some(tl) = self.toplevel.take() {
            tl.destroy();
        }
        if let Some(layer) = self.layer.take() {
            layer.destroy();
        }
        if let Some(bare) = self.bare.take() {
            bare.destroy();
        }
        for mgr in self.extra_mgrs.drain(..) {
            mgr.destroy();
        }
    }
}

wl_dispatch!(AlphaClientData, wl_registry::WlRegistry, () => on_registry(proxy, queue));
wl_dispatch!(AlphaClientData, XdgWmBase, () => pong_wm_base(proxy));
wl_dispatch!(AlphaClientData, XdgSurface, u32 => on_xdg_surface(proxy, data));
wl_dispatch!(AlphaClientData, XdgPopup, u32 => on_xdg_popup);
wl_dispatch!(AlphaClientData, ZwlrLayerSurfaceV1, u32 => on_layer_surface(proxy, data));

fn on_registry(
    state: &mut AlphaClientData,
    event: wl_registry::Event,
    reg: &wl_registry::WlRegistry,
    qh: &QueueHandle<AlphaClientData>,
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
        "wl_compositor" => state.compositor = Some(reg.bind(name, version.min(6), qh, ())),
        "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
        "wl_subcompositor" => state.subcompositor = Some(reg.bind(name, version.min(1), qh, ())),
        "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
        "zwlr_layer_shell_v1" => {
            state.layer_shell = Some(reg.bind(name, version.min(4), qh, ()));
        }
        "wp_security_context_manager_v1" => {
            state.sec_ctx_mgr = Some(reg.bind(name, version.min(1), qh, ()));
        }
        "wp_alpha_modifier_v1" => {
            state.alpha_global = Some((name, version));
            state.alpha_mgr = Some(reg.bind(name, version.min(1), qh, ()));
        }
        _ => {}
    }
}

fn on_xdg_surface(
    state: &mut AlphaClientData,
    event: xdg_surface::Event,
    surf: &XdgSurface,
    tag: u32,
) {
    if let xdg_surface::Event::Configure { serial } = event {
        state.xdg_serials.insert(tag, serial);
        surf.ack_configure(serial);
    }
}

fn on_xdg_popup(state: &mut AlphaClientData, event: xdg_popup::Event) {
    if let xdg_popup::Event::PopupDone = event {
        state.popup_done = true;
    }
}

fn on_layer_surface(
    state: &mut AlphaClientData,
    event: zwlr_layer_surface_v1::Event,
    surf: &ZwlrLayerSurfaceV1,
    tag: u32,
) {
    if let zwlr_layer_surface_v1::Event::Configure { serial, .. } = event {
        state.layer_serials.insert(tag, serial);
        surf.ack_configure(serial);
    }
}

pub fn server_surface_for(
    display: &Display<KylverState>,
    server_client: &Client,
    surf: &wl_surface::WlSurface,
) -> Option<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface> {
    server_client
        .object_from_protocol_id(&display.handle(), surf.id().protocol_id())
        .ok()
}

delegate_noop!(AlphaClientData: ignore wl_compositor::WlCompositor);
delegate_noop!(AlphaClientData: ignore wl_shm::WlShm);
delegate_noop!(AlphaClientData: ignore wl_shm_pool::WlShmPool);
delegate_noop!(AlphaClientData: ignore wl_buffer::WlBuffer);
delegate_noop!(AlphaClientData: ignore wl_subcompositor::WlSubcompositor);
delegate_noop!(AlphaClientData: ignore wl_subsurface::WlSubsurface);
delegate_noop!(AlphaClientData: ignore wl_surface::WlSurface);
delegate_noop!(AlphaClientData: ignore XdgToplevel);
delegate_noop!(AlphaClientData: ignore XdgPositioner);
delegate_noop!(AlphaClientData: ignore ZwlrLayerShellV1);
delegate_noop!(AlphaClientData: ignore WpSecurityContextManagerV1);
delegate_noop!(AlphaClientData: ignore WpSecurityContextV1);
delegate_noop!(AlphaClientData: ignore WpAlphaModifierV1);
delegate_noop!(AlphaClientData: ignore WpAlphaModifierSurfaceV1);
