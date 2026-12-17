// SPDX-License-Identifier: MIT

//! Common client for scripts/bench-compositors.py. Only uses standard Wayland protocols.

use std::{
    io::Write,
    os::fd::AsFd,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_output, wl_registry, wl_shm, wl_shm_pool,
        wl_surface,
    },
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

#[derive(Default)]
struct Events {
    mode: Option<(i32, i32, i32)>,
    waiting_for: Option<xdg_surface::XdgSurface>,
    frame_done: bool,
}

delegate_noop!(Events: ignore wl_compositor::WlCompositor);
delegate_noop!(Events: ignore wl_surface::WlSurface);
delegate_noop!(Events: ignore wl_shm::WlShm);
delegate_noop!(Events: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Events: ignore wl_buffer::WlBuffer);
delegate_noop!(Events: ignore xdg_toplevel::XdgToplevel);

// Adapt Wayland's fixed Dispatch signature to just the data each handler needs.
macro_rules! dispatch {
    ($proxy:ty, $data:ty, |$state:ident, $obj:ident, $event:ident| $body:block) => {
        impl Dispatch<$proxy, $data> for Events {
            fn event(
                $state: &mut Self,
                $obj: &$proxy,
                $event: <$proxy as wayland_client::Proxy>::Event,
                _: &$data,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) $body
        }
    };
}

dispatch!(wl_registry::WlRegistry, GlobalListContents, |_s, _r, _e| {});

dispatch!(wl_output::WlOutput, (), |state, _output, event| {
    if let wl_output::Event::Mode {
        flags: WEnum::Value(flags),
        width,
        height,
        refresh,
    } = event
        && flags.contains(wl_output::Mode::Current)
    {
        state.mode = Some((width, height, refresh));
    }
});

dispatch!(xdg_wm_base::XdgWmBase, (), |_state, base, event| {
    if let xdg_wm_base::Event::Ping { serial } = event {
        base.pong(serial);
    }
});

dispatch!(xdg_surface::XdgSurface, (), |state, surface, event| {
    if let xdg_surface::Event::Configure { serial } = event {
        surface.ack_configure(serial);
        if state.waiting_for.as_ref() == Some(surface) {
            state.waiting_for = None;
        }
    }
});

dispatch!(wl_callback::WlCallback, (), |state, _callback, _event| {
    state.frame_done = true;
});

struct Probe {
    queue: EventQueue<Events>,
    events: Events,
    compositor: wl_compositor::WlCompositor,
    base: xdg_wm_base::XdgWmBase,
    shm: wl_shm::WlShm,
}

struct Window {
    surface: wl_surface::WlSurface,
    shell: xdg_surface::XdgSurface,
    top: xdg_toplevel::XdgToplevel,
}

impl Probe {
    fn connect() -> Result<Self> {
        let connection = Connection::connect_to_env()?;
        let (globals, mut queue) = registry_queue_init::<Events>(&connection)?;
        let qh = queue.handle();
        let compositor = globals.bind(&qh, 1..=1, ())?;
        let base = globals.bind(&qh, 1..=1, ())?;
        let shm = globals.bind(&qh, 1..=1, ())?;
        let _: wl_output::WlOutput = globals.bind(&qh, 1..=1, ())?;
        let mut events = Events::default();
        queue.roundtrip(&mut events)?;
        ensure!(
            events.mode == Some((1280, 720, 60_000)),
            "expected 1280x720@60, got {:?}",
            events.mode
        );
        Ok(Self {
            queue,
            events,
            compositor,
            base,
            shm,
        })
    }

    // Keep both patterns immutable, including while the server holds a buffer.
    fn buffer(&self, shade: u8) -> Result<wl_buffer::WlBuffer> {
        let mut file = tempfile::tempfile()?;
        let qh = self.queue.handle();
        const SIZE: i32 = 640 * 360 * 4;
        file.write_all(&vec![shade; SIZE as usize])?;
        let pool = self.shm.create_pool(file.as_fd(), SIZE, &qh, ());
        let buf = pool.create_buffer(0, 640, 360, 640 * 4, wl_shm::Format::Xrgb8888, &qh, ());
        pool.destroy();
        Ok(buf)
    }

    fn open(&mut self) -> Result<Window> {
        let qh = self.queue.handle();
        let surface = self.compositor.create_surface(&qh, ());
        let shell = self.base.get_xdg_surface(&surface, &qh, ());
        let top = shell.get_toplevel(&qh, ());
        top.set_app_id("wayland-probe".into());
        self.events.waiting_for = Some(shell.clone());
        surface.commit();
        while self.events.waiting_for.is_some() {
            self.queue.blocking_dispatch(&mut self.events)?;
        }
        Ok(Window {
            surface,
            shell,
            top,
        })
    }

    fn draw(&mut self, window: &Window, buffer: &wl_buffer::WlBuffer) -> Result<()> {
        self.events.frame_done = false;
        window.surface.frame(&self.queue.handle(), ());
        window.surface.attach(Some(buffer), 0, 0);
        window.surface.damage(0, 0, 640, 360);
        window.surface.commit();
        while !self.events.frame_done {
            self.queue.blocking_dispatch(&mut self.events)?;
        }
        Ok(())
    }

    fn sync(&mut self) -> Result<()> {
        self.queue.roundtrip(&mut self.events)?;
        Ok(())
    }

    fn close(&mut self, window: Window) -> Result<()> {
        window.top.destroy();
        window.shell.destroy();
        window.surface.destroy();
        self.sync()
    }
}

fn micros(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1e6
}

fn main() -> Result<()> {
    let mut probe = Probe::connect()?;
    if std::env::args().nth(1).as_deref() == Some("--ready") {
        return Ok(());
    }
    let buffers = [probe.buffer(48)?, probe.buffer(192)?];
    let mut sync = Vec::new();
    for _ in 0..100 {
        let start = Instant::now();
        probe.sync()?;
        sync.push(micros(start));
    }

    let main = probe.open()?;
    let mut frames = Vec::new();
    for i in 0..150 {
        let start = Instant::now();
        probe.draw(&main, &buffers[i % 2])?;
        if i >= 30 {
            frames.push(micros(start));
        }
    }

    let second_buffer = probe.buffer(128)?;
    let mut configure = Vec::new();
    let mut first_frame = Vec::new();
    for _ in 0..30 {
        let start = Instant::now();
        let second = probe.open()?;
        configure.push(micros(start));
        probe.draw(&second, &second_buffer)?;
        first_frame.push(micros(start));
        // Pace from creation, not the callback: some servers signal immediately
        // on map. Leave a separate budget for processing the synchronized close.
        thread::sleep(Duration::from_millis(125).saturating_sub(start.elapsed()));
        probe.close(second)?;
        let interval = Duration::from_millis(225);
        ensure!(
            start.elapsed() < interval,
            "window cycle exceeded {interval:?}"
        );
        thread::sleep(interval.saturating_sub(start.elapsed()));
    }
    probe.close(main)?;
    println!(
        "{}",
        serde_json::json!({
            "sync_us": sync, "configure_us": configure,
            "first_callback_us": first_frame, "callback_us": frames,
        })
    );
    Ok(())
}
