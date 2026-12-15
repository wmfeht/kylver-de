use std::{
    fs::File,
    io::{Seek as _, SeekFrom, Write as _},
    os::fd::AsFd as _,
};

use wayland_client::protocol::{
    wl_buffer as c_wl_buffer, wl_shm as c_wl_shm, wl_shm_pool as c_wl_shm_pool,
};
use wayland_protocols::{
    wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1,
    xdg::shell::client::{
        xdg_surface as c_xdg_surface, xdg_toplevel as c_xdg_toplevel, xdg_wm_base as c_xdg_wm_base,
    },
};

use super::*;

#[derive(Default)]
struct ShmSpbClient {
    compositor: Option<WlCompositor>,
    shm: Option<c_wl_shm::WlShm>,
    wm_base: Option<c_xdg_wm_base::XdgWmBase>,
    spb_mgr: Option<WpSinglePixelBufferManagerV1>,
    configured: bool,
    releases: usize,
}

impl Dispatch<WlRegistry, ()> for ShmSpbClient {
    fn event(
        s: &mut Self,
        reg: &WlRegistry,
        ev: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => s.compositor = Some(reg.bind(name, version.min(5), qh, ())),
            "wl_shm" => s.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "xdg_wm_base" => s.wm_base = Some(reg.bind(name, version.min(3), qh, ())),
            "wp_single_pixel_buffer_manager_v1" => {
                s.spb_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

impl Dispatch<c_wl_buffer::WlBuffer, ()> for ShmSpbClient {
    fn event(
        s: &mut Self,
        _: &c_wl_buffer::WlBuffer,
        ev: c_wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(ev, c_wl_buffer::Event::Release) {
            s.releases += 1;
        }
    }
}

impl Dispatch<c_xdg_wm_base::XdgWmBase, ()> for ShmSpbClient {
    fn event(
        _: &mut Self,
        wm: &c_xdg_wm_base::XdgWmBase,
        ev: c_xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let c_xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

impl Dispatch<c_xdg_surface::XdgSurface, ()> for ShmSpbClient {
    fn event(
        s: &mut Self,
        xs: &c_xdg_surface::XdgSurface,
        ev: c_xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let c_xdg_surface::Event::Configure { serial } = ev else {
            return;
        };
        xs.ack_configure(serial);
        s.configured = true;
    }
}

delegate_noop!(ShmSpbClient: ignore WlCompositor);
delegate_noop!(ShmSpbClient: ignore WlSurface);
delegate_noop!(ShmSpbClient: ignore c_wl_shm::WlShm);
delegate_noop!(ShmSpbClient: ignore c_wl_shm_pool::WlShmPool);
delegate_noop!(ShmSpbClient: ignore WpSinglePixelBufferManagerV1);
delegate_noop!(ShmSpbClient: ignore c_xdg_toplevel::XdgToplevel);

struct ConnectedShmHarness {
    display: Display<KylverState>,
    state: KylverState,
    _sc: smithay::reexports::wayland_server::Client,
    conn: Connection,
    queue: EventQueue<ShmSpbClient>,
    client: ShmSpbClient,
    surf: WlSurface,
    _xdg: c_xdg_surface::XdgSurface,
    _toplevel: c_xdg_toplevel::XdgToplevel,
}

impl ConnectedShmHarness {
    fn new(name: &str, track_renderer_buffers: bool) -> Self {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            name.to_owned(),
            Size::new(320, 200),
            track_renderer_buffers,
            None,
            None,
            None,
        )
        .expect("init state");
        let (server_sock, client_sock) = UnixStream::pair().expect("pair");
        let sc = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(client_sock).expect("conn");
        let mut queue = conn.new_event_queue::<ShmSpbClient>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut client = ShmSpbClient::default();
        pump_wayland_client(
            (&mut display, &mut state),
            (&conn, &mut queue, &mut client),
            6,
        );

        let comp = client.compositor.as_ref().expect("compositor").clone();
        let wm = client.wm_base.as_ref().expect("xdg_wm_base").clone();
        let surf = comp.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surf, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        surf.commit();
        pump_wayland_client(
            (&mut display, &mut state),
            (&conn, &mut queue, &mut client),
            6,
        );
        assert!(client.configured);

        Self {
            display,
            state,
            _sc: sc,
            conn,
            queue,
            client,
            surf,
            _xdg: xdg,
            _toplevel: toplevel,
        }
    }

    fn pump(&mut self) {
        pump_wayland_client(
            (&mut self.display, &mut self.state),
            (&self.conn, &mut self.queue, &mut self.client),
            6,
        );
    }

    fn qh(&self) -> QueueHandle<ShmSpbClient> {
        self.queue.handle()
    }

    fn server_surface(
        &self,
    ) -> smithay::reexports::wayland_server::protocol::wl_surface::WlSurface {
        self.state
            .windows
            .values()
            .next()
            .and_then(ManagedWindow::wl_surface)
            .expect("server wl_surface")
    }
}

fn fill_shm_region(
    pool_data: &mut [u8],
    offset: usize,
    dims_and_stride: (usize, usize, usize),
    bgra: [u8; 4],
) {
    let (w, h, stride) = dims_and_stride;
    for row in 0..h {
        for col in 0..w {
            let p = offset + row * stride + col * 4;
            pool_data[p..p + 4].copy_from_slice(&bgra);
        }
    }
}

fn init_scene_and_panel_host() -> (MemfdPanelHost, StageBSceneHost) {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    (panel_host, scene_host)
}

fn create_double_buffered_shm_pool(
    h: &ConnectedShmHarness,
) -> (
    File,
    c_wl_shm_pool::WlShmPool,
    c_wl_buffer::WlBuffer,
    c_wl_buffer::WlBuffer,
) {
    let (w, height, stride) = (4_i32, 4_i32, 24_i32);
    let buf_bytes = (stride * height) as usize;
    let (offset1, offset2) = (32_usize, 32_usize + buf_bytes);
    let total_pool = offset2 + buf_bytes;

    let mut pool_data = vec![0_u8; total_pool];
    fill_shm_region(&mut pool_data, offset1, (4, 4, 24), [255, 0, 0, 255]);
    fill_shm_region(&mut pool_data, offset2, (4, 4, 24), [0, 255, 0, 255]);
    let mut shm_file: File = tempfile::tempfile().expect("shm tempfile");
    shm_file.write_all(&pool_data).expect("write shm pool");
    shm_file.flush().expect("flush shm pool");

    let qh = h.qh();
    let shm = h.client.shm.as_ref().expect("wl_shm");
    let pool = shm.create_pool(shm_file.as_fd(), total_pool as i32, &qh, ());
    let b1 = pool.create_buffer(
        offset1 as i32,
        w,
        height,
        stride,
        c_wl_shm::Format::Argb8888,
        &qh,
        (),
    );
    let b2 = pool.create_buffer(
        offset2 as i32,
        w,
        height,
        stride,
        c_wl_shm::Format::Argb8888,
        &qh,
        (),
    );
    (shm_file, pool, b1, b2)
}

fn verify_double_buffered_b1_replay(
    h: &mut ConnectedShmHarness,
    hosts: (&MemfdPanelHost, &mut StageBSceneHost),
    shm_file: &mut File,
    buffers: (&c_wl_buffer::WlBuffer, ClientBufferId, ClientBufferId),
) {
    let (panel_host, scene_host) = hosts;
    let (b1, b1_id, b2_id) = buffers;
    let (offset1, stride) = (32_usize, 24_usize);
    shm_file
        .seek(SeekFrom::Start(offset1 as u64))
        .expect("seek B1 (0,0)");
    shm_file
        .write_all(&[0, 0, 255, 255])
        .expect("write red (0,0)");
    shm_file
        .seek(SeekFrom::Start((offset1 + 3 * stride + 3 * 4) as u64))
        .expect("seek B1 (3,3)");
    shm_file
        .write_all(&[0, 0, 255, 255])
        .expect("write red (3,3)");
    shm_file.flush().expect("flush");

    h.surf.attach(Some(b1), 0, 0);
    h.surf.damage_buffer(3, 3, 1, 1);
    h.surf.commit();
    h.pump();
    let _ = scene_host.sync_surface_buffers(panel_host.context(), &mut h.state);

    let b1_tex = scene_host.shm_cache.get(b1_id).expect("B1 in shm_cache");
    let b1_gpu = readback_texture_rgba(panel_host.context(), b1_tex.texture(), 4, 4)
        .expect("readback B1 GPU texture");
    assert_eq!(
        pixel_at(&b1_gpu, 4, 0, 0),
        [0, 0, 255, 255],
        "Commit 2 damage must be replayed onto B1 on Commit 3"
    );
    assert_eq!(
        pixel_at(&b1_gpu, 4, 3, 3),
        [0, 0, 255, 255],
        "Commit 3 damage must upload onto B1"
    );
    assert_eq!(
        pixel_at(&b1_gpu, 4, 2, 2),
        [255, 0, 0, 255],
        "undamaged interior pixel stays blue"
    );

    scene_host.evict_client_buffers(&[b1_id]);
    assert_eq!(
        (
            scene_host.shm_commits.len(),
            scene_host.shm_cache.contains(b1_id),
            scene_host.shm_cache.contains(b2_id)
        ),
        (1, false, true)
    );
}

fn assert_attached_shm_first_pixel(h: &ConnectedShmHarness) {
    let server_surf = h.server_surface();
    let (validated, first_pixel) = with_renderer_surface_state(&server_surf, |rs| {
        let b = rs.buffer().expect("attached wl_buffer");
        with_wl_shm_buffer_bytes(b, |validated, pixels| {
            assert_eq!(pixels.len(), validated.byte_len);
            (validated, [pixels[0], pixels[1], pixels[2], pixels[3]])
        })
        .expect("with_wl_shm_buffer_bytes")
    })
    .expect("renderer surface state");
    assert_eq!(
        (
            validated.width,
            validated.height,
            validated.stride,
            first_pixel
        ),
        (4, 4, 24, [255, 0, 0, 255])
    );
}

#[test]
fn double_buffered_wl_shm_partial_damage_and_single_pixel_buffer_id_hygiene() {
    let mut h = ConnectedShmHarness::new("kylver-shm-test", true);
    let (panel_host, mut scene_host) = init_scene_and_panel_host();

    let spb_buf = h
        .client
        .spb_mgr
        .as_ref()
        .expect("spb")
        .create_u32_rgba_buffer(u32::MAX, 0, 0, u32::MAX, &h.qh(), ());
    h.surf.attach(Some(&spb_buf), 0, 0);
    h.surf.commit();
    h.pump();
    let synced_spb = scene_host.sync_surface_buffers(panel_host.context(), &mut h.state);
    assert_eq!(
        (
            synced_spb.surfaces.len(),
            h.state.tracked_client_buffer_count()
        ),
        (1, 0)
    );

    let (mut shm_file, _pool, b1, b2) = create_double_buffered_shm_pool(&h);
    h.surf.attach(Some(&b1), 0, 0);
    h.surf.damage_buffer(0, 0, 4, 4);
    h.surf.commit();
    h.pump();
    let synced1 = scene_host.sync_surface_buffers(panel_host.context(), &mut h.state);
    let b1_id = synced1
        .surfaces
        .values()
        .next()
        .and_then(|r| r.buffer_id)
        .expect("B1 buffer_id");
    assert_eq!(scene_host.shm_commits.len(), 1);
    assert_attached_shm_first_pixel(&h);

    h.surf.attach(Some(&b2), 0, 0);
    h.surf.damage_buffer(0, 0, 2, 2);
    h.surf.commit();
    h.pump();
    let synced2 = scene_host.sync_surface_buffers(panel_host.context(), &mut h.state);
    let b2_id = synced2
        .surfaces
        .values()
        .next()
        .and_then(|r| r.buffer_id)
        .expect("B2 buffer_id");
    assert_ne!(b1_id, b2_id);
    assert_eq!(scene_host.shm_commits.len(), 2);

    verify_double_buffered_b1_replay(
        &mut h,
        (&panel_host, &mut scene_host),
        &mut shm_file,
        (&b1, b1_id, b2_id),
    );
}

fn assert_non_shm_spb_rejected(h: &mut ConnectedShmHarness) {
    let qh = h.qh();
    let spb_buf = h
        .client
        .spb_mgr
        .as_ref()
        .expect("spb")
        .create_u32_rgba_buffer(0, u32::MAX, 0, u32::MAX, &qh, ());
    h.surf.attach(Some(&spb_buf), 0, 0);
    h.surf.commit();
    h.pump();
    let server_surf = h.server_surface();
    let non_shm_err = with_states(&server_surf, |states| {
        let mut attrs = states
            .cached_state
            .get::<smithay::wayland::compositor::SurfaceAttributes>();
        match attrs.current().buffer.as_ref() {
            Some(smithay::wayland::compositor::BufferAssignment::NewBuffer(wl_buf)) => {
                with_wl_shm_buffer_bytes(wl_buf, |_, _| ()).is_err()
            }
            _ => false,
        }
    });
    assert!(
        non_shm_err,
        "with_wl_shm_buffer_bytes must reject non-SHM buffers with Err"
    );
}

#[test]
fn direct_wl_shm_upload_fallback_release_order_and_non_shm_rejection() {
    let mut h = ConnectedShmHarness::new("kylver-shm-fallback-test", false);
    let (panel_host, mut scene_host) = init_scene_and_panel_host();

    let (w, height, stride, offset) = (3_i32, 2_i32, 20_i32, 16_usize);
    let total_pool = offset + (stride * height) as usize;
    let mut pool_data = vec![0_u8; total_pool];
    fill_shm_region(&mut pool_data, offset, (3, 2, 20), [0x12, 0x34, 0x56, 0xFF]);
    let mut shm_file: File = tempfile::tempfile().expect("shm tempfile");
    shm_file.write_all(&pool_data).expect("write shm pool");
    shm_file.flush().expect("flush shm pool");

    let qh = h.qh();
    let pool = h.client.shm.as_ref().expect("wl_shm").create_pool(
        shm_file.as_fd(),
        total_pool as i32,
        &qh,
        (),
    );
    let buf = pool.create_buffer(
        offset as i32,
        w,
        height,
        stride,
        c_wl_shm::Format::Xrgb8888,
        &qh,
        (),
    );

    h.surf.attach(Some(&buf), 0, 0);
    h.surf.damage_buffer(0, 0, w, height);
    h.surf.commit();
    h.pump();
    assert_eq!(h.client.releases, 0);

    let synced = scene_host.sync_surface_buffers(panel_host.context(), &mut h.state);
    h.pump();
    assert_eq!(h.client.releases, 1);

    let resolved = synced.surfaces.values().next().expect("synced surface");
    assert!((resolved.is_opaque, resolved.buffer_size) == (true, (3, 2)));
    let tex = scene_host
        .shm_cache
        .get(resolved.buffer_id.expect("SHM buffer_id"))
        .expect("uploaded SHM tex");
    let readback = readback_texture_rgba(panel_host.context(), tex.texture(), 3, 2)
        .expect("readback Xrgb8888 texture");
    assert_eq!(pixel_at(&readback, 3, 2, 1), [0x12, 0x34, 0x56, 0xFF]);
    assert_non_shm_spb_rejected(&mut h);
}
