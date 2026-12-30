// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;

use kylver_compositor::state::{ClientState, KylverState};
use kylver_protocol::shm_ring::{RingLayout, ShmRingWriter};
use kylver_protocol::wayland::client::{
    kylver_rune_surface_manager_v1::{self, KylverRuneSurfaceManagerV1},
    kylver_rune_surface_v1::{self, KylverRuneSurfaceV1},
    kylver_shell_manager_v1::{self, KylverShellManagerV1},
    kylver_shell_panel_v1::{self, KylverShellPanelV1},
};
use smithay::reexports::wayland_server::{Client, Display};
use tear_host::Failure;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_output, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
    xdg_wm_base::XdgWmBase,
};

use crate::wl_dispatch;
use crate::wl_pump::{ShmBuffer, insert_pair_client, pong_wm_base};

#[derive(Default)]
pub struct PanelEventState {
    pub configures: Vec<(u32, u32, u32, String)>,
    pub closed: bool,
    pub frame_dones: Vec<(u32, u32)>,
}

pub struct TrackedPanel {
    pub tag: u32,
    pub surface: wl_surface::WlSurface,
    pub panel: KylverShellPanelV1,
    pub ring: Option<ShmRingWriter>,
    pub next_frame_seq: u32,
    pub expected_frame_dones: usize,
}

impl TrackedPanel {
    pub fn destroy(self) {
        self.panel.destroy();
        self.surface.destroy();
    }
}

#[derive(Default)]
pub struct ShellClientData {
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub shell_mgr: Option<KylverShellManagerV1>,
    pub outputs: Vec<(wl_output::WlOutput, Option<String>)>,
    pub panels: HashMap<u32, PanelEventState>,
    pub state_snapshots: Vec<String>,
    pub snapshot_parse_error: Option<String>,
    pub gpu_resets: usize,
}

pub struct WaylandClientBase<D> {
    pub _server_client: Client,
    pub conn: Connection,
    pub queue: EventQueue<D>,
    pub qh: QueueHandle<D>,
    pub data: D,
    pub next_tag: u32,
}

impl<D: Default + Dispatch<wl_registry::WlRegistry, ()> + 'static> WaylandClientBase<D> {
    pub fn connect(
        display: &mut Display<KylverState>,
        client_state: ClientState,
    ) -> Result<Self, Failure> {
        let (server_client, conn) = insert_pair_client(display, client_state)?;
        let queue = conn.new_event_queue::<D>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        Ok(Self {
            _server_client: server_client,
            conn,
            queue,
            qh,
            data: D::default(),
            next_tag: 1,
        })
    }

    pub fn alloc_tag(&mut self) -> u32 {
        let t = self.next_tag;
        self.next_tag = self.next_tag.saturating_add(1);
        t
    }
}

pub struct ConnectedShellClient {
    pub base: WaylandClientBase<ShellClientData>,
    pub panels: Vec<TrackedPanel>,
    pub manager_destroyed_explicitly: bool,
}

impl ConnectedShellClient {
    pub fn connect(display: &mut Display<KylverState>) -> Result<Self, Failure> {
        Ok(Self {
            base: WaylandClientBase::connect(display, ClientState::trusted_shell())?,
            panels: Vec::new(),
            manager_destroyed_explicitly: false,
        })
    }
}

wl_dispatch!(ShellClientData, wl_registry::WlRegistry, () => on_shell_registry(proxy, queue));
wl_dispatch!(ShellClientData, wl_output::WlOutput, usize => on_shell_output(data));
wl_dispatch!(ShellClientData, KylverShellManagerV1, () => on_shell_manager);
wl_dispatch!(ShellClientData, KylverShellPanelV1, u32 => on_shell_panel(data));

fn on_shell_registry(
    state: &mut ShellClientData,
    event: wl_registry::Event,
    reg: &wl_registry::WlRegistry,
    qh: &QueueHandle<ShellClientData>,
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
        "kylver_shell_manager_v1" => {
            state.shell_mgr = Some(reg.bind(name, version.min(21), qh, ()));
        }
        "wl_output" => {
            let idx = state.outputs.len();
            let out = reg.bind(name, version.min(4), qh, idx);
            state.outputs.push((out, None));
        }
        _ => {}
    }
}

fn on_shell_output(state: &mut ShellClientData, event: wl_output::Event, idx: usize) {
    if let wl_output::Event::Name { name } = event
        && let Some(slot) = state.outputs.get_mut(idx)
    {
        slot.1 = Some(name);
    }
}

fn on_shell_manager(state: &mut ShellClientData, event: kylver_shell_manager_v1::Event) {
    match event {
        kylver_shell_manager_v1::Event::StateSnapshot { json_payload } => {
            record_snapshot(state, json_payload);
        }
        kylver_shell_manager_v1::Event::StateSnapshotFd { memfd, byte_size } => {
            let mut file = File::from(memfd);
            let mut buf = vec![0_u8; byte_size as usize];
            if file.read_exact(&mut buf).is_ok()
                && let Ok(s) = String::from_utf8(buf)
            {
                record_snapshot(state, s);
            } else if state.snapshot_parse_error.is_none() {
                state.snapshot_parse_error = Some("failed to read StateSnapshotFd".to_owned());
            }
        }
        kylver_shell_manager_v1::Event::GpuReset => state.gpu_resets += 1,
        _ => {}
    }
}

fn record_snapshot(state: &mut ShellClientData, json: String) {
    if serde_json::from_str::<serde_json::Value>(&json).is_err()
        && state.snapshot_parse_error.is_none()
    {
        state.snapshot_parse_error = Some("invalid JSON in StateSnapshot".to_owned());
    }
    state.state_snapshots.push(json);
}

fn on_shell_panel(state: &mut ShellClientData, event: kylver_shell_panel_v1::Event, tag: u32) {
    let entry = state.panels.entry(tag).or_default();
    match event {
        kylver_shell_panel_v1::Event::Configure {
            width,
            height,
            scale_120,
            output_name,
        } => entry
            .configures
            .push((width, height, scale_120, output_name)),
        kylver_shell_panel_v1::Event::Closed => entry.closed = true,
        kylver_shell_panel_v1::Event::FrameDone {
            slot_idx,
            frame_seq,
        } => entry.frame_dones.push((slot_idx, frame_seq)),
        _ => {}
    }
}

delegate_noop!(ShellClientData: ignore wl_compositor::WlCompositor);
delegate_noop!(ShellClientData: ignore wl_surface::WlSurface);

#[derive(Default)]
pub struct RuneSurfaceEventState {
    pub pending_xdg_serial: Option<u32>,
    pub frame_dones: Vec<(u32, u32)>,
}

pub struct TrackedRuneSurface {
    pub tag: u32,
    pub surface: wl_surface::WlSurface,
    pub xdg_surface: Option<XdgSurface>,
    pub toplevel: Option<XdgToplevel>,
    pub rune: KylverRuneSurfaceV1,
    pub ring: Option<ShmRingWriter>,
    pub next_frame_seq: u32,
    pub expected_frame_dones: usize,
}

impl TrackedRuneSurface {
    pub fn destroy(self) {
        self.rune.destroy();
        if let Some(tl) = self.toplevel {
            tl.destroy();
        }
        if let Some(xdg) = self.xdg_surface {
            xdg.destroy();
        }
        self.surface.destroy();
    }
}

#[derive(Default)]
pub struct RuneClientData {
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub shm: Option<wl_shm::WlShm>,
    pub wm_base: Option<XdgWmBase>,
    pub rune_mgr: Option<KylverRuneSurfaceManagerV1>,
    pub surfaces: HashMap<u32, RuneSurfaceEventState>,
    pub app_pending_serial: Option<u32>,
    pub gpu_resets: usize,
}

pub struct AppWindow {
    pub surface: wl_surface::WlSurface,
    pub xdg_surface: XdgSurface,
    pub toplevel: XdgToplevel,
    pub buffer: Option<ShmBuffer>,
}

impl AppWindow {
    pub fn destroy(self) {
        self.toplevel.destroy();
        self.xdg_surface.destroy();
        if let Some(buf) = self.buffer {
            buf.destroy();
        }
        self.surface.destroy();
    }
}

pub struct ConnectedRuneClient {
    pub base: WaylandClientBase<RuneClientData>,
    pub surfaces: Vec<TrackedRuneSurface>,
    pub app_window: Option<AppWindow>,
}

impl ConnectedRuneClient {
    pub fn connect(display: &mut Display<KylverState>) -> Result<Self, Failure> {
        Ok(Self {
            base: WaylandClientBase::connect(display, ClientState::default())?,
            surfaces: Vec::new(),
            app_window: None,
        })
    }
}

wl_dispatch!(RuneClientData, wl_registry::WlRegistry, () => on_rune_registry(proxy, queue));
wl_dispatch!(RuneClientData, XdgWmBase, () => pong_wm_base(proxy));
wl_dispatch!(RuneClientData, XdgSurface, u32 => on_rune_xdg_surface(data));
wl_dispatch!(RuneClientData, KylverRuneSurfaceManagerV1, () => on_rune_manager);
wl_dispatch!(RuneClientData, KylverRuneSurfaceV1, u32 => on_rune_surface(data));

fn on_rune_registry(
    state: &mut RuneClientData,
    event: wl_registry::Event,
    reg: &wl_registry::WlRegistry,
    qh: &QueueHandle<RuneClientData>,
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
        "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
        "kylver_rune_surface_manager_v1" => {
            state.rune_mgr = Some(reg.bind(name, version.min(2), qh, ()));
        }
        _ => {}
    }
}

fn on_rune_xdg_surface(state: &mut RuneClientData, event: xdg_surface::Event, tag: u32) {
    let xdg_surface::Event::Configure { serial } = event else {
        return;
    };
    if tag == 0 {
        state.app_pending_serial = Some(serial);
    } else {
        state.surfaces.entry(tag).or_default().pending_xdg_serial = Some(serial);
    }
}

fn on_rune_manager(state: &mut RuneClientData, event: kylver_rune_surface_manager_v1::Event) {
    if matches!(event, kylver_rune_surface_manager_v1::Event::GpuReset) {
        state.gpu_resets += 1;
    }
}

fn on_rune_surface(state: &mut RuneClientData, event: kylver_rune_surface_v1::Event, tag: u32) {
    if let kylver_rune_surface_v1::Event::FrameDone {
        slot_idx,
        frame_seq,
    } = event
    {
        state
            .surfaces
            .entry(tag)
            .or_default()
            .frame_dones
            .push((slot_idx, frame_seq));
    }
}

delegate_noop!(RuneClientData: ignore wl_compositor::WlCompositor);
delegate_noop!(RuneClientData: ignore wl_surface::WlSurface);
delegate_noop!(RuneClientData: ignore wl_shm::WlShm);
delegate_noop!(RuneClientData: ignore wl_shm_pool::WlShmPool);
delegate_noop!(RuneClientData: ignore wl_buffer::WlBuffer);
delegate_noop!(RuneClientData: ignore XdgToplevel);

pub fn create_small_ring(name: &str) -> Result<ShmRingWriter, Failure> {
    let layout = RingLayout::new(64, 64, 64)
        .map_err(|e| Failure::assert("ring-layout", format!("RingLayout::new: {e}")))?;
    ShmRingWriter::create(name, layout)
        .map_err(|e| Failure::assert("ring-create", format!("ShmRingWriter::create: {e}")))
}
