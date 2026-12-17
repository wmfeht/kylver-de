// SPDX-License-Identifier: MIT

//! In-process Wayland clients used by the end-to-end suite.
use super::*;

// Keep the registry and both ends of the socket alive for the whole run.
// Fields drop in reverse order of the original connection setup.
pub(super) struct Peer<D> {
    pub(super) data: D,
    _registry: WlRegistry,
    qh: QueueHandle<D>,
    pub(super) queue: EventQueue<D>,
    conn: Connection,
    _server_client: smithay::reexports::wayland_server::Client,
}

impl<D: 'static> Peer<D> {
    pub(super) fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        for _ in 0..6 {
            self.pump_once(display, state);
            if let Some(guard) = self.conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.data);
        }
    }

    pub(super) fn pump_once(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) {
        self.conn.flush().expect("client flush");
        display.dispatch_clients(state).expect("server dispatch");
        display.flush_clients().expect("server flush");
        let _ = self.queue.dispatch_pending(&mut self.data);
    }
}

impl<D: Dispatch<WlRegistry, ()> + Default + 'static> Peer<D> {
    fn bind(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        server_client: smithay::reexports::wayland_server::Client,
        conn: Connection,
    ) -> Self {
        let queue = conn.new_event_queue::<D>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut peer = Self {
            data: D::default(),
            _registry: registry,
            qh,
            queue,
            conn,
            _server_client: server_client,
        };
        peer.pump(display, state);
        peer
    }
}

impl Peer<BenchWaylandClient> {
    pub(super) fn connect(display: &mut Display<KylverState>, state: &mut KylverState) -> Self {
        // Connect Wayland client via UnixStream::pair (zero host socket touched).
        let (wl_server_sock, wl_client_sock) = UnixStream::pair().expect("wl UnixStream::pair");
        let wl_server_client = display
            .handle()
            .insert_client(wl_server_sock, Arc::new(ClientState::default()))
            .expect("insert Wayland client");
        let wl_conn = Connection::from_socket(wl_client_sock).expect("wl Connection");
        Self::bind(display, state, wl_server_client, wl_conn)
    }
}

impl Peer<BenchShellClient> {
    pub(super) fn connect(display: &mut Display<KylverState>, state: &mut KylverState) -> Self {
        let (sh_server_sock, sh_client_sock) = UnixStream::pair().expect("shell UnixStream::pair");
        let sh_server_client = display
            .handle()
            .insert_client(sh_server_sock, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell");
        let sh_conn = Connection::from_socket(sh_client_sock).expect("shell Connection");
        Self::bind(display, state, sh_server_client, sh_conn)
    }
}

fn settle_springs(state: &mut KylverState) {
    for _ in 0..240 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
}

struct SolidShmBuffer {
    _file: File,
    _pool: WlShmPool,
    buffer: WlBuffer,
}

fn create_solid_shm_buffer(
    shm: &WlShm,
    qh: &QueueHandle<BenchWaylandClient>,
    (width, height): (i32, i32),
    rgba: [u8; 4],
) -> SolidShmBuffer {
    let stride = width * 4;
    let total = (stride * height) as usize;
    let bgra = [rgba[2], rgba[1], rgba[0], rgba[3]];
    let mut pixels = vec![0_u8; total];
    for px in pixels.as_chunks_mut::<4>().0 {
        *px = bgra;
    }
    let mut file = tempfile::tempfile().expect("shm tempfile");
    file.write_all(&pixels).expect("write shm pixels");
    file.flush().expect("flush shm file");
    let pool = shm.create_pool(file.as_fd(), total as i32, qh, ());
    let buffer = pool.create_buffer(0, width, height, stride, wl_shm::Format::Argb8888, qh, ());
    SolidShmBuffer {
        _file: file,
        _pool: pool,
        buffer,
    }
}

pub(super) struct WaylandBenchWindow {
    _surface: WlSurface,
    _xdg_surface: XdgSurface,
    _toplevel: XdgToplevel,
    _buffer: SolidShmBuffer,
}

pub(super) struct WindowGlobals {
    wm_base: XdgWmBase,
    shm: WlShm,
    comp: WlCompositor,
}

impl WindowGlobals {
    pub(super) fn bind(wl_client: &BenchWaylandClient) -> Self {
        let comp = wl_client
            .compositor
            .as_ref()
            .expect("wl_compositor")
            .clone();
        let shm = wl_client.shm.as_ref().expect("wl_shm").clone();
        let wm_base = wl_client.wm_base.as_ref().expect("xdg_wm_base").clone();
        Self { wm_base, shm, comp }
    }

    pub(super) fn spawn_windows(
        &self,
        (display, state): (&mut Display<KylverState>, &mut KylverState),
        client: &mut Peer<BenchWaylandClient>,
        size: (u32, u32),
    ) -> Vec<WaylandBenchWindow> {
        let (out_w, out_h) = size;
        // Spawn 4 live wl_shm client windows (2 tiled + 2 floating).
        let mut windows = Vec::with_capacity(4);
        let win_colors = [
            [235_u8, 110, 35, 255],
            [40, 175, 225, 255],
            [150, 88, 228, 255],
            [62, 196, 130, 255],
        ];
        let tile_w = ((out_w as i32) - 24) / 2;
        let tile_h = (out_h as i32) - 50;
        let float_rects = floating_rects(out_w, out_h);
        for (idx, rgba) in win_colors.into_iter().enumerate() {
            let surface = self.comp.create_surface(&client.qh, ());
            let xdg_surface = self.wm_base.get_xdg_surface(&surface, &client.qh, ());
            let toplevel = xdg_surface.get_toplevel(&client.qh, ());
            toplevel.set_title(format!("Bench Window {}", idx + 1));
            surface.commit();
            client.pump(display, state);
            let (buf_w, buf_h) = if idx >= 2 {
                let r = float_rects[idx - 2];
                let wid = *state
                    .core
                    .window_order()
                    .last()
                    .expect("floating window id");
                state.dispatch(Action::ToggleFloating { id: wid });
                state.dispatch(Action::SetFloatingRect { id: wid, rect: r });
                (r.width as i32, r.height as i32)
            } else {
                (tile_w, tile_h)
            };

            let buf = create_solid_shm_buffer(
                &self.shm,
                &client.qh,
                (buf_w.max(64), buf_h.max(64)),
                rgba,
            );
            surface.attach(Some(&buf.buffer), 0, 0);
            surface.damage_buffer(0, 0, buf_w.max(64), buf_h.max(64));
            surface.commit();
            client.pump(display, state);
            windows.push(WaylandBenchWindow {
                _surface: surface,
                _xdg_surface: xdg_surface,
                _toplevel: toplevel,
                _buffer: buf,
            });
        }
        settle_springs(state);
        windows
    }
}

fn floating_rects(out_w: u32, out_h: u32) -> [Rect; 2] {
    [
        Rect::new(
            (out_w as f32) * 0.14,
            (out_h as f32) * 0.16,
            (out_w as f32) * 0.34,
            (out_h as f32) * 0.42,
        ),
        Rect::new(
            (out_w as f32) * 0.44,
            (out_h as f32) * 0.24,
            (out_w as f32) * 0.34,
            (out_h as f32) * 0.42,
        ),
    ]
}
