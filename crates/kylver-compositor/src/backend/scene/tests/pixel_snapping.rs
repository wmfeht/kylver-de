// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use std::io::Write as _;
use std::os::fd::AsFd;

use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::protocol::wl_shm::Format as ShmFormat;

use super::*;

pub(super) fn make_shm_resolved_buffer(
    id: u64,
    buffer_size: (u32, u32),
    surface_size: (i32, i32),
) -> ResolvedSurfaceBuffer {
    ResolvedSurfaceBuffer {
        texture_key: SceneTextureKey::ShmBuffer(ClientBufferId(id)),
        buffer_id: Some(ClientBufferId(id)),
        buffer_size,
        surface_size,
        src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
        commit: None,
        is_dmabuf: false,
        dmabuf_format: None,
        buffer_transform: OutputTransform::Normal,
        is_opaque: true,
        single_pixel_u32: None,
        held_buffer: None,
    }
}

fn assert_phys_int(logical: f32, scale: f32, label: &str) {
    let phys = logical * scale;
    assert!(
        (phys - phys.round()).abs() <= 1e-4,
        "{label}: logical {logical} at scale {scale} landed on fractional physical {phys}"
    );
}

fn assert_rect_phys_int(rect: Rect, px_per_logical: (f32, f32), label: &str) {
    assert_phys_int(rect.x, px_per_logical.0, &format!("{label}.x"));
    assert_phys_int(rect.y, px_per_logical.1, &format!("{label}.y"));
    assert_phys_int(rect.width, px_per_logical.0, &format!("{label}.w"));
    assert_phys_int(rect.height, px_per_logical.1, &format!("{label}.h"));
}

fn assert_uv_approx(uv: Rect, expected: (f32, f32, f32, f32)) {
    assert!((uv.x - expected.0).abs() < 1e-5, "uv.x={}", uv.x);
    assert!((uv.y - expected.1).abs() < 1e-5, "uv.y={}", uv.y);
    assert!((uv.width - expected.2).abs() < 1e-5, "uv.w={}", uv.width);
    assert!((uv.height - expected.3).abs() < 1e-5, "uv.h={}", uv.height);
}

fn verify_fractional_scale_snapping(
    phys_size: (u32, u32),
    logical_size: [f32; 2],
    transform: OutputTransform,
    expected_scale: f32,
) {
    let insets = kylver_ssd::SsdInsets {
        left: 2.0,
        top: 32.0,
        right: 2.0,
        bottom: 2.0,
    };
    let px_per_logical = physical_pixels_per_logical(phys_size, logical_size, transform);
    assert!((px_per_logical.0 - expected_scale).abs() <= 1e-4);
    assert!((px_per_logical.1 - expected_scale).abs() <= 1e-4);

    let tiled_pose = WindowPose {
        rect: Rect::new(12.0, 295.0, 751.0, 341.0),
        ..WindowPose::default()
    };
    let (sp, sc) = snap_window_pose_and_content_rect(&tiled_pose, insets, px_per_logical);
    assert_rect_phys_int(sc, px_per_logical, "fractional content");
    assert!((insets.content_rect(sp.rect).x - sc.x).abs() <= 1e-4);
    assert!((insets.content_rect(sp.rect).y - sc.y).abs() <= 1e-4);

    let (surf_w, surf_h) = (747_i32, 307_i32);
    let buf_w = (surf_w as f32 * expected_scale).round() as u32;
    let buf_h = (surf_h as f32 * expected_scale).round() as u32;
    let resolved_root = make_shm_resolved_buffer(1, (buf_w, buf_h), (surf_w, surf_h));
    let layout = SurfaceQuadLayout {
        pose: &sp,
        content_rect: sc,
        clipped_content_rect: sc,
        content_radii_px: [8.0; 4],
        geo_offset: (0, 0).into(),
        anchor_offset: (0.0, 0.0),
        px_per_logical,
        snap_pixel_grid: true,
    };
    let root_quad = build_root_surface_quad(&layout, &resolved_root).expect("root quad");
    assert_phys_int(root_quad.pose.rect.x, px_per_logical.0, "root.x");
    assert_phys_int(root_quad.pose.rect.y, px_per_logical.1, "root.y");
    assert!((root_quad.pose.rect.width * px_per_logical.0 - buf_w as f32).abs() <= 1e-3);
    assert!((root_quad.pose.rect.height * px_per_logical.1 - buf_h as f32).abs() <= 1e-3);
    assert_eq!(
        (root_quad.corner_radii_px, root_quad.clip_rect),
        ([0.0; 4], Some(RoundedClipRect::new(sc, 8.0)))
    );

    verify_fractional_subsurface_snapping(&layout, expected_scale);
}

fn verify_fractional_subsurface_snapping(layout: &SurfaceQuadLayout<'_>, expected_scale: f32) {
    let (sub_w, sub_h) = (201_i32, 151_i32);
    let sub_buf_w = (sub_w as f32 * expected_scale).round() as u32;
    let sub_buf_h = (sub_h as f32 * expected_scale).round() as u32;
    let resolved_sub = make_shm_resolved_buffer(1, (sub_buf_w, sub_buf_h), (sub_w, sub_h));
    let sub_quad = build_subsurface_quad(layout, &resolved_sub, (13, 29).into()).expect("sub quad");
    assert_phys_int(sub_quad.pose.rect.x, layout.px_per_logical.0, "sub.x");
    assert_phys_int(sub_quad.pose.rect.y, layout.px_per_logical.1, "sub.y");
    assert!((sub_quad.pose.rect.width * layout.px_per_logical.0 - sub_buf_w as f32).abs() <= 1e-3);
    assert_eq!(
        (sub_quad.corner_radii_px, sub_quad.clip_rect),
        (
            [0.0; 4],
            Some(RoundedClipRect::new(layout.content_rect, 8.0))
        )
    );

    let fs_layout = SurfaceQuadLayout {
        content_radii_px: [0.0; 4],
        ..*layout
    };
    let fs_sub_quad =
        build_subsurface_quad(&fs_layout, &resolved_sub, (0, 0).into()).expect("fs sub quad");
    assert_eq!(
        (fs_sub_quad.corner_radii_px, fs_sub_quad.clip_rect),
        ([0.0; 4], None)
    );
}

fn verify_non_native_and_skip_snap_cases(floating_pose: &WindowPose) {
    let spb_resolved = ResolvedSurfaceBuffer {
        texture_key: SceneTextureKey::SinglePixel([255, 0, 0, 255]),
        buffer_id: None,
        ..make_shm_resolved_buffer(0, (1, 1), (200, 100))
    };
    assert_eq!(
        resolve_surface_logical_draw_size(&spb_resolved, (1.25, 1.25), true),
        (200.0, 100.0, false, false)
    );
    let scaled_video = make_shm_resolved_buffer(9, (1280, 720), (640, 360));
    assert_eq!(
        resolve_surface_logical_draw_size(&scaled_video, (1.0, 1.0), true),
        (640.0, 360.0, false, false)
    );

    let base = PixelSnapFlags {
        in_overview: false,
        outgoing: false,
        overview_active: false,
        is_workspace_sliding: false,
        window_geometry_animating: false,
    };
    let skip_flags = [
        PixelSnapFlags {
            window_geometry_animating: true,
            ..base
        },
        PixelSnapFlags {
            in_overview: true,
            ..base
        },
        PixelSnapFlags {
            outgoing: true,
            ..base
        },
        PixelSnapFlags {
            overview_active: true,
            ..base
        },
        PixelSnapFlags {
            is_workspace_sliding: true,
            ..base
        },
    ];
    for flags in skip_flags {
        assert!(!should_snap_window_to_pixel_grid(floating_pose, flags));
    }
    let scaled_pose = WindowPose {
        scale: 0.85,
        ..floating_pose.clone()
    };
    let rotated_pose = WindowPose {
        rotation: 0.12,
        ..floating_pose.clone()
    };
    assert!(!should_snap_window_to_pixel_grid(&scaled_pose, base));
    assert!(!should_snap_window_to_pixel_grid(&rotated_pose, base));
}

#[test]
fn pixel_grid_snapping_aligns_resting_windows_and_skips_animated_or_scaled_poses() {
    let floating_pose = WindowPose {
        rect: Rect::new(349.37, 170.61, 800.0, 600.0),
        ..WindowPose::default()
    };
    let insets = kylver_ssd::SsdInsets {
        left: 2.0,
        top: 32.0,
        right: 2.0,
        bottom: 2.0,
    };
    let rest_flags = PixelSnapFlags {
        in_overview: false,
        outgoing: false,
        overview_active: false,
        is_workspace_sliding: false,
        window_geometry_animating: false,
    };
    assert!(should_snap_window_to_pixel_grid(&floating_pose, rest_flags));

    let (snapped_pose, snapped_content) =
        snap_window_pose_and_content_rect(&floating_pose, insets, (1.0, 1.0));
    assert_rect_phys_int(snapped_content, (1.0, 1.0), "scale 1.0 content");
    assert_eq!(
        (
            insets.content_rect(snapped_pose.rect),
            snapped_pose.rect.x,
            snapped_pose.rect.y,
        ),
        (snapped_content, 349.0, 171.0)
    );

    let scale_cases = [
        (
            (1920_u32, 1080_u32),
            [1600.0_f32, 900.0_f32],
            OutputTransform::Normal,
            1.2_f32,
        ),
        ((1920, 1080), [1536.0, 864.0], OutputTransform::Normal, 1.25),
        ((1920, 1080), [1280.0, 720.0], OutputTransform::Normal, 1.5),
        ((3840, 2160), [1920.0, 1080.0], OutputTransform::Normal, 2.0),
        (
            (1080, 1920),
            [1536.0, 864.0],
            OutputTransform::Rotate90,
            1.25,
        ),
    ];
    for (phys_size, logical_size, transform, expected_scale) in scale_cases {
        verify_fractional_scale_snapping(phys_size, logical_size, transform, expected_scale);
    }

    verify_non_native_and_skip_snap_cases(&floating_pose);
}

fn create_stripe_shm_buffer(
    shm: &ClientWlShm,
    qh: &QueueHandle<BasicXdgShmClient>,
    buf_w: i32,
    buf_h: i32,
) -> (ClientWlShmPool, ClientWlBuffer) {
    let mut stripe_bytes = Vec::with_capacity((buf_w * buf_h * 4) as usize);
    for _y in 0..buf_h {
        for x in 0..buf_w {
            let v = if x % 2 == 0 { 255_u8 } else { 0_u8 };
            stripe_bytes.extend_from_slice(&[v, v, v, 255]);
        }
    }
    let memfd = memfd_create(c"kylver-stripe-shm", MemfdFlags::CLOEXEC).expect("memfd");
    let mut pool_file = std::fs::File::from(memfd);
    pool_file.write_all(&stripe_bytes).expect("write stripes");
    let pool = shm.create_pool(pool_file.as_fd(), stripe_bytes.len() as i32, qh, ());
    let buf = pool.create_buffer(0, buf_w, buf_h, buf_w * 4, ShmFormat::Argb8888, qh, ());
    (pool, buf)
}

fn render_and_assert_stripes(
    hosts: (&mut StageBSceneHost, &mut MemfdPanelHost, &mut KylverState),
    spec: OutputRenderTargetSpec,
    origin_x: u32,
    sample_y: u32,
) {
    let (scene_host, panel_host, state) = hosts;
    let (tex, view) = create_offscreen_target(
        panel_host.context(),
        160,
        100,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    scene_host
        .render_output_frame_into_view(
            state,
            panel_host,
            &view,
            Some(&tex),
            wgpu::TextureFormat::Rgba8Unorm,
            spec,
            StageBRenderOptions {
                include_cursor: false,
                ..StageBRenderOptions::display()
            },
        )
        .expect("render snapped stripe window");
    let rgba = readback_texture_rgba(panel_host.context(), &tex, 160, 100).expect("readback");
    for i in 12..50_u32 {
        let px = pixel_at(&rgba, 160, origin_x + i, sample_y);
        let expected = if i % 2 == 0 { 255_u8 } else { 0_u8 };
        assert_eq!(
            px[0], expected,
            "snapped window stripe col {i} must stay razor-sharp (expected {expected}, got {px:?})"
        );
    }
}

struct StripeViewportWindow {
    _pool: ClientWlShmPool,
    _buf: ClientWlBuffer,
    surf: WlSurface,
    _xdg: XdgSurface,
    _toplevel: XdgToplevel,
    viewport: WpViewport,
    win_id: WindowId,
}

fn spawn_stripe_viewport_window(
    server: (&mut Display<KylverState>, &mut KylverState),
    client: (
        &Connection,
        &mut EventQueue<BasicXdgShmClient>,
        &mut BasicXdgShmClient,
    ),
) -> StripeViewportWindow {
    let (display, state) = server;
    let (conn, eq, cstate) = client;
    let qh = eq.handle();
    let compositor = cstate.compositor.clone().expect("wl_compositor");
    let shm = cstate.shm.clone().expect("wl_shm");
    let wm_base = cstate.wm_base.clone().expect("xdg_wm_base");
    let viewporter = cstate.viewporter.clone().expect("wp_viewporter");

    let (pool, buf) = create_stripe_shm_buffer(&shm, &qh, 63, 40);
    let surf = compositor.create_surface(&qh, ());
    let xdg = wm_base.get_xdg_surface(&surf, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    let viewport = viewporter.get_viewport(&surf, &qh, ());
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    pump_wayland_client((display, state), (conn, eq, cstate), 4);
    let win_id = state.core.window_order()[0];
    set_window_csd_decoration_mode(state, win_id);
    StripeViewportWindow {
        _pool: pool,
        _buf: buf,
        surf,
        _xdg: xdg,
        _toplevel: toplevel,
        viewport,
        win_id,
    }
}

#[test]
fn stage_b_resting_window_snaps_fractional_origin_and_scale_for_crisp_1px_stripes() {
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
        "kylver-scene-pixel-snap-test".to_owned(),
        Size::new(160, 100),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (conn, mut eq, mut cstate) = connect_basic_xdg_client(&mut display, &mut state);
    let win =
        spawn_stripe_viewport_window((&mut display, &mut state), (&conn, &mut eq, &mut cstate));

    // Case A: Scale 1.0, resting floating window at fractional `(12.37, 10.61)` -> `(12, 11)`.
    state.dispatch(Action::SetFloatingRect {
        id: win.win_id,
        rect: Rect::new(12.37, 10.61, 63.0, 40.0),
    });
    settle_springs(&mut state, 120);
    assert!(!state.reconciler.is_window_geometry_animating(win.win_id));
    let spec_a = OutputRenderTargetSpec::unscaled(state.core.focused_output(), (160, 100));
    render_and_assert_stripes(
        (&mut scene_host, &mut panel_host, &mut state),
        spec_a,
        12,
        30,
    );

    // Case B: Fractional scale 1.25 with `wp_viewport` destination `(50, 32)` -> `(13, 13)`.
    win.viewport.set_destination(50, 32);
    win.surf.commit();
    pump_wayland_client((&mut display, &mut state), (&conn, &mut eq, &mut cstate), 4);
    set_window_csd_decoration_mode(&state, win.win_id);
    state.dispatch(Action::SetFloatingRect {
        id: win.win_id,
        rect: Rect::new(10.0, 10.0, 50.0, 32.0),
    });
    settle_springs(&mut state, 120);
    let spec_b = OutputRenderTargetSpec {
        output_id: state.core.focused_output(),
        logical_rect: Rect::new(0.0, 0.0, 128.0, 80.0),
        physical_size: (160, 100),
        scale: 1.25,
        transform: OutputTransform::Normal,
        mirror_source: None,
        color_matrix: None,
        target_encoding: kylver_gpu::OutputTargetEncoding::SdrSrgb,
        hdr_swap_rb: false,
    };
    render_and_assert_stripes(
        (&mut scene_host, &mut panel_host, &mut state),
        spec_b,
        13,
        32,
    );
}

fn verify_top_left_shrink_and_csd(
    tl_layout: &SurfaceQuadLayout<'_>,
    resolved_root: &ResolvedSurfaceBuffer,
    stale_committed: Size,
    tl_anchor: ContentResizeAnchor,
) {
    // 2. TOP_LEFT shrink: left/top cropped via UV shift, zero pad strips.
    let shrunk_content = Rect::new(416.0, 267.0, 918.0, 497.0);
    let shrink_off = compute_resize_anchor_offset(shrunk_content, stale_committed, tl_anchor);
    assert_eq!(shrink_off, (-150.0, -100.0));
    let shrunk_layout = SurfaceQuadLayout {
        content_rect: shrunk_content,
        clipped_content_rect: shrunk_content,
        anchor_offset: shrink_off,
        ..*tl_layout
    };
    let shrunk_root =
        build_root_surface_quad(&shrunk_layout, resolved_root).expect("TOP_LEFT shrunk root quad");
    assert_eq!(shrunk_root.pose.rect, shrunk_content);
    assert_uv_approx(
        shrunk_root.uv_rect,
        (150.0 / 1068.0, 100.0 / 597.0, 918.0 / 1068.0, 497.0 / 597.0),
    );
    assert_eq!(
        compute_logical_pad_strips(shrunk_content, stale_committed, tl_anchor),
        [None, None]
    );

    // 3. TOP_LEFT grow with CSD shadow (`geo_offset = (20, 20)` on 1108x637 buffer).
    let resolved_csd = make_shm_resolved_buffer(1, (1108, 637), (1108, 637));
    let csd_layout = SurfaceQuadLayout {
        content_radii_px: [0.0; 4],
        geo_offset: (20, 20).into(),
        ..*tl_layout
    };
    let csd_quad =
        build_root_surface_quad(&csd_layout, &resolved_csd).expect("TOP_LEFT CSD root quad");
    assert_eq!(csd_quad.pose.rect, Rect::new(266.0, 167.0, 1068.0, 597.0));
    assert_uv_approx(
        csd_quad.uv_rect,
        (20.0 / 1108.0, 20.0 / 637.0, 1068.0 / 1108.0, 597.0 / 637.0),
    );
}

fn verify_edge_and_matched_pad_strips(
    tl_layout: &SurfaceQuadLayout<'_>,
    content_rect: Rect,
    stale_committed: Size,
    tl_anchor: ContentResizeAnchor,
) {
    let top_anchor = ContentResizeAnchor::from_edges(kylver_core::ResizeEdges::TOP);
    let left_anchor = ContentResizeAnchor::from_edges(kylver_core::ResizeEdges::LEFT);
    let br_anchor = ContentResizeAnchor::from_edges(kylver_core::ResizeEdges::BOTTOM_RIGHT);
    assert_eq!(
        (
            compute_logical_pad_strips(
                Rect::new(266.0, 67.0, 1068.0, 697.0),
                stale_committed,
                top_anchor
            ),
            compute_logical_pad_strips(
                Rect::new(116.0, 167.0, 1218.0, 597.0),
                stale_committed,
                left_anchor
            ),
            compute_logical_pad_strips(content_rect, stale_committed, br_anchor),
        ),
        (
            [None, Some(Rect::new(266.0, 67.0, 1068.0, 100.0))],
            [Some(Rect::new(116.0, 167.0, 150.0, 597.0)), None],
            [
                Some(Rect::new(1184.0, 67.0, 150.0, 697.0)),
                Some(Rect::new(116.0, 664.0, 1068.0, 100.0))
            ],
        )
    );

    let matched_committed = Size::new(1218, 697);
    let resolved_matched = make_shm_resolved_buffer(1, (1218, 697), (1218, 697));
    let matched_off = compute_resize_anchor_offset(content_rect, matched_committed, tl_anchor);
    let matched_layout = SurfaceQuadLayout {
        anchor_offset: matched_off,
        ..*tl_layout
    };
    let matched_quad =
        build_root_surface_quad(&matched_layout, &resolved_matched).expect("matched root quad");
    assert_eq!(
        (
            matched_off,
            matched_quad.pose.rect,
            compute_logical_pad_strips(content_rect, matched_committed, tl_anchor)
        ),
        ((0.0, 0.0), content_rect, [None, None])
    );
}

#[test]
fn top_left_resize_anchor_pins_root_subsurface_and_pad_strips_for_grow_shrink_and_csd() {
    let base_pose = WindowPose {
        rect: Rect::new(114.0, 35.0, 1222.0, 731.0),
        z_index: 10,
        decorations: kylver_core::DecorationStyle::FloatingTitlebar,
        ..WindowPose::default()
    };
    let content_rect = Rect::new(116.0, 67.0, 1218.0, 697.0);
    let stale_committed = Size::new(1068, 597);
    let resolved_root = make_shm_resolved_buffer(1, (1068, 597), (1068, 597));
    let resolved_sub = make_shm_resolved_buffer(2, (200, 100), (200, 100));

    let tl_anchor = ContentResizeAnchor::from_edges(kylver_core::ResizeEdges::TOP_LEFT);
    let tl_off = compute_resize_anchor_offset(content_rect, stale_committed, tl_anchor);
    assert_eq!(tl_off, (150.0, 100.0));
    let tl_layout = SurfaceQuadLayout {
        pose: &base_pose,
        content_rect,
        clipped_content_rect: content_rect,
        content_radii_px: [8.0; 4],
        geo_offset: (0, 0).into(),
        anchor_offset: tl_off,
        px_per_logical: (1.0, 1.0),
        snap_pixel_grid: false,
    };
    let root_quad = build_root_surface_quad(&tl_layout, &resolved_root).expect("TOP_LEFT root");
    let sub_quad =
        build_subsurface_quad(&tl_layout, &resolved_sub, (20, 30).into()).expect("TOP_LEFT sub");
    let expected_clip = Some(RoundedClipRect::new(content_rect, 8.0));
    assert_eq!(
        (root_quad.pose.rect, root_quad.uv_rect, root_quad.clip_rect),
        (
            Rect::new(266.0, 167.0, 1068.0, 597.0),
            Rect::new(0.0, 0.0, 1.0, 1.0),
            expected_clip
        )
    );
    assert_eq!(
        (sub_quad.pose.rect, sub_quad.clip_rect),
        (Rect::new(286.0, 197.0, 200.0, 100.0), expected_clip)
    );
    assert_eq!(
        compute_logical_pad_strips(content_rect, stale_committed, tl_anchor),
        [
            Some(Rect::new(116.0, 67.0, 150.0, 697.0)),
            Some(Rect::new(266.0, 67.0, 1068.0, 100.0))
        ]
    );

    verify_top_left_shrink_and_csd(&tl_layout, &resolved_root, stale_committed, tl_anchor);
    verify_edge_and_matched_pad_strips(&tl_layout, content_rect, stale_committed, tl_anchor);
}

#[test]
fn negative_subsurface_geo_offset_aligns_subsurface_and_root_without_overlap() {
    let pose = WindowPose {
        rect: Rect::new(100.0, 100.0, 300.0, 230.0),
        z_index: 1,
        decorations: kylver_core::DecorationStyle::None,
        ..WindowPose::default()
    };
    let root_buf = make_shm_resolved_buffer(10, (300, 200), (300, 200));
    let top_sub_buf = make_shm_resolved_buffer(11, (300, 30), (300, 30));
    let neg_layout = SurfaceQuadLayout {
        pose: &pose,
        content_rect: pose.rect,
        clipped_content_rect: pose.rect,
        content_radii_px: [0.0; 4],
        geo_offset: (0, -30).into(),
        anchor_offset: (0.0, 0.0),
        px_per_logical: (1.0, 1.0),
        snap_pixel_grid: false,
    };
    let sub_quad =
        build_subsurface_quad(&neg_layout, &top_sub_buf, (0, -30).into()).expect("subsurface quad");
    let root_quad = build_root_surface_quad(&neg_layout, &root_buf).expect("root quad");
    assert_eq!(sub_quad.pose.rect, Rect::new(100.0, 100.0, 300.0, 30.0));
    assert_eq!(root_quad.pose.rect, Rect::new(100.0, 130.0, 300.0, 200.0));
}
