// SPDX-License-Identifier: MIT

use std::collections::{HashMap, VecDeque};

use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_output, wl_registry, wl_seat, wl_shm, wl_shm_pool,
    wl_subcompositor, wl_subsurface, wl_surface,
};
use wayland_client::{Connection, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::wp::{
    fractional_scale::v1::client::{
        wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        wp_fractional_scale_v1::{self, WpFractionalScaleV1},
    },
    viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
};
use wayland_protocols::xdg::{
    decoration::zv1::client::{
        zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
        zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
    },
    dialog::v1::client::{xdg_dialog_v1::XdgDialogV1, xdg_wm_dialog_v1::XdgWmDialogV1},
    foreign::zv2::client::{
        zxdg_exported_v2::{self, ZxdgExportedV2},
        zxdg_exporter_v2::ZxdgExporterV2,
        zxdg_imported_v2::{self, ZxdgImportedV2},
        zxdg_importer_v2::ZxdgImporterV2,
    },
    shell::client::{
        xdg_popup::{self, XdgPopup},
        xdg_positioner::{self, XdgPositioner},
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::XdgWmBase,
    },
};

use kylver_tear_support::wayland::{ShmBuffer, pong_wm_base};
use kylver_tear_support::wl_dispatch;

#[derive(Default)]
pub struct WindowEventState {
    pub pending_serial: Option<u32>,
    pub configure_count: usize,
    pub last_size: Option<(i32, i32)>,
    pub activated: bool,
    pub maximized: bool,
    pub fullscreen: bool,
    pub closed: bool,
    pub preferred_scale: Option<u32>,
}

#[derive(Default)]
pub struct PopupEventState {
    pub pending_serial: Option<u32>,
    pub configure_count: usize,
    pub last_geometry: Option<(i32, i32, i32, i32)>,
    pub repositioned_tokens: Vec<u32>,
    pub dismissed: bool,
}

pub struct TrackedSubsurface {
    pub surface: wl_surface::WlSurface,
    pub subsurface: wl_subsurface::WlSubsurface,
    pub buffer: ShmBuffer,
    pub synced: bool,
}

impl TrackedSubsurface {
    pub fn destroy(self) {
        self.subsurface.destroy();
        self.buffer.destroy();
        self.surface.destroy();
    }
}

pub struct TrackedPopup {
    pub tag: u32,
    pub parent_tag: u32,
    pub surface: wl_surface::WlSurface,
    pub xdg_surface: XdgSurface,
    pub popup: XdgPopup,
    pub buffer: Option<ShmBuffer>,
    pub mapped: bool,
}

impl TrackedPopup {
    pub fn destroy(self) {
        self.popup.destroy();
        self.xdg_surface.destroy();
        if let Some(buf) = self.buffer {
            buf.destroy();
        }
        self.surface.destroy();
    }
}

pub struct TrackedWindow {
    pub tag: u32,
    pub surface: wl_surface::WlSurface,
    pub xdg_surface: XdgSurface,
    pub toplevel: XdgToplevel,
    pub decoration: Option<ZxdgToplevelDecorationV1>,
    pub fractional_scale: Option<WpFractionalScaleV1>,
    pub viewport: Option<WpViewport>,
    pub dialog: Option<XdgDialogV1>,
    pub is_modal: bool,
    pub buffer: Option<ShmBuffer>,
    pub mapped: bool,
    pub subsurfaces: Vec<TrackedSubsurface>,
}

impl TrackedWindow {
    pub fn destroy(self) {
        for sub in self.subsurfaces {
            sub.destroy();
        }
        if let Some(dialog) = self.dialog {
            dialog.destroy();
        }
        if let Some(vp) = self.viewport {
            vp.destroy();
        }
        if let Some(fs) = self.fractional_scale {
            fs.destroy();
        }
        if let Some(deco) = self.decoration {
            deco.destroy();
        }
        self.toplevel.destroy();
        self.xdg_surface.destroy();
        if let Some(buf) = self.buffer {
            buf.destroy();
        }
        self.surface.destroy();
    }
}

#[derive(Default)]
pub struct XdgClientData {
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    pub shm: Option<wl_shm::WlShm>,
    pub seat: Option<wl_seat::WlSeat>,
    pub wm_base: Option<XdgWmBase>,
    pub wm_dialog: Option<XdgWmDialogV1>,
    pub viewporter: Option<WpViewporter>,
    pub fractional_scale_mgr: Option<WpFractionalScaleManagerV1>,
    pub exporter: Option<ZxdgExporterV2>,
    pub importer: Option<ZxdgImporterV2>,
    pub decoration_mgr: Option<ZxdgDecorationManagerV1>,
    pub windows: HashMap<u32, WindowEventState>,
    pub popups: HashMap<u32, PopupEventState>,
    pub exported_handles: VecDeque<String>,
    pub imported_destroyed_count: usize,
}

pub struct ConnectedXdgClient {
    pub client_uid: u64,
    pub _server_client: smithay::reexports::wayland_server::Client,
    pub conn: Connection,
    pub queue: EventQueue<XdgClientData>,
    pub qh: QueueHandle<XdgClientData>,
    pub data: XdgClientData,
    pub windows: Vec<TrackedWindow>,
    pub popups: Vec<TrackedPopup>,
    pub exported: Vec<ZxdgExportedV2>,
    pub imported: Vec<ZxdgImportedV2>,
    pub next_tag: u32,
}

impl ConnectedXdgClient {
    pub fn connect(
        display: &mut smithay::reexports::wayland_server::Display<
            kylver_compositor::state::KylverState,
        >,
    ) -> Result<Self, tear_host::Failure> {
        let (server_client, conn) =
            kylver_tear_support::wayland::insert_pair_client(display, Default::default())?;
        let queue = conn.new_event_queue::<XdgClientData>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        Ok(Self {
            client_uid: 0,
            _server_client: server_client,
            conn,
            queue,
            qh,
            data: XdgClientData::default(),
            windows: Vec::new(),
            popups: Vec::new(),
            exported: Vec::new(),
            imported: Vec::new(),
            next_tag: 1,
        })
    }

    pub fn alloc_tag(&mut self) -> u32 {
        let tag = self.next_tag;
        self.next_tag = self.next_tag.saturating_add(1);
        tag
    }
}

wl_dispatch!(XdgClientData, wl_registry::WlRegistry, () => on_registry(proxy, queue));
wl_dispatch!(XdgClientData, XdgWmBase, () => pong_wm_base(proxy));
wl_dispatch!(XdgClientData, XdgSurface, (bool, u32) => on_xdg_surface(data));
wl_dispatch!(XdgClientData, XdgToplevel, u32 => on_xdg_toplevel(data));
wl_dispatch!(XdgClientData, XdgPopup, u32 => on_xdg_popup(data));
wl_dispatch!(XdgClientData, WpFractionalScaleV1, u32 => on_fractional_scale(data));
wl_dispatch!(XdgClientData, ZxdgExportedV2, () => on_exported);
wl_dispatch!(XdgClientData, ZxdgImportedV2, () => on_imported);

fn on_registry(
    state: &mut XdgClientData,
    event: wl_registry::Event,
    reg: &wl_registry::WlRegistry,
    qh: &QueueHandle<XdgClientData>,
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
        "wl_subcompositor" => state.subcompositor = Some(reg.bind(name, version.min(1), qh, ())),
        "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
        "wl_seat" => state.seat = Some(reg.bind(name, version.min(7), qh, ())),
        "wl_output" => {
            let _ = reg.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, ());
        }
        "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
        "xdg_wm_dialog_v1" => state.wm_dialog = Some(reg.bind(name, version.min(1), qh, ())),
        "wp_viewporter" => state.viewporter = Some(reg.bind(name, version.min(1), qh, ())),
        "wp_fractional_scale_manager_v1" => {
            state.fractional_scale_mgr = Some(reg.bind(name, version.min(1), qh, ()));
        }
        "zxdg_exporter_v2" => state.exporter = Some(reg.bind(name, version.min(1), qh, ())),
        "zxdg_importer_v2" => state.importer = Some(reg.bind(name, version.min(1), qh, ())),
        "zxdg_decoration_manager_v1" => {
            state.decoration_mgr = Some(reg.bind(name, version.min(1), qh, ()));
        }
        _ => {}
    }
}

fn on_xdg_surface(
    state: &mut XdgClientData,
    event: xdg_surface::Event,
    (is_popup, tag): (bool, u32),
) {
    let xdg_surface::Event::Configure { serial } = event else {
        return;
    };
    if is_popup {
        let entry = state.popups.entry(tag).or_default();
        entry.pending_serial = Some(serial);
        entry.configure_count += 1;
    } else {
        let entry = state.windows.entry(tag).or_default();
        entry.pending_serial = Some(serial);
        entry.configure_count += 1;
    }
}

fn on_xdg_toplevel(state: &mut XdgClientData, event: xdg_toplevel::Event, tag: u32) {
    let entry = state.windows.entry(tag).or_default();
    match event {
        xdg_toplevel::Event::Configure {
            width,
            height,
            states,
        } => {
            entry.last_size = Some((width, height));
            let has = |target: xdg_toplevel::State| {
                states
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|&c| u32::from_ne_bytes(c) == target as u32)
            };
            entry.activated = has(xdg_toplevel::State::Activated);
            entry.maximized = has(xdg_toplevel::State::Maximized);
            entry.fullscreen = has(xdg_toplevel::State::Fullscreen);
        }
        xdg_toplevel::Event::Close => entry.closed = true,
        _ => {}
    }
}

fn on_xdg_popup(state: &mut XdgClientData, event: xdg_popup::Event, tag: u32) {
    let entry = state.popups.entry(tag).or_default();
    match event {
        xdg_popup::Event::Configure {
            x,
            y,
            width,
            height,
        } => entry.last_geometry = Some((x, y, width, height)),
        xdg_popup::Event::Repositioned { token } => entry.repositioned_tokens.push(token),
        xdg_popup::Event::PopupDone => entry.dismissed = true,
        _ => {}
    }
}

fn on_fractional_scale(state: &mut XdgClientData, event: wp_fractional_scale_v1::Event, tag: u32) {
    if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
        state.windows.entry(tag).or_default().preferred_scale = Some(scale);
    }
}

fn on_exported(state: &mut XdgClientData, event: zxdg_exported_v2::Event) {
    if let zxdg_exported_v2::Event::Handle { handle } = event {
        state.exported_handles.push_back(handle);
    }
}

fn on_imported(state: &mut XdgClientData, event: zxdg_imported_v2::Event) {
    if matches!(event, zxdg_imported_v2::Event::Destroyed) {
        state.imported_destroyed_count += 1;
    }
}

delegate_noop!(XdgClientData: ignore wl_compositor::WlCompositor);
delegate_noop!(XdgClientData: ignore wl_subcompositor::WlSubcompositor);
delegate_noop!(XdgClientData: ignore wl_surface::WlSurface);
delegate_noop!(XdgClientData: ignore wl_subsurface::WlSubsurface);
delegate_noop!(XdgClientData: ignore wl_shm::WlShm);
delegate_noop!(XdgClientData: ignore wl_shm_pool::WlShmPool);
delegate_noop!(XdgClientData: ignore wl_buffer::WlBuffer);
delegate_noop!(XdgClientData: ignore wl_seat::WlSeat);
delegate_noop!(XdgClientData: ignore wl_output::WlOutput);
delegate_noop!(XdgClientData: ignore XdgPositioner);
delegate_noop!(XdgClientData: ignore XdgWmDialogV1);
delegate_noop!(XdgClientData: ignore XdgDialogV1);
delegate_noop!(XdgClientData: ignore WpViewporter);
delegate_noop!(XdgClientData: ignore WpViewport);
delegate_noop!(XdgClientData: ignore WpFractionalScaleManagerV1);
delegate_noop!(XdgClientData: ignore ZxdgExporterV2);
delegate_noop!(XdgClientData: ignore ZxdgImporterV2);
delegate_noop!(XdgClientData: ignore ZxdgDecorationManagerV1);
delegate_noop!(XdgClientData: ignore ZxdgToplevelDecorationV1);

pub fn is_valid_positioner_anchor(idx: u8) -> (xdg_positioner::Anchor, xdg_positioner::Gravity) {
    use xdg_positioner::{Anchor, Gravity};
    match idx % 4 {
        0 => (Anchor::BottomLeft, Gravity::BottomRight),
        1 => (Anchor::TopRight, Gravity::TopLeft),
        2 => (Anchor::Bottom, Gravity::Bottom),
        _ => (Anchor::Left, Gravity::Right),
    }
}
