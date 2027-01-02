// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_compositor::state::{ClientState, KylverState};
use kylver_core::OutputId;
use smithay::reexports::wayland_server::Display;
use tear_host::Failure;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_output, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{QueueHandle, delegate_noop};
use wayland_protocols::xdg::shell::client::{
    xdg_popup::{self, XdgPopup},
    xdg_positioner::XdgPositioner,
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::XdgWmBase,
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::ZwlrLayerShellV1,
    zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
};

use crate::shell_protocol::client::WaylandClientBase;
use kylver_tear_support::wayland::{ShmBuffer, pong_wm_base};
use kylver_tear_support::wl_dispatch;

#[derive(Default)]
pub struct LayerEventState {
    pub configures: Vec<(u32, u32, u32)>,
    pub closed: bool,
}

pub struct TrackedPopup {
    pub tag: u32,
    pub wl_surface: wl_surface::WlSurface,
    pub xdg_surface: XdgSurface,
    pub xdg_popup: XdgPopup,
    pub positioner: XdgPositioner,
    pub buffer: Option<ShmBuffer>,
}

impl TrackedPopup {
    pub fn destroy(self) {
        self.xdg_popup.destroy();
        self.xdg_surface.destroy();
        self.positioner.destroy();
        if let Some(buf) = self.buffer {
            buf.destroy();
        }
        self.wl_surface.destroy();
    }
}

pub struct TrackedLayerSurface {
    pub tag: u32,
    pub namespace: String,
    pub wl_surface: wl_surface::WlSurface,
    pub layer_surface: ZwlrLayerSurfaceV1,
    pub expected_output_id: Option<OutputId>,
    pub output_was_removed: bool,
    pub initial_commit_sent: bool,
    pub acked_serial: Option<u32>,
    pub mapped: bool,
    pub buffer: Option<ShmBuffer>,
    pub popup: Option<TrackedPopup>,
    pub bound_version: u32,
}

impl TrackedLayerSurface {
    pub fn destroy(self, wl_surface_first: bool) {
        if let Some(popup) = self.popup {
            popup.destroy();
        }
        if wl_surface_first {
            if let Some(buf) = self.buffer {
                buf.destroy();
            }
            self.wl_surface.destroy();
            self.layer_surface.destroy();
        } else {
            self.layer_surface.destroy();
            if let Some(buf) = self.buffer {
                buf.destroy();
            }
            self.wl_surface.destroy();
        }
    }
}

pub struct LayerAppWindow {
    pub wl_surface: wl_surface::WlSurface,
    pub xdg_surface: XdgSurface,
    pub toplevel: XdgToplevel,
    pub buffer: Option<ShmBuffer>,
}

impl LayerAppWindow {
    pub fn destroy(self) {
        self.toplevel.destroy();
        self.xdg_surface.destroy();
        if let Some(buf) = self.buffer {
            buf.destroy();
        }
        self.wl_surface.destroy();
    }
}

pub struct LayerClientData {
    pub target_layer_shell_version: u32,
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub shm: Option<wl_shm::WlShm>,
    pub wm_base: Option<XdgWmBase>,
    pub layer_shell: Option<ZwlrLayerShellV1>,
    pub outputs: Vec<(u32, wl_output::WlOutput, Option<String>)>,
    pub layer_surfaces: HashMap<u32, LayerEventState>,
    pub popup_configures: HashMap<u32, u32>,
    pub popup_done: HashMap<u32, bool>,
    pub app_pending_serial: Option<u32>,
}

impl Default for LayerClientData {
    fn default() -> Self {
        Self {
            target_layer_shell_version: 5,
            compositor: None,
            shm: None,
            wm_base: None,
            layer_shell: None,
            outputs: Vec::new(),
            layer_surfaces: HashMap::new(),
            popup_configures: HashMap::new(),
            popup_done: HashMap::new(),
            app_pending_serial: None,
        }
    }
}

pub struct ConnectedLayerClient {
    pub base: WaylandClientBase<LayerClientData>,
    pub bound_version: u32,
    pub surfaces: Vec<TrackedLayerSurface>,
    pub app_window: Option<LayerAppWindow>,
}

impl ConnectedLayerClient {
    pub fn connect(
        display: &mut Display<KylverState>,
        target_version: u32,
    ) -> Result<Self, Failure> {
        let mut base: WaylandClientBase<LayerClientData> =
            WaylandClientBase::connect(display, ClientState::default())?;
        base.data.target_layer_shell_version = target_version;
        Ok(Self {
            base,
            bound_version: target_version,
            surfaces: Vec::new(),
            app_window: None,
        })
    }

    pub fn is_surface_closed(&self, tag: u32) -> bool {
        self.base
            .data
            .layer_surfaces
            .get(&tag)
            .is_some_and(|ev| ev.closed)
    }

    pub fn latest_configure(&self, tag: u32) -> Option<(u32, u32, u32)> {
        self.base
            .data
            .layer_surfaces
            .get(&tag)
            .and_then(|ev| ev.configures.last().copied())
    }
}

wl_dispatch!(LayerClientData, wl_registry::WlRegistry, () => on_layer_registry(proxy, queue));
wl_dispatch!(LayerClientData, wl_output::WlOutput, u32 => on_layer_output(data));
wl_dispatch!(LayerClientData, ZwlrLayerSurfaceV1, u32 => on_layer_surface(data));
wl_dispatch!(LayerClientData, XdgWmBase, () => pong_wm_base(proxy));
wl_dispatch!(LayerClientData, XdgSurface, u32 => on_xdg_surface(data));
wl_dispatch!(LayerClientData, XdgPopup, u32 => on_xdg_popup(data));
wl_dispatch!(LayerClientData, XdgToplevel, () => on_xdg_toplevel);

fn on_layer_registry(
    state: &mut LayerClientData,
    event: wl_registry::Event,
    reg: &wl_registry::WlRegistry,
    qh: &QueueHandle<LayerClientData>,
) {
    match event {
        wl_registry::Event::Global {
            name,
            interface,
            version,
        } => match interface.as_str() {
            "wl_compositor" => state.compositor = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
            "zwlr_layer_shell_v1" => {
                let bound = version.min(state.target_layer_shell_version);
                state.layer_shell = Some(reg.bind(name, bound, qh, ()));
            }
            "wl_output" => {
                let out = reg.bind(name, version.min(4), qh, name);
                state.outputs.push((name, out, None));
            }
            _ => {}
        },
        wl_registry::Event::GlobalRemove { name } => {
            state
                .outputs
                .retain(|(global_name, _, _)| *global_name != name);
        }
        _ => {}
    }
}

fn on_layer_output(state: &mut LayerClientData, event: wl_output::Event, global_name: u32) {
    if let wl_output::Event::Name { name } = event
        && let Some(slot) = state
            .outputs
            .iter_mut()
            .find(|(gname, _, _)| *gname == global_name)
    {
        slot.2 = Some(name);
    }
}

fn on_layer_surface(state: &mut LayerClientData, event: zwlr_layer_surface_v1::Event, tag: u32) {
    let entry = state.layer_surfaces.entry(tag).or_default();
    match event {
        zwlr_layer_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } => entry.configures.push((serial, width, height)),
        zwlr_layer_surface_v1::Event::Closed => entry.closed = true,
        _ => {}
    }
}

fn on_xdg_surface(state: &mut LayerClientData, event: xdg_surface::Event, tag: u32) {
    let xdg_surface::Event::Configure { serial } = event else {
        return;
    };
    if tag == 0 {
        state.app_pending_serial = Some(serial);
    } else {
        state.popup_configures.insert(tag, serial);
    }
}

fn on_xdg_popup(state: &mut LayerClientData, event: xdg_popup::Event, tag: u32) {
    if matches!(event, xdg_popup::Event::PopupDone) {
        state.popup_done.insert(tag, true);
    }
}

fn on_xdg_toplevel(_state: &mut LayerClientData, _event: xdg_toplevel::Event) {}

delegate_noop!(LayerClientData: ignore wl_compositor::WlCompositor);
delegate_noop!(LayerClientData: ignore wl_surface::WlSurface);
delegate_noop!(LayerClientData: ignore wl_shm::WlShm);
delegate_noop!(LayerClientData: ignore wl_shm_pool::WlShmPool);
delegate_noop!(LayerClientData: ignore wl_buffer::WlBuffer);
delegate_noop!(LayerClientData: ignore ZwlrLayerShellV1);
delegate_noop!(LayerClientData: ignore XdgPositioner);
