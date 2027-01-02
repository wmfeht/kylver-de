// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::os::unix::net::UnixStream;

use kylver_compositor::state::{ClientState, KylverState};
use smithay::reexports::wayland_server::{Client, Display};
use tear_host::Failure;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_region, wl_registry, wl_shm, wl_shm_pool, wl_subcompositor,
    wl_subsurface, wl_surface,
};
use wayland_client::{Connection, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::{self, Capability, ExtBackgroundEffectManagerV1},
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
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

use super::region_ref::RegionPreset;
use kylver_tear_support::wayland::{ShmBuffer, insert_pair_client, pong_wm_base};
use kylver_tear_support::wl_dispatch;

pub const PRIMARY_MGR_TAG: u32 = 0;

#[derive(Clone, Debug)]
pub struct SurfaceModel {
    pub has_effect: bool,
    pub last_known_effect_id: Option<u64>,
    pub pending_preset: Option<RegionPreset>,
    pub queued_commits: Vec<Option<RegionPreset>>,
    pub committed_preset: Option<RegionPreset>,
    pub size: (i32, i32),
    pub is_sync_subsurface: bool,
}

impl SurfaceModel {
    pub fn new(size: (i32, i32), is_sync_subsurface: bool) -> Self {
        Self {
            has_effect: false,
            last_known_effect_id: None,
            pending_preset: None,
            queued_commits: Vec::new(),
            committed_preset: None,
            size,
            is_sync_subsurface,
        }
    }

    pub fn effective_pending_differs(&self) -> bool {
        self.pending_preset != self.committed_preset
    }
}

pub struct TrackedToplevel {
    pub wl_surface: wl_surface::WlSurface,
    pub xdg_surface: XdgSurface,
    pub toplevel: XdgToplevel,
    pub buffer: ShmBuffer,
    pub effect: Option<ExtBackgroundEffectSurfaceV1>,
    pub model: SurfaceModel,
}

impl TrackedToplevel {
    pub fn destroy(self) {
        if let Some(effect) = self.effect {
            effect.destroy();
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
    pub effect: Option<ExtBackgroundEffectSurfaceV1>,
    pub model: SurfaceModel,
}

impl TrackedPopup {
    pub fn destroy(self) {
        if let Some(effect) = self.effect {
            effect.destroy();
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
    pub effect: Option<ExtBackgroundEffectSurfaceV1>,
    pub overlay: bool,
    pub model: SurfaceModel,
}

impl TrackedLayerSurface {
    pub fn destroy(self) {
        if let Some(effect) = self.effect {
            effect.destroy();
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
    pub effect: Option<ExtBackgroundEffectSurfaceV1>,
    pub model: SurfaceModel,
}

impl TrackedSubsurface {
    pub fn destroy(self) {
        if let Some(effect) = self.effect {
            effect.destroy();
        }
        self.subsurface.destroy();
        self.buffer.destroy();
        self.wl_surface.destroy();
    }
}

pub struct TrackedBareSurface {
    pub wl_surface: wl_surface::WlSurface,
    pub buffer: ShmBuffer,
    pub effect: Option<ExtBackgroundEffectSurfaceV1>,
    pub model: SurfaceModel,
}

impl TrackedBareSurface {
    pub fn destroy(self) {
        if let Some(effect) = self.effect {
            effect.destroy();
        }
        self.buffer.destroy();
        self.wl_surface.destroy();
    }
}

pub struct ManagerHandle {
    pub tag: u32,
    pub proxy: ExtBackgroundEffectManagerV1,
    pub expected_caps: Vec<Capability>,
}

#[derive(Default)]
pub struct BgClientData {
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub shm: Option<wl_shm::WlShm>,
    pub subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    pub wm_base: Option<XdgWmBase>,
    pub layer_shell: Option<ZwlrLayerShellV1>,
    pub sec_ctx_mgr: Option<WpSecurityContextManagerV1>,
    pub bg_global: Option<(u32, u32)>,
    pub bg_mgr: Option<ExtBackgroundEffectManagerV1>,
    pub mgr_caps: HashMap<u32, Vec<Capability>>,
    pub xdg_serials: HashMap<u32, u32>,
    pub layer_serials: HashMap<u32, u32>,
    pub popup_done: bool,
}

pub struct ConnectedBgClient {
    pub server_client: Option<Client>,
    pub conn: Connection,
    pub registry: wl_registry::WlRegistry,
    pub queue: EventQueue<BgClientData>,
    pub qh: QueueHandle<BgClientData>,
    pub data: BgClientData,
    pub primary_mgr_expected_caps: Vec<Capability>,
    pub extra_mgrs: Vec<ManagerHandle>,
    pub next_mgr_tag: u32,
    pub toplevel: Option<TrackedToplevel>,
    pub popup: Option<TrackedPopup>,
    pub layer: Option<TrackedLayerSurface>,
    pub subsurface: Option<TrackedSubsurface>,
    pub bare: Option<TrackedBareSurface>,
}

impl ConnectedBgClient {
    pub fn connect_pair(
        display: &mut Display<KylverState>,
        initial_cap: Capability,
    ) -> Result<Self, Failure> {
        let (server_client, conn) = insert_pair_client(display, ClientState::default())?;
        Ok(Self::from_conn(Some(server_client), conn, initial_cap))
    }

    pub fn connect_stream(stream: UnixStream, initial_cap: Capability) -> Result<Self, Failure> {
        let conn = Connection::from_socket(stream)
            .map_err(|e| Failure::assert("sbx-conn", format!("Connection::from_socket: {e}")))?;
        Ok(Self::from_conn(None, conn, initial_cap))
    }

    fn from_conn(server_client: Option<Client>, conn: Connection, initial_cap: Capability) -> Self {
        let queue = conn.new_event_queue::<BgClientData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        Self {
            server_client,
            conn,
            registry,
            queue,
            qh,
            data: BgClientData::default(),
            primary_mgr_expected_caps: vec![initial_cap],
            extra_mgrs: Vec::new(),
            next_mgr_tag: 1,
            toplevel: None,
            popup: None,
            layer: None,
            subsurface: None,
            bare: None,
        }
    }

    pub fn record_broadcast(&mut self, cap: Capability) {
        if self.data.bg_mgr.is_some() && self.primary_mgr_expected_caps.last().copied() != Some(cap)
        {
            self.primary_mgr_expected_caps.push(cap);
        }
        for mgr in &mut self.extra_mgrs {
            if mgr.expected_caps.last().copied() != Some(cap) {
                mgr.expected_caps.push(cap);
            }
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
    }
}

wl_dispatch!(BgClientData, wl_registry::WlRegistry, () => on_registry(proxy, queue));
wl_dispatch!(BgClientData, ExtBackgroundEffectManagerV1, u32 => on_bg_mgr(data));
wl_dispatch!(BgClientData, XdgWmBase, () => pong_wm_base(proxy));
wl_dispatch!(BgClientData, XdgSurface, u32 => on_xdg_surface(proxy, data));
wl_dispatch!(BgClientData, XdgPopup, u32 => on_xdg_popup);
wl_dispatch!(BgClientData, ZwlrLayerSurfaceV1, u32 => on_layer_surface(proxy, data));

fn on_registry(
    state: &mut BgClientData,
    event: wl_registry::Event,
    reg: &wl_registry::WlRegistry,
    qh: &QueueHandle<BgClientData>,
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
        "ext_background_effect_manager_v1" => {
            state.bg_global = Some((name, version));
            state.bg_mgr = Some(reg.bind(name, version.min(1), qh, PRIMARY_MGR_TAG));
        }
        _ => {}
    }
}

fn on_bg_mgr(state: &mut BgClientData, event: ext_background_effect_manager_v1::Event, tag: u32) {
    if let ext_background_effect_manager_v1::Event::Capabilities { flags } = event
        && let WEnum::Value(cap) = flags
    {
        state.mgr_caps.entry(tag).or_default().push(cap);
    }
}

fn on_xdg_surface(
    state: &mut BgClientData,
    event: xdg_surface::Event,
    surf: &XdgSurface,
    tag: u32,
) {
    if let xdg_surface::Event::Configure { serial } = event {
        state.xdg_serials.insert(tag, serial);
        surf.ack_configure(serial);
    }
}

fn on_xdg_popup(state: &mut BgClientData, event: xdg_popup::Event) {
    if let xdg_popup::Event::PopupDone = event {
        state.popup_done = true;
    }
}

fn on_layer_surface(
    state: &mut BgClientData,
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
    use wayland_client::Proxy;
    server_client
        .object_from_protocol_id(&display.handle(), surf.id().protocol_id())
        .ok()
}

delegate_noop!(BgClientData: ignore wl_compositor::WlCompositor);
delegate_noop!(BgClientData: ignore wl_region::WlRegion);
delegate_noop!(BgClientData: ignore wl_shm::WlShm);
delegate_noop!(BgClientData: ignore wl_shm_pool::WlShmPool);
delegate_noop!(BgClientData: ignore wl_buffer::WlBuffer);
delegate_noop!(BgClientData: ignore wl_subcompositor::WlSubcompositor);
delegate_noop!(BgClientData: ignore wl_subsurface::WlSubsurface);
delegate_noop!(BgClientData: ignore wl_surface::WlSurface);
delegate_noop!(BgClientData: ignore XdgToplevel);
delegate_noop!(BgClientData: ignore XdgPositioner);
delegate_noop!(BgClientData: ignore ZwlrLayerShellV1);
delegate_noop!(BgClientData: ignore WpSecurityContextManagerV1);
delegate_noop!(BgClientData: ignore WpSecurityContextV1);
delegate_noop!(BgClientData: ignore ExtBackgroundEffectSurfaceV1);
