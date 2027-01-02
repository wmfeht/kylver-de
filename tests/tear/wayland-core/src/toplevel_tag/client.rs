// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::os::unix::net::UnixStream;

use kylver_compositor::state::{ClientState, KylverState};
use kylver_compositor::toplevel_tag::{
    MAX_TOPLEVEL_DESCRIPTION_BYTES, MAX_TOPLEVEL_TAG_BYTES, sanitize_toplevel_description,
    sanitize_toplevel_tag,
};
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::{Client, Display};
use tear_host::Failure;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1::WpSecurityContextManagerV1,
    wp_security_context_v1::WpSecurityContextV1,
};
use wayland_protocols::xdg::dialog::v1::client::{
    xdg_dialog_v1::XdgDialogV1, xdg_wm_dialog_v1::XdgWmDialogV1,
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::XdgWmBase,
};
use wayland_protocols::xdg::toplevel_tag::v1::client::xdg_toplevel_tag_manager_v1::XdgToplevelTagManagerV1;

use kylver_tear_support::wayland::{
    ShmBuffer, create_shm_buffer, insert_pair_client, pong_wm_base,
};

pub const APP_PLAIN: &str = "org.tear.PlainApp";
pub const APP_TAG: &str = "org.tear.TagApp";
pub const APP_GLOB: &str = "org.tear.GlobApp";
pub const APP_SETTINGS: &str = "org.kylver.Settings";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TagPreset {
    Pip,
    PipPadded,
    Panel,
    FloatNoSize,
    Tiled,
    ToolGlob,
    SettingsInline,
    Unicode,
    ExactMax256,
    ExactMax256Utf8,
    OverMax257,
    OverMax258Utf8,
    Empty,
    Whitespace,
    EmbeddedControl,
    EmbeddedTab,
    EmbeddedDel,
}

impl TagPreset {
    pub const ALL: [Self; 17] = [
        Self::Pip,
        Self::PipPadded,
        Self::Panel,
        Self::FloatNoSize,
        Self::Tiled,
        Self::ToolGlob,
        Self::SettingsInline,
        Self::Unicode,
        Self::ExactMax256,
        Self::ExactMax256Utf8,
        Self::OverMax257,
        Self::OverMax258Utf8,
        Self::Empty,
        Self::Whitespace,
        Self::EmbeddedControl,
        Self::EmbeddedTab,
        Self::EmbeddedDel,
    ];

    pub fn raw(self) -> String {
        match self {
            Self::Pip => "pip".to_owned(),
            Self::PipPadded => "  pip  ".to_owned(),
            Self::Panel => "panel".to_owned(),
            Self::FloatNoSize => "float-nosize".to_owned(),
            Self::Tiled => "tiled".to_owned(),
            Self::ToolGlob => "tool-inspector".to_owned(),
            Self::SettingsInline => "inline".to_owned(),
            Self::Unicode => "réglages 🚀 1".to_owned(),
            Self::ExactMax256 => "t".repeat(MAX_TOPLEVEL_TAG_BYTES),
            Self::ExactMax256Utf8 => "é".repeat(MAX_TOPLEVEL_TAG_BYTES / 2),
            Self::OverMax257 => "t".repeat(MAX_TOPLEVEL_TAG_BYTES + 1),
            Self::OverMax258Utf8 => "é".repeat(MAX_TOPLEVEL_TAG_BYTES / 2 + 1),
            Self::Empty => String::new(),
            Self::Whitespace => "   \t\n  ".to_owned(),
            Self::EmbeddedControl => "bad\ntag".to_owned(),
            Self::EmbeddedTab => "bad\ttag".to_owned(),
            Self::EmbeddedDel => "bad\x7ftag".to_owned(),
        }
    }

    pub fn expected(self) -> Option<String> {
        sanitize_toplevel_tag(&self.raw())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DescPreset {
    Simple,
    Trimmed,
    Unicode,
    ExactMax1024,
    ExactMax1024Utf8,
    OverMax1025,
    EmbeddedEsc,
    Empty,
}

impl DescPreset {
    pub const ALL: [Self; 8] = [
        Self::Simple,
        Self::Trimmed,
        Self::Unicode,
        Self::ExactMax1024,
        Self::ExactMax1024Utf8,
        Self::OverMax1025,
        Self::EmbeddedEsc,
        Self::Empty,
    ];

    pub fn raw(self) -> String {
        match self {
            Self::Simple => "Main editor window".to_owned(),
            Self::Trimmed => "  Settings pane  ".to_owned(),
            Self::Unicode => "Aperçu vidéo — 4K 🎬".to_owned(),
            Self::ExactMax1024 => "d".repeat(MAX_TOPLEVEL_DESCRIPTION_BYTES),
            Self::ExactMax1024Utf8 => "é".repeat(MAX_TOPLEVEL_DESCRIPTION_BYTES / 2),
            Self::OverMax1025 => "d".repeat(MAX_TOPLEVEL_DESCRIPTION_BYTES + 1),
            Self::EmbeddedEsc => "desc\x1b[31m".to_owned(),
            Self::Empty => String::new(),
        }
    }

    pub fn expected(self) -> Option<String> {
        sanitize_toplevel_description(&self.raw())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigureSnapshot {
    pub serial: u32,
    pub width: i32,
    pub height: i32,
    pub states: Vec<u32>,
    pub count: u32,
}

impl ConfigureSnapshot {
    pub fn is_tiled(&self) -> bool {
        let left = xdg_toplevel::State::TiledLeft as u32;
        let right = xdg_toplevel::State::TiledRight as u32;
        let top = xdg_toplevel::State::TiledTop as u32;
        let bottom = xdg_toplevel::State::TiledBottom as u32;
        self.states.contains(&left)
            && self.states.contains(&right)
            && self.states.contains(&top)
            && self.states.contains(&bottom)
    }

    pub fn has_state(&self, state: xdg_toplevel::State) -> bool {
        self.states.contains(&(state as u32))
    }
}

#[derive(Default)]
pub struct TagClientData {
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub shm: Option<wl_shm::WlShm>,
    pub wm_base: Option<XdgWmBase>,
    pub wm_dialog: Option<XdgWmDialogV1>,
    pub sec_ctx_mgr: Option<WpSecurityContextManagerV1>,
    pub tag_global: Option<(u32, u32)>,
    pub tag_mgr: Option<XdgToplevelTagManagerV1>,
    pending_tl_cfg: HashMap<u32, (i32, i32, Vec<u32>)>,
    pub configures_by_xdg_surface: HashMap<u32, ConfigureSnapshot>,
    xdg_surface_to_toplevel: HashMap<u32, u32>,
}

impl TagClientData {
    pub fn register_toplevel_ids(&mut self, xdg_surface_id: u32, toplevel_id: u32) {
        self.xdg_surface_to_toplevel
            .insert(xdg_surface_id, toplevel_id);
    }

    pub fn unregister_toplevel_ids(&mut self, xdg_surface_id: u32) {
        if let Some(tl_id) = self.xdg_surface_to_toplevel.remove(&xdg_surface_id) {
            self.pending_tl_cfg.remove(&tl_id);
        }
        self.configures_by_xdg_surface.remove(&xdg_surface_id);
    }
}

fn on_registry(
    state: &mut TagClientData,
    event: wl_registry::Event,
    reg: &wl_registry::WlRegistry,
    qh: &QueueHandle<TagClientData>,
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
            "wp_security_context_manager_v1" => {
                state.sec_ctx_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "xdg_toplevel_tag_manager_v1" => {
                state.tag_global = Some((name, version));
                state.tag_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

fn on_xdg_surface(state: &mut TagClientData, event: xdg_surface::Event, proxy: &XdgSurface) {
    if let xdg_surface::Event::Configure { serial } = event {
        let xs_id = proxy.id().protocol_id();
        let tl_cfg = state
            .xdg_surface_to_toplevel
            .get(&xs_id)
            .and_then(|tl_id| state.pending_tl_cfg.remove(tl_id));
        let entry = state.configures_by_xdg_surface.entry(xs_id).or_default();
        entry.serial = serial;
        if let Some((w, h, states)) = tl_cfg {
            entry.width = w;
            entry.height = h;
            entry.states = states;
        }
        entry.count = entry.count.saturating_add(1);
        proxy.ack_configure(serial);
    }
}

fn on_xdg_toplevel(state: &mut TagClientData, event: xdg_toplevel::Event, proxy: &XdgToplevel) {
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
        state
            .pending_tl_cfg
            .insert(proxy.id().protocol_id(), (width, height, parsed));
    }
}

kylver_tear_support::wl_dispatch!(TagClientData, wl_registry::WlRegistry, () => on_registry(proxy, queue));
kylver_tear_support::wl_dispatch!(TagClientData, XdgWmBase, () => pong_wm_base(proxy));
kylver_tear_support::wl_dispatch!(TagClientData, XdgSurface, () => on_xdg_surface(proxy));
kylver_tear_support::wl_dispatch!(TagClientData, XdgToplevel, () => on_xdg_toplevel(proxy));

delegate_noop!(TagClientData: ignore wl_compositor::WlCompositor);
delegate_noop!(TagClientData: ignore wl_shm::WlShm);
delegate_noop!(TagClientData: ignore wl_shm_pool::WlShmPool);
delegate_noop!(TagClientData: ignore wl_buffer::WlBuffer);
delegate_noop!(TagClientData: ignore wl_surface::WlSurface);
delegate_noop!(TagClientData: ignore XdgToplevelTagManagerV1);
delegate_noop!(TagClientData: ignore XdgWmDialogV1);
delegate_noop!(TagClientData: ignore XdgDialogV1);
delegate_noop!(TagClientData: ignore WpSecurityContextManagerV1);
delegate_noop!(TagClientData: ignore WpSecurityContextV1);

pub struct ToplevelHandle {
    pub wl_surface: wl_surface::WlSurface,
    pub xdg_surface: XdgSurface,
    pub toplevel: XdgToplevel,
    pub dialog: Option<XdgDialogV1>,
    pub buffer: Option<ShmBuffer>,
    pub mapped: bool,
}

impl ToplevelHandle {
    pub fn xdg_surface_id(&self) -> u32 {
        self.xdg_surface.id().protocol_id()
    }

    pub fn destroy_all(self, data: &mut TagClientData) {
        data.unregister_toplevel_ids(self.xdg_surface_id());
        if self.mapped {
            self.wl_surface.attach(None, 0, 0);
            self.wl_surface.commit();
        }
        if let Some(buf) = self.buffer {
            buf.destroy();
        }
        if let Some(dialog) = self.dialog {
            dialog.destroy();
        }
        self.toplevel.destroy();
        self.xdg_surface.destroy();
        self.wl_surface.destroy();
    }
}

pub struct ConnectedTagClient {
    pub _server_client: Option<Client>,
    pub conn: Connection,
    pub queue: EventQueue<TagClientData>,
    pub qh: QueueHandle<TagClientData>,
    pub registry: wl_registry::WlRegistry,
    pub data: TagClientData,
}

impl ConnectedTagClient {
    pub fn connect_pair(display: &mut Display<KylverState>) -> Result<Self, Failure> {
        let (server_client, conn) = insert_pair_client(display, ClientState::default())?;
        let queue = conn.new_event_queue::<TagClientData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        Ok(Self {
            _server_client: Some(server_client),
            conn,
            queue,
            qh,
            registry,
            data: TagClientData::default(),
        })
    }

    pub fn connect_stream(stream: UnixStream) -> Result<Self, Failure> {
        let conn = Connection::from_socket(stream)
            .map_err(|e| Failure::assert("tag-conn", format!("Connection::from_socket: {e}")))?;
        let queue = conn.new_event_queue::<TagClientData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        Ok(Self {
            _server_client: None,
            conn,
            queue,
            qh,
            registry,
            data: TagClientData::default(),
        })
    }

    pub fn rebind_tag_manager(&mut self) -> Result<XdgToplevelTagManagerV1, Failure> {
        let (name, version) = self
            .data
            .tag_global
            .ok_or_else(|| Failure::assert("tag-global", "missing xdg_toplevel_tag_manager_v1"))?;
        Ok(self.registry.bind(name, version.min(1), &self.qh, ()))
    }

    pub fn create_toplevel(
        &mut self,
        app_id: &str,
        title: &str,
    ) -> Result<ToplevelHandle, Failure> {
        let compositor = self
            .data
            .compositor
            .as_ref()
            .ok_or_else(|| Failure::assert("wl-compositor", "missing wl_compositor"))?;
        let wm_base = self
            .data
            .wm_base
            .as_ref()
            .ok_or_else(|| Failure::assert("xdg-wm-base", "missing xdg_wm_base"))?;
        let wl_surface = compositor.create_surface(&self.qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&wl_surface, &self.qh, ());
        let toplevel = xdg_surface.get_toplevel(&self.qh, ());
        toplevel.set_app_id(app_id.to_owned());
        toplevel.set_title(title.to_owned());
        self.data
            .register_toplevel_ids(xdg_surface.id().protocol_id(), toplevel.id().protocol_id());
        Ok(ToplevelHandle {
            wl_surface,
            xdg_surface,
            toplevel,
            dialog: None,
            buffer: None,
            mapped: false,
        })
    }

    pub fn attach_buffer(
        &self,
        handle: &mut ToplevelHandle,
        w: i32,
        h: i32,
    ) -> Result<(), Failure> {
        let shm = self
            .data
            .shm
            .as_ref()
            .ok_or_else(|| Failure::assert("wl-shm", "missing wl_shm"))?;
        let prev = handle.buffer.take();
        let buf = create_shm_buffer(shm, &self.qh, w, h)?;
        handle.wl_surface.attach(Some(&buf.buffer), 0, 0);
        handle.wl_surface.damage_buffer(0, 0, w, h);
        handle.wl_surface.commit();
        if let Some(old) = prev {
            old.destroy();
        }
        handle.buffer = Some(buf);
        handle.mapped = true;
        Ok(())
    }

    pub fn last_configure(&self, handle: &ToplevelHandle) -> Option<&ConfigureSnapshot> {
        self.data
            .configures_by_xdg_surface
            .get(&handle.xdg_surface_id())
    }
}
