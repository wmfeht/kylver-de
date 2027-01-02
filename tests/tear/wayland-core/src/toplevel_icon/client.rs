// SPDX-License-Identifier: MIT

use std::fs::File;
use std::io::Write as _;
use std::os::fd::AsFd as _;
use std::sync::Arc;

use kylver_compositor::state::{ClientState, KylverState};
use rustix::fs::{MemfdFlags, memfd_create};
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::{Client, Display};
use smithay::wayland::security_context::SecurityContext;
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

use kylver_tear_support::wayland::{ShmBuffer, insert_pair_client, pong_wm_base};
use kylver_tear_support::wl_dispatch;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NamePreset {
    Valid,
    Trimmed,
    Empty,
    Whitespace,
    Traversal,
    AbsPath,
    Backslash,
    LeadingDot,
    InternalDotDot,
    ControlChar,
    MaxLen255,
    OverMax256,
}

impl NamePreset {
    pub const ALL: [Self; 12] = [
        Self::Valid,
        Self::Trimmed,
        Self::Empty,
        Self::Whitespace,
        Self::Traversal,
        Self::AbsPath,
        Self::Backslash,
        Self::LeadingDot,
        Self::InternalDotDot,
        Self::ControlChar,
        Self::MaxLen255,
        Self::OverMax256,
    ];

    pub fn wire_name(self) -> String {
        match self {
            Self::Valid => "org.example.TearIcon".to_owned(),
            Self::Trimmed => "  org.example.Trimmed  ".to_owned(),
            Self::Empty => String::new(),
            Self::Whitespace => "   ".to_owned(),
            Self::Traversal => "../etc/passwd".to_owned(),
            Self::AbsPath => "/usr/share/icons/app.png".to_owned(),
            Self::Backslash => "foo\\bar".to_owned(),
            Self::LeadingDot => ".hidden".to_owned(),
            Self::InternalDotDot => "org..example".to_owned(),
            Self::ControlChar => "bad\nname".to_owned(),
            Self::MaxLen255 => "a".repeat(255),
            Self::OverMax256 => "a".repeat(256),
        }
    }

    pub fn expected(self) -> Option<String> {
        match self {
            Self::Valid => Some("org.example.TearIcon".to_owned()),
            Self::Trimmed => Some("org.example.Trimmed".to_owned()),
            Self::MaxLen255 => Some("a".repeat(255)),
            Self::Empty
            | Self::Whitespace
            | Self::Traversal
            | Self::AbsPath
            | Self::Backslash
            | Self::LeadingDot
            | Self::InternalDotDot
            | Self::ControlChar
            | Self::OverMax256 => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BufferPreset {
    ArgbPremul32,
    ArgbAlphaZeroRgb,
    ArgbOverPremul,
    AbgrPremul32,
    Xrgb64,
    Abgr16,
    Xbgr24,
}

impl BufferPreset {
    pub const ALL: [Self; 7] = [
        Self::ArgbPremul32,
        Self::ArgbAlphaZeroRgb,
        Self::ArgbOverPremul,
        Self::AbgrPremul32,
        Self::Xrgb64,
        Self::Abgr16,
        Self::Xbgr24,
    ];

    pub const fn spec(self) -> (i32, wl_shm::Format, u32, i32, [u8; 4]) {
        match self {
            Self::ArgbPremul32 => (
                32,
                wl_shm::Format::Argb8888,
                0x8040_0080,
                1,
                [128, 0, 255, 128],
            ),
            Self::ArgbAlphaZeroRgb => (16, wl_shm::Format::Argb8888, 0x00FF_8040, 1, [0, 0, 0, 0]),
            Self::ArgbOverPremul => (
                16,
                wl_shm::Format::Argb8888,
                0x40FF_8020,
                1,
                [255, 255, 128, 64],
            ),
            Self::AbgrPremul32 => (
                32,
                wl_shm::Format::Abgr8888,
                0x8080_0040,
                1,
                [128, 0, 255, 128],
            ),
            Self::Xrgb64 => (
                64,
                wl_shm::Format::Xrgb8888,
                0x5511_2233,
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
                0xAA44_5566,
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

pub fn create_icon_shm_buffer_padded<S>(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<S>,
    dim: i32,
    format: wl_shm::Format,
    word: u32,
    offset: i32,
    row_pad_bytes: i32,
) -> Result<ShmBuffer, Failure>
where
    S: wayland_client::Dispatch<wl_shm_pool::WlShmPool, ()>
        + wayland_client::Dispatch<wl_buffer::WlBuffer, ()>
        + 'static,
{
    let stride = dim * 4 + row_pad_bytes;
    let pool_len = offset + stride * dim;
    let mut bytes = vec![0xDE_u8; pool_len as usize];
    let px_bytes = word.to_ne_bytes();
    for y in 0..dim {
        let row_start = (offset + y * stride) as usize;
        for x in 0..dim {
            let start = row_start + (x * 4) as usize;
            bytes[start..start + 4].copy_from_slice(&px_bytes);
        }
    }
    let fd = memfd_create("kylver-tear-icon-pad", MemfdFlags::CLOEXEC)
        .map_err(|e| Failure::assert("memfd", format!("memfd_create failed: {e}")))?;
    let mut file = File::from(fd);
    file.write_all(&bytes)
        .map_err(|e| Failure::assert("shm-write", format!("write padded shm pixels: {e}")))?;
    let pool = shm.create_pool(file.as_fd(), pool_len, qh, ());
    let buffer = pool.create_buffer(offset, dim, dim, stride, format, qh, ());
    Ok(ShmBuffer {
        _file: file,
        pool,
        buffer,
        width: dim,
        height: dim,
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
    pub registry: Option<wl_registry::WlRegistry>,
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
        Ok(Self::from_connection(conn))
    }

    pub fn from_connection(conn: Connection) -> Self {
        let queue = conn.new_event_queue::<IconClientData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let data = IconClientData {
            registry: Some(registry),
            ..IconClientData::default()
        };
        Self {
            conn,
            queue,
            qh,
            data,
            toplevel: None,
            active_icon: None,
        }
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
    Ok((server_client, ConnectedIconClient::from_connection(conn)))
}

pub fn connect_sandboxed_probe_client(
    display: &mut Display<KylverState>,
    creator_client_id: smithay::reexports::wayland_server::backend::ClientId,
) -> Result<(Client, ConnectedIconClient), Failure> {
    let (srv, cli) = std::os::unix::net::UnixStream::pair()
        .map_err(|e| Failure::assert("socketpair", format!("UnixStream::pair failed: {e}")))?;
    let mut client_state = ClientState::default();
    client_state.security_context = Some(SecurityContext {
        sandbox_engine: Some("flatpak".to_owned()),
        app_id: Some("org.example.TearSandboxed".to_owned()),
        instance_id: Some("tear-sbx-icon".to_owned()),
        creator_client_id,
    });
    let server_client = display
        .handle()
        .insert_client(srv, Arc::new(client_state))
        .map_err(|e| Failure::assert("insert-client", format!("insert_client failed: {e}")))?;
    let conn = Connection::from_socket(cli)
        .map_err(|e| Failure::assert("client-conn", format!("Connection::from_socket: {e}")))?;
    Ok((server_client, ConnectedIconClient::from_connection(conn)))
}

delegate_noop!(IconClientData: ignore wl_compositor::WlCompositor);
delegate_noop!(IconClientData: ignore wl_shm::WlShm);
delegate_noop!(IconClientData: ignore wl_shm_pool::WlShmPool);
delegate_noop!(IconClientData: ignore wl_buffer::WlBuffer);
delegate_noop!(IconClientData: ignore wl_surface::WlSurface);
delegate_noop!(IconClientData: ignore XdgToplevel);
delegate_noop!(IconClientData: ignore WpSinglePixelBufferManagerV1);
delegate_noop!(IconClientData: ignore XdgToplevelIconV1);
