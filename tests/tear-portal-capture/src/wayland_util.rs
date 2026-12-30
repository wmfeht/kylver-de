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
