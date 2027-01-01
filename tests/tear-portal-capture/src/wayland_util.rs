// SPDX-License-Identifier: MIT

use std::{
    fs::File,
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
    sync::Arc,
};

use kylver_compositor::state::{ClientState, KylverState};
use kylver_core::Size;
use kylver_protocol::ipc::OutputSummary;
use rustix::fs::MemfdFlags;
use smithay::reexports::wayland_server::Display;
use tear_host::Failure;
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle,
    protocol::{wl_buffer, wl_shm, wl_shm_pool},
};

#[derive(Clone, Copy)]
pub struct ShmSpec {
    pub width: u32,
    pub height: u32,
    pub format: wl_shm::Format,
    pub pixel: [u8; 4],
}

impl ShmSpec {
    pub const fn argb(width: u32, height: u32, pixel: [u8; 4]) -> Self {
        Self {
            width,
            height,
            format: wl_shm::Format::Argb8888,
            pixel,
        }
    }
}

pub struct ShmBuffer {
    pub _file: File,
    pub pool: wl_shm_pool::WlShmPool,
    pub buffer: wl_buffer::WlBuffer,
}

impl Drop for ShmBuffer {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}

pub fn create_shm_buffer<D>(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<D>,
    spec: ShmSpec,
) -> Result<ShmBuffer, String>
where
    D: Dispatch<wl_shm_pool::WlShmPool, ()> + Dispatch<wl_buffer::WlBuffer, ()> + 'static,
{
    let bpp: u32 = match spec.format {
        wl_shm::Format::Rgb565 => 2,
        wl_shm::Format::C8 => 1,
        _ => 4,
    };
    let stride = spec.width.saturating_mul(bpp);
    let byte_len = usize::try_from(stride.saturating_mul(spec.height))
        .map_err(|e| format!("buffer byte_len overflow: {e}"))?;
    let mut data = vec![0_u8; byte_len];
    if bpp == 4 {
        for chunk in data.as_chunks_mut::<4>().0 {
            chunk.copy_from_slice(&spec.pixel);
        }
    } else {
        data.fill(spec.pixel[0]);
    }
    let fd = rustix::fs::memfd_create("kylver-tear-shm", MemfdFlags::CLOEXEC)
        .map_err(|e| format!("memfd_create failed: {e}"))?;
    let mut file = File::from(fd);
    file.write_all(&data)
        .map_err(|e| format!("write shm data failed: {e}"))?;
    let byte_len_i32 = i32::try_from(byte_len).map_err(|e| format!("byte_len exceeds i32: {e}"))?;
    let width_i32 = i32::try_from(spec.width).map_err(|e| format!("width exceeds i32: {e}"))?;
    let height_i32 = i32::try_from(spec.height).map_err(|e| format!("height exceeds i32: {e}"))?;
    let stride_i32 = i32::try_from(stride).map_err(|e| format!("stride exceeds i32: {e}"))?;
    let pool = shm.create_pool(file.as_fd(), byte_len_i32, qh, ());
    let buffer = pool.create_buffer(0, width_i32, height_i32, stride_i32, spec.format, qh, ());
    Ok(ShmBuffer {
        _file: file,
        pool,
        buffer,
    })
}

pub fn init_headless_compositor(
    socket_name: &str,
    size: Size,
) -> Result<(Display<KylverState>, KylverState, TempDir), Failure> {
    let tmp =
        TempDir::new().map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
    let display: Display<KylverState> = Display::new()
        .map_err(|e| Failure::assert("display-init", format!("Display::new failed: {e}")))?;
    let mut state = KylverState::new(
        display.handle(),
        socket_name.to_owned(),
        size,
        false,
        None,
        None,
        None,
    )
    .map_err(|e| Failure::assert("state-init", format!("KylverState::new failed: {e}")))?;
    state.headless_mode = true;
    Ok((display, state, tmp))
}

pub fn connect_pair(
    display: &mut Display<KylverState>,
    client_state: ClientState,
) -> Result<Connection, String> {
    let (srv, cli) = UnixStream::pair().map_err(|e| format!("UnixStream::pair failed: {e}"))?;
    display
        .handle()
        .insert_client(srv, Arc::new(client_state))
        .map_err(|e| format!("insert_client failed: {e}"))?;
    Connection::from_socket(cli).map_err(|e| format!("Connection::from_socket failed: {e}"))
}

pub fn pump_queue<T>(
    conn: &Connection,
    queue: &mut EventQueue<T>,
    client_state: &mut T,
    server: (&mut Display<KylverState>, &mut KylverState),
) -> Result<(), String> {
    let (display, comp_state) = server;
    for _ in 0..4 {
        let _ = conn.flush();
        display
            .dispatch_clients(comp_state)
            .map_err(|e| format!("dispatch_clients failed: {e}"))?;
        display
            .flush_clients()
            .map_err(|e| format!("flush_clients failed: {e}"))?;
        let _ = queue.dispatch_pending(client_state);
        if let Some(guard) = queue.prepare_read() {
            let _ = guard.read();
        }
        let _ = queue.dispatch_pending(client_state);
    }
    Ok(())
}

pub fn secondary_output_summary(name: &str, size: (u32, u32), x: i32) -> OutputSummary {
    OutputSummary {
        name: name.to_owned(),
        width: size.0,
        height: size.1,
        refresh_mhz: 60_000,
        scale_120: 120,
        x,
        y: 0,
        transform: 0,
        enabled: true,
        ..OutputSummary::default()
    }
}

#[derive(Default)]
struct RawGlobalList {
    globals: std::collections::BTreeMap<String, (u32, u32)>,
}

impl Dispatch<wayland_client::protocol::wl_registry::WlRegistry, ()> for RawGlobalList {
    fn event(
        state: &mut Self,
        _registry: &wayland_client::protocol::wl_registry::WlRegistry,
        event: wayland_client::protocol::wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wayland_client::protocol::wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.insert(interface, (name, version));
        }
    }
}

impl Dispatch<kylver_protocol::wayland::client::kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1, ()>
    for RawGlobalList
{
    fn event(
        _state: &mut Self,
        _proxy: &kylver_protocol::wayland::client::kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1,
        _event: kylver_protocol::wayland::client::kylver_portal_bridge_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

pub fn find_portal_bridge_global(
    display: &mut Display<KylverState>,
    comp_state: &mut KylverState,
) -> Result<(u32, u32), (String, String)> {
    let conn = connect_pair(display, ClientState::trusted_portal())
        .map_err(|e| ("portal-global-conn".to_owned(), e))?;
    let mut queue = conn.new_event_queue::<RawGlobalList>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut list = RawGlobalList::default();
    pump_queue(&conn, &mut queue, &mut list, (display, comp_state))
        .map_err(|e| ("portal-global-pump".to_owned(), e))?;
    list.globals
        .get("kylver_portal_bridge_manager_v1")
        .copied()
        .ok_or_else(|| {
            (
                "portal-global-missing".to_owned(),
                format!(
                    "trusted_portal client missing kylver_portal_bridge_manager_v1: {:?}",
                    list.globals
                ),
            )
        })
}

pub fn assert_client_cannot_see_or_bind_portal_bridge(
    display: &mut Display<KylverState>,
    comp_state: &mut KylverState,
    client_state: ClientState,
    label: &str,
    global_name: u32,
    global_version: u32,
) -> Result<(), (String, String)> {
    let conn = connect_pair(display, client_state).map_err(|e| (format!("{label}-conn"), e))?;
    let mut queue = conn.new_event_queue::<RawGlobalList>();
    let qh = queue.handle();
    let reg = conn.display().get_registry(&qh, ());
    let mut list = RawGlobalList::default();
    pump_queue(&conn, &mut queue, &mut list, (display, comp_state))
        .map_err(|e| (format!("{label}-pump"), e))?;
    if !list.globals.contains_key("wl_compositor") {
        return Err((
            format!("{label}-missing-wl"),
            format!("{label} missing wl_compositor: {:?}", list.globals),
        ));
    }
    if list.globals.contains_key("kylver_portal_bridge_manager_v1") {
        return Err((
            format!("{label}-bridge-exposed"),
            format!("{label} must not see kylver_portal_bridge_manager_v1"),
        ));
    }
    let _: kylver_protocol::wayland::client::kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1 =
        reg.bind(global_name, global_version.min(4), &qh, ());
    let _ = conn.flush();
    let mut rejected = false;
    for _ in 0..8 {
        let _ = display.dispatch_clients(comp_state);
        let _ = display.flush_clients();
        let _ = queue.dispatch_pending(&mut list);
        if let Some(guard) = queue.prepare_read() {
            match guard.read() {
                Ok(_) => {}
                Err(wayland_client::backend::WaylandError::Protocol(_)) => {
                    rejected = true;
                    break;
                }
                Err(wayland_client::backend::WaylandError::Io(err))
                    if err.kind() == std::io::ErrorKind::InvalidInput =>
                {
                    rejected = true;
                    break;
                }
                Err(wayland_client::backend::WaylandError::Io(err))
                    if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => {
                    rejected = true;
                    break;
                }
            }
        }
        let _ = queue.dispatch_pending(&mut list);
        if conn.protocol_error().is_some() {
            rejected = true;
            break;
        }
    }
    if !rejected {
        return Err((
            format!("{label}-bind-allowed"),
            format!("{label} was not rejected binding kylver_portal_bridge_manager_v1"),
        ));
    }
    Ok(())
}
