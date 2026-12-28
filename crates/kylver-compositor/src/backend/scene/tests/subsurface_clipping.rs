// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use std::io::Write as _;
use std::os::fd::AsFd;

use rustix::fs::{MemfdFlags, memfd_create};
use smithay::desktop::{WindowSurfaceType, utils::under_from_surface_tree};
use wayland_client::protocol::wl_shm::Format as ShmFormat;

use super::*;

struct AttachedSubsurface {
    wl: WlSurface,
    _sub: WlSubsurface,
}

fn attach_desync_subsurface(
    client: (
        &WlCompositor,
        &WlSubcompositor,
        &QueueHandle<BasicXdgShmClient>,
    ),
    parent_and_sibling: (&WlSurface, &WlSurface, bool),
    pos: (i32, i32),
    buf: &ClientWlBuffer,
) -> AttachedSubsurface {
    let (compositor, subcompositor, qh) = client;
    let (parent, sibling, above) = parent_and_sibling;
    let wl = compositor.create_surface(qh, ());
    let sub = subcompositor.get_subsurface(&wl, parent, qh, ());
    sub.set_desync();
    if above {
        sub.place_above(sibling);
    } else {
        sub.place_below(sibling);
    }
    sub.set_position(pos.0, pos.1);
    wl.attach(Some(buf), 0, 0);
    wl.commit();
    AttachedSubsurface { wl, _sub: sub }
}

fn make_solid_shm_buffer(
    shm: &ClientWlShm,
    qh: &QueueHandle<BasicXdgShmClient>,
    size: (i32, i32),
    bgra: [u8; 4],
) -> (ClientWlShmPool, ClientWlBuffer) {
    let (w, h) = size;
    let mut bytes = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..(w * h) {
        bytes.extend_from_slice(&bgra);
    }
    let memfd = memfd_create(c"kylver-solid-sub", MemfdFlags::CLOEXEC).expect("memfd");
    let mut file = std::fs::File::from(memfd);
    file.write_all(&bytes).expect("write solid shm");
    let pool = shm.create_pool(file.as_fd(), bytes.len() as i32, qh, ());
    let buf = pool.create_buffer(0, w, h, w * 4, ShmFormat::Argb8888, qh, ());
    (pool, buf)
}

fn assert_subsurface_tree_order_and_hits(
    server_root: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) {
    let collected = collect_surface_tree_back_to_front(server_root, (100, 50));
    assert_eq!(
        collected.len(),
        4,
        "expected below + root + bubble + grandchild"
    );
    assert_eq!(
        (
            collected[0].1,
            collected[1].0.clone(),
            collected[1].1,
            collected[2].1,
            collected[3].1,
        ),
        (
            Point::from((110, 70)),
            server_root.clone(),
            Point::from((100, 50)),
            Point::from((340, 110)),
            Point::from((355, 135)),
        )
    );

    let hit_grand = under_from_surface_tree(
        server_root,
        (260.0, 90.0).into(),
        (0, 0),
        WindowSurfaceType::ALL,
    )
    .expect("hit grandchild inside bubble");
    let hit_bubble = under_from_surface_tree(
        server_root,
        (245.0, 65.0).into(),
        (0, 0),
        WindowSurfaceType::ALL,
    )
    .expect("hit bubble outside grandchild");
    assert_eq!(
        (hit_grand, hit_bubble),
        (
            (collected[3].0.clone(), Point::from((255, 85))),
            (collected[2].0.clone(), Point::from((240, 60))),
        )
    );
}

#[test]
fn collect_surface_tree_back_to_front_preserves_subsurface_offsets_and_painter_order() {
    let mut display: Display<KylverState> = Display::new().expect("create Display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-scene-subsurface-order-test".to_owned(),
        Size::new(1280, 720),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (conn, mut eq, mut cstate) = connect_basic_xdg_client(&mut display, &mut state);
    let qh = eq.handle();
    let compositor = cstate.compositor.clone().expect("wl_compositor");
    let subcompositor = cstate.subcompositor.clone().expect("wl_subcompositor");
    let shm = cstate.shm.clone().expect("wl_shm");
    let wm_base = cstate.wm_base.clone().expect("xdg_wm_base");

    let pool_bytes = 600_i32 * 400 * 4;
    let memfd = memfd_create(c"kylver-subsurface-test", MemfdFlags::CLOEXEC).expect("memfd_create");
    let pool_file = std::fs::File::from(memfd);
    pool_file.set_len(pool_bytes as u64).expect("set_len");
    let pool = shm.create_pool(pool_file.as_fd(), pool_bytes, &qh, ());
    let make_buf =
        |w: i32, h: i32| pool.create_buffer(0, w, h, w * 4, ShmFormat::Argb8888, &qh, ());

    let root_wl = compositor.create_surface(&qh, ());
    let xdg = wm_base.get_xdg_surface(&root_wl, &qh, ());
    let _toplevel = xdg.get_toplevel(&qh, ());
    let root_buf = make_buf(600, 400);
    root_wl.attach(Some(&root_buf), 0, 0);
    root_wl.commit();
    pump_wayland_client((&mut display, &mut state), (&conn, &mut eq, &mut cstate), 4);

    let below_buf = make_buf(100, 80);
    let _below = attach_desync_subsurface(
        (&compositor, &subcompositor, &qh),
        (&root_wl, &root_wl, false),
        (10, 20),
        &below_buf,
    );
    let bubble_buf = make_buf(200, 120);
    let bubble = attach_desync_subsurface(
        (&compositor, &subcompositor, &qh),
        (&root_wl, &root_wl, true),
        (240, 60),
        &bubble_buf,
    );
    let grand_buf = make_buf(80, 40);
    let _grand = attach_desync_subsurface(
        (&compositor, &subcompositor, &qh),
        (&bubble.wl, &bubble.wl, true),
        (15, 25),
        &grand_buf,
    );
    root_wl.commit();
    pump_wayland_client((&mut display, &mut state), (&conn, &mut eq, &mut cstate), 4);

    let server_root = state
        .windows
        .values()
        .next()
        .and_then(ManagedWindow::wl_surface)
        .expect("mapped toplevel surface");
    assert_subsurface_tree_order_and_hits(&server_root);
}

fn render_clipped_subsurface_frame(
    hosts: (&mut StageBSceneHost, &mut MemfdPanelHost, &mut KylverState),
    target: (&wgpu::Texture, &wgpu::TextureView),
    spec: OutputRenderTargetSpec,
) -> Vec<u8> {
    let (scene_host, panel_host, state) = hosts;
    let (tex, view) = target;
    scene_host
        .render_output_frame_into_view(
            state,
            panel_host,
            view,
            Some(tex),
            wgpu::TextureFormat::Rgba8Unorm,
            spec,
            StageBRenderOptions {
                include_cursor: false,
                ..StageBRenderOptions::display()
            },
        )
        .expect("render rounded window with subsurfaces");
    readback_texture_rgba(panel_host.context(), tex, 160, 120)
        .expect("readback rounded subsurface frame")
}

fn assert_rounded_subsurface_pixels(rgba: &[u8]) {
    // 1. All 4 outer corners of the 120x80 window at (20, 20) show blue backdrop.
    for &(cx, cy) in &[(20_u32, 20_u32), (139, 20), (20, 99), (139, 99)] {
        let px = pixel_at(rgba, 160, cx, cy);
        assert!(
            px[2] > 170 && px[0] < 40,
            "outer corner ({cx}, {cy}) must be clipped to blue backdrop, got {px:?}"
        );
    }
    // 2. Interior of the red corner-reaching subsurface is bright red.
    let red_inside = pixel_at(rgba, 160, 32, 32);
    assert!(
        red_inside[0] > 220 && red_inside[2] < 30,
        "interior of corner-reaching subsurface must remain bright red, got {red_inside:?}"
    );
    // 3. All 4 exact corner pixels of the interior green subsurface remain sharp green.
    for &(gx, gy) in &[(60_u32, 45_u32), (99, 45), (60, 74), (99, 74)] {
        let px = pixel_at(rgba, 160, gx, gy);
        assert!(
            px[1] > 210 && px[0] < 30,
            "interior subsurface corner ({gx}, {gy}) must stay sharp green, got {px:?}"
        );
    }
}

struct ClippedSubsurfaceWindow {
    _root_pool: ClientWlShmPool,
    _red_pool: ClientWlShmPool,
    _green_pool: ClientWlShmPool,
    _root_wl: WlSurface,
    _xdg: XdgSurface,
    _toplevel: XdgToplevel,
    _corner: AttachedSubsurface,
    _inner: AttachedSubsurface,
    win_id: kylver_core::WindowId,
}

fn spawn_clipped_subsurface_window(
    server: (&mut Display<KylverState>, &mut KylverState),
    client: (
        &Connection,
        &mut EventQueue<BasicXdgShmClient>,
        &mut BasicXdgShmClient,
    ),
) -> ClippedSubsurfaceWindow {
    let (display, state) = server;
    let (conn, eq, cstate) = client;
    let qh = eq.handle();
    let compositor = cstate.compositor.clone().expect("wl_compositor");
    let subcompositor = cstate.subcompositor.clone().expect("wl_subcompositor");
    let shm = cstate.shm.clone().expect("wl_shm");
    let wm_base = cstate.wm_base.clone().expect("xdg_wm_base");

    let (_root_pool, root_buf) = make_solid_shm_buffer(&shm, &qh, (120, 80), [0, 0, 0, 255]);
    let (_red_pool, red_buf) = make_solid_shm_buffer(&shm, &qh, (120, 80), [0, 0, 250, 255]);
    let (_green_pool, green_buf) = make_solid_shm_buffer(&shm, &qh, (40, 30), [0, 240, 0, 255]);

    let root_wl = compositor.create_surface(&qh, ());
    let xdg = wm_base.get_xdg_surface(&root_wl, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    root_wl.attach(Some(&root_buf), 0, 0);
    root_wl.commit();
    pump_wayland_client((display, state), (conn, eq, cstate), 4);

    let corner = attach_desync_subsurface(
        (&compositor, &subcompositor, &qh),
        (&root_wl, &root_wl, true),
        (0, 0),
        &red_buf,
    );
    let inner = attach_desync_subsurface(
        (&compositor, &subcompositor, &qh),
        (&root_wl, &corner.wl, true),
        (40, 25),
        &green_buf,
    );
    pump_wayland_client((display, state), (conn, eq, cstate), 4);

    let win_id = state.core.window_order()[0];
    set_window_csd_decoration_mode(state, win_id);
    ClippedSubsurfaceWindow {
        _root_pool,
        _red_pool,
        _green_pool,
        _root_wl: root_wl,
        _xdg: xdg,
        _toplevel: toplevel,
        _corner: corner,
        _inner: inner,
        win_id,
    }
}

#[test]
fn stage_b_subsurfaces_clip_to_window_rounded_corners_without_rounding_interior_edges() {
    let _gpu = scene_gpu_guard();
    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    scene_host.set_ssd_negotiation(SsdNegotiationPolicy::new(
        kylver_ssd::SsdNegotiationMode::AllowCsd,
    ));

    let mut display: Display<KylverState> = Display::new().expect("create Display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-scene-subsurface-corner-clip".to_owned(),
        Size::new(160, 120),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    let mut tokens = state.theme_store.snapshot().tokens.clone();
    tokens.roundness = 1.0;
    tokens.surface.base = Rgba::from_rgb8(10, 20, 200);
    let _ = state.theme_store.replace(tokens);

    let (conn, mut eq, mut cstate) = connect_basic_xdg_client(&mut display, &mut state);
    let window =
        spawn_clipped_subsurface_window((&mut display, &mut state), (&conn, &mut eq, &mut cstate));
    state.dispatch(Action::SetFloatingRect {
        id: window.win_id,
        rect: Rect::new(20.0, 20.0, 120.0, 80.0),
    });
    settle_springs(&mut state, 120);

    let (tex, view) = create_offscreen_target(
        panel_host.context(),
        160,
        120,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let spec = OutputRenderTargetSpec::unscaled(state.core.focused_output(), (160, 120));
    let rgba = render_clipped_subsurface_frame(
        (&mut scene_host, &mut panel_host, &mut state),
        (&tex, &view),
        spec,
    );
    assert_rounded_subsurface_pixels(&rgba);

    // 4. Fullscreen window (`content_radius_px = 0.0`): corner-reaching red fills `(0, 0)`.
    state.dispatch(Action::SetFullscreen {
        id: window.win_id,
        fullscreen: true,
    });
    settle_springs(&mut state, 120);
    let fs_rgba = render_clipped_subsurface_frame(
        (&mut scene_host, &mut panel_host, &mut state),
        (&tex, &view),
        spec,
    );
    let fs_corner = pixel_at(&fs_rgba, 160, 0, 0);
    assert!(
        fs_corner[0] > 220 && fs_corner[2] < 30,
        "fullscreen subsurface corner (0, 0) must stay sharp red with radius 0, got {fs_corner:?}"
    );
}
