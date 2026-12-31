// SPDX-License-Identifier: MIT

use std::fs::File;
use std::io::Write as _;
use std::os::fd::AsFd as _;

use kylver_compositor::state::{ClientState, KylverState};
use rustix::fs::{MemfdFlags, memfd_create};
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::{Client, Display};
use tear_host::Failure;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
    xdg_wm_base::XdgWmBase,
};
use wayland_protocols::xdg::toplevel_icon::v1::client::{
    xdg_toplevel_icon_manager_v1::{self, XdgToplevelIconManagerV1},
    xdg_toplevel_icon_v1::XdgToplevelIconV1,
};

use crate::wl_dispatch;
use crate::wl_pump::{ShmBuffer, insert_pair_client, pong_wm_base};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NamePreset {
    Valid,
    Empty,
    Traversal,
}

impl NamePreset {
    pub const ALL: [Self; 3] = [Self::Valid, Self::Empty, Self::Traversal];

    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Valid => "org.example.TearIcon",
            Self::Empty => "",
            Self::Traversal => "../etc/passwd",
        }
    }

    pub fn expected(self) -> Option<String> {
        match self {
            Self::Valid => Some("org.example.TearIcon".to_owned()),
            Self::Empty | Self::Traversal => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BufferPreset {
    ArgbPremul32,
    Xrgb64,
    Abgr16,
    Xbgr24,
}

impl BufferPreset {
    pub const ALL: [Self; 4] = [Self::ArgbPremul32, Self::Xrgb64, Self::Abgr16, Self::Xbgr24];

    pub const fn spec(self) -> (i32, wl_shm::Format, u32, i32, [u8; 4]) {
        match self {
            Self::ArgbPremul32 => (
                32,
                wl_shm::Format::Argb8888,
                0x8040_0080,
                1,
                [128, 0, 255, 128],
            ),
            Self::Xrgb64 => (
                64,
                wl_shm::Format::Xrgb8888,
                0x0011_2233,
                2,
                [0x11, 0x22, 0x33, 255],
            ),
            Self::Abgr16 => (
                16,
                wl_shm::Format::Abgr8888,
                0xFF33_2211,
                1,
                [0x11, 0x22, 0x33, 255],
            ),
            Self::Xbgr24 => (
                24,
                wl_shm::Format::Xbgr8888,
                0x0044_5566,
                1,
                [0x66, 0x55, 0x44, 255],
            ),
        }
    }
}

pub fn create_icon_shm_buffer<S>(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<S>,
    width: i32,
    height: i32,
    format: wl_shm::Format,
    word: u32,
) -> Result<ShmBuffer, Failure>
where
    S: wayland_client::Dispatch<wl_shm_pool::WlShmPool, ()>
        + wayland_client::Dispatch<wl_buffer::WlBuffer, ()>
        + 'static,
{
    let w = width.max(1);
    let h = height.max(1);
    let stride = w * 4;
    let total = (stride * h) as usize;
    let mut pixels = Vec::with_capacity(total);
    for _ in 0..(w * h) {
        pixels.extend_from_slice(&word.to_ne_bytes());
    }
    let fd = memfd_create("kylver-tear-icon", MemfdFlags::CLOEXEC)
        .map_err(|e| Failure::assert("memfd", format!("memfd_create failed: {e}")))?;
    let mut file = File::from(fd);
    file.write_all(&pixels)
        .map_err(|e| Failure::assert("shm-write", format!("write shm pixels: {e}")))?;
    let pool = shm.create_pool(file.as_fd(), stride * h, qh, ());
    let buffer = pool.create_buffer(0, w, h, stride, format, qh, ());
    Ok(ShmBuffer {
        _file: file,
        pool,
        buffer,
        width: w,
        height: h,
    })
}

pub struct TrackedToplevel {
    pub wl_surface: wl_surface::WlSurface,
    pub xdg_surface: XdgSurface,
    pub toplevel: XdgToplevel,
    pub buffer: ShmBuffer,
}

impl TrackedToplevel {
    pub fn destroy(self) {
        self.toplevel.destroy();
        self.xdg_surface.destroy();
        self.buffer.destroy();
        self.wl_surface.destroy();
    }
}

pub struct ActiveIconHandle {
    pub icon: XdgToplevelIconV1,
    pub buffers: Vec<ShmBuffer>,
}

impl ActiveIconHandle {
    pub fn destroy(self) {
        self.icon.destroy();
        for buf in self.buffers {
            buf.destroy();
        }
    }
}

#[derive(Default)]
pub struct IconClientData {
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub shm: Option<wl_shm::WlShm>,
    pub wm_base: Option<XdgWmBase>,
    pub single_pixel: Option<WpSinglePixelBufferManagerV1>,
    pub icon_mgr_global: Option<(u32, u32)>,
    pub icon_mgr: Option<XdgToplevelIconManagerV1>,
    pub icon_sizes: Vec<i32>,
    pub icon_done_count: u32,
}

pub struct ConnectedIconClient {
    pub conn: Connection,
    pub queue: EventQueue<IconClientData>,
    pub qh: QueueHandle<IconClientData>,
    pub data: IconClientData,
    pub toplevel: Option<TrackedToplevel>,
    pub active_icon: Option<ActiveIconHandle>,
}

impl ConnectedIconClient {
    pub fn connect_pair(display: &mut Display<KylverState>) -> Result<Self, Failure> {
        let (_server_client, conn) = insert_pair_client(display, ClientState::default())?;
        let queue = conn.new_event_queue::<IconClientData>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        Ok(Self {
            conn,
            queue,
            qh,
            data: IconClientData::default(),
            toplevel: None,
            active_icon: None,
        })
    }
}

wl_dispatch!(IconClientData, wl_registry::WlRegistry, () => on_registry(proxy, queue));
wl_dispatch!(IconClientData, XdgWmBase, () => pong_wm_base(proxy));
wl_dispatch!(IconClientData, XdgSurface, () => on_xdg_surface(proxy));
wl_dispatch!(IconClientData, XdgToplevelIconManagerV1, () => on_icon_mgr);

fn on_registry(
    state: &mut IconClientData,
    event: wl_registry::Event,
    reg: &wl_registry::WlRegistry,
    qh: &QueueHandle<IconClientData>,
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
        "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
        "wp_single_pixel_buffer_manager_v1" => {
            state.single_pixel = Some(reg.bind(name, version.min(1), qh, ()));
        }
        "xdg_toplevel_icon_manager_v1" => {
            state.icon_mgr_global = Some((name, version));
            state.icon_mgr = Some(reg.bind(name, version.min(1), qh, ()));
        }
        _ => {}
    }
}

fn on_xdg_surface(_state: &mut IconClientData, event: xdg_surface::Event, surf: &XdgSurface) {
    if let xdg_surface::Event::Configure { serial } = event {
        surf.ack_configure(serial);
    }
}

fn on_icon_mgr(state: &mut IconClientData, event: xdg_toplevel_icon_manager_v1::Event) {
    match event {
        xdg_toplevel_icon_manager_v1::Event::IconSize { size } => state.icon_sizes.push(size),
        xdg_toplevel_icon_manager_v1::Event::Done => state.icon_done_count += 1,
        _ => {}
    }
}

pub fn connect_probe_client(
    display: &mut Display<KylverState>,
) -> Result<(Client, ConnectedIconClient), Failure> {
    let (server_client, conn) = insert_pair_client(display, ClientState::default())?;
    let queue = conn.new_event_queue::<IconClientData>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    Ok((
        server_client,
        ConnectedIconClient {
            conn,
            queue,
            qh,
            data: IconClientData::default(),
            toplevel: None,
            active_icon: None,
        },
    ))
}

delegate_noop!(IconClientData: ignore wl_compositor::WlCompositor);
delegate_noop!(IconClientData: ignore wl_shm::WlShm);
delegate_noop!(IconClientData: ignore wl_shm_pool::WlShmPool);
delegate_noop!(IconClientData: ignore wl_buffer::WlBuffer);
delegate_noop!(IconClientData: ignore wl_surface::WlSurface);
delegate_noop!(IconClientData: ignore XdgToplevel);
delegate_noop!(IconClientData: ignore WpSinglePixelBufferManagerV1);
delegate_noop!(IconClientData: ignore XdgToplevelIconV1);
