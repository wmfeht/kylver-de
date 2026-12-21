// SPDX-License-Identifier: MIT

use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;

use anyhow::{Result, ensure};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

struct Client {
    surface: wl_surface::WlSurface,
    shm: wl_shm::WlShm,
    size: (i32, i32),
    mapped: bool,
    closed: bool,
}

pub(super) struct Worker {
    stop: UnixStream,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.stop.shutdown(std::net::Shutdown::Both);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(super) fn spawn(display: &Path, index: usize) -> Result<Worker> {
    let socket = UnixStream::connect(display)?;
    let connection = Connection::from_socket(socket)?;
    let (globals, mut queue) = registry_queue_init::<Client>(&connection)?;
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ())?;
    let wm: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=1, ())?;
    let surface = compositor.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surface, &qh, ());
    let top = xdg.get_toplevel(&qh, ());
    top.set_app_id(format!("org.kylver.Fixture{index}"));
    top.set_title(format!("Fixture {index}"));
    surface.commit();
    let mut client = Client {
        surface,
        shm: globals.bind(&qh, 1..=1, ())?,
        size: (480, 320),
        mapped: false,
        closed: false,
    };
    queue.roundtrip(&mut client)?;
    queue.roundtrip(&mut client)?;
    ensure!(client.mapped, "client was not configured");
    let (stop, notify) = UnixStream::pair()?;
    let thread = std::thread::Builder::new()
        .name(format!("fixture-{index}"))
        .spawn(move || {
            use rustix::event::{PollFd, PollFlags, poll};
            while !client.closed
                && queue.dispatch_pending(&mut client).is_ok()
                && connection.flush().is_ok()
            {
                let Some(read) = queue.prepare_read() else {
                    continue;
                };
                let mut fds = [
                    PollFd::new(&notify, PollFlags::IN),
                    PollFd::from_borrowed_fd(read.connection_fd(), PollFlags::IN),
                ];
                if poll(&mut fds, None).is_err()
                    || !fds[0].revents().is_empty()
                    || read.read().is_err()
                {
                    break;
                }
            }
        })?;
    Ok(Worker {
        stop,
        thread: Some(thread),
    })
}

impl Client {
    fn attach(&self, qh: &QueueHandle<Self>) -> Result<()> {
        let (width, height) = self.size;
        let len = width * height * 4;
        let backing = tempfile::tempfile()?;
        backing.set_len(len as u64)?;
        let pool = self.shm.create_pool(backing.as_fd(), len, qh, ());
        let buffer = pool.create_buffer(
            0,
            width,
            height,
            width * 4,
            wl_shm::Format::Xrgb8888,
            qh,
            (),
        );
        self.surface.attach(Some(&buffer), 0, 0);
        self.surface.damage(0, 0, width, height);
        self.surface.commit();
        pool.destroy();
        Ok(())
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Client {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Client {
    fn event(
        _: &mut Self,
        wm: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Client {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } if width > 0 && height > 0 => {
                state.size = (width.min(4096), height.min(4096))
            }
            xdg_toplevel::Event::Close => state.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Client {
    fn event(
        state: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            state.mapped = state.attach(qh).is_ok();
            state.closed = !state.mapped;
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for Client {
    fn event(
        _: &mut Self,
        buffer: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            buffer.destroy();
        }
    }
}

delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_surface::WlSurface);
delegate_noop!(Client: ignore wl_shm::WlShm);
delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
