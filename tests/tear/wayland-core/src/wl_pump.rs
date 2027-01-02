// SPDX-License-Identifier: MIT

use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use kylver_compositor::monitors::MonitorConfigStore;
use kylver_compositor::state::{ClientState, KylverState};
use kylver_core::Size;
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::reexports::wayland_server::{Client, Display};
use tear_host::Failure;
use wayland_client::protocol::{wl_buffer, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};

#[macro_export]
macro_rules! wl_dispatch {
    ($client:ty, $proxy:ty, $data:ty => $handler:ident $(($($extra:ident),+))?) => {
        impl ::wayland_client::Dispatch<$proxy, $data> for $client {
            fn event(
                state: &mut Self,
                _proxy: &$proxy,
                event: <$proxy as ::wayland_client::Proxy>::Event,
                _data: &$data,
                _: &::wayland_client::Connection,
                _queue: &::wayland_client::QueueHandle<Self>,
            ) {
                $handler(state, event $($(, $crate::wl_dispatch!(@arg $extra _proxy _data _queue))+)?);
            }
        }
    };
    (@arg proxy $p:ident $d:ident $q:ident) => { $p };
    (@arg data $p:ident $d:ident $q:ident) => { *$d };
    (@arg queue $p:ident $d:ident $q:ident) => { $q };
}

pub fn pong_wm_base<C>(
    _: &mut C,
    event: wayland_protocols::xdg::shell::client::xdg_wm_base::Event,
    wm: &wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase,
) {
    if let wayland_protocols::xdg::shell::client::xdg_wm_base::Event::Ping { serial } = event {
        wm.pong(serial);
    }
}

pub struct ShmBuffer {
    pub _file: File,
    pub pool: wl_shm_pool::WlShmPool,
    pub buffer: wl_buffer::WlBuffer,
    pub width: i32,
    pub height: i32,
}

impl ShmBuffer {
    pub fn destroy(self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}

pub fn create_headless_display(
    name: &str,
    size: Size,
) -> Result<(Display<KylverState>, KylverState), Failure> {
    let display: Display<KylverState> = Display::new()
        .map_err(|e| Failure::assert("display-new", format!("Display::new failed: {e}")))?;
    let mut state = KylverState::new(
        display.handle(),
        name.to_owned(),
        size,
        false,
        None,
        None,
        None,
    )
    .map_err(|e| Failure::assert("state-new", format!("KylverState::new failed: {e}")))?;
    state.monitor_store = MonitorConfigStore::in_memory();
    Ok((display, state))
}

pub fn insert_pair_client(
    display: &mut Display<KylverState>,
    client_state: ClientState,
) -> Result<(Client, Connection), Failure> {
    let (srv, cli) = UnixStream::pair()
        .map_err(|e| Failure::assert("socketpair", format!("UnixStream::pair failed: {e}")))?;
    let server_client = display
        .handle()
        .insert_client(srv, Arc::new(client_state))
        .map_err(|e| Failure::assert("insert-client", format!("insert_client failed: {e}")))?;
    let conn = Connection::from_socket(cli)
        .map_err(|e| Failure::assert("client-conn", format!("Connection::from_socket: {e}")))?;
    Ok((server_client, conn))
}

pub fn create_shm_buffer<S>(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<S>,
    width: i32,
    height: i32,
) -> Result<ShmBuffer, Failure>
where
    S: Dispatch<wl_shm_pool::WlShmPool, ()> + Dispatch<wl_buffer::WlBuffer, ()> + 'static,
{
    let w = width.max(1);
    let h = height.max(1);
    let stride = w * 4;
    let total = (stride * h) as usize;
    let fd = memfd_create("kylver-tear-shm", MemfdFlags::CLOEXEC)
        .map_err(|e| Failure::assert("memfd", format!("memfd_create failed: {e}")))?;
    let mut file = File::from(fd);
    file.write_all(&vec![0xff_u8; total])
        .map_err(|e| Failure::assert("shm-write", format!("write shm pixels failed: {e}")))?;
    let pool = shm.create_pool(file.as_fd(), stride * h, qh, ());
    let buffer = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, qh, ());
    Ok(ShmBuffer {
        _file: file,
        pool,
        buffer,
        width: w,
        height: h,
    })
}

pub fn pump_server_only(display: &mut Display<KylverState>, state: &mut KylverState) {
    for _ in 0..4 {
        let _ = display.dispatch_clients(state);
        let _ = display.flush_clients();
    }
}

pub fn pump_client_once<S>(
    conn: &Connection,
    queue: &mut EventQueue<S>,
    client_state: &mut S,
) -> Option<String> {
    let _ = conn.flush();
    for _ in 0..8 {
        let _ = queue.dispatch_pending(client_state);
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        match guard.read() {
            Ok(0) => break,
            Ok(_) => {}
            Err(wayland_client::backend::WaylandError::Io(err))
                if err.kind() == std::io::ErrorKind::WouldBlock =>
            {
                break;
            }
            Err(_) => break,
        }
    }
    let _ = queue.dispatch_pending(client_state);
    let _ = conn.flush();
    conn.protocol_error().map(|err| format!("{err:?}"))
}

pub fn record_first_error(slot: &mut Option<String>, next: Option<String>) {
    if slot.is_none() {
        *slot = next;
    }
}
