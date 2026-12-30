// SPDX-License-Identifier: MIT

use kylver_gpu::ShmPixelFormat;
use kylver_gpu::wgpu;

use super::*;

fn init_headless_panel_and_scene() -> (MemfdPanelHost, StageBSceneHost) {
    let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
    let panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    (panel_host, scene_host)
}

#[test]
fn stage_b_evict_client_buffers_cleans_caches_and_scanout_reports_no_candidate_when_empty() {
    let _gpu = scene_gpu_guard();
    let (mut panel_host, mut scene_host) = init_headless_panel_and_scene();

    let id = ClientBufferId(77);
    let pixels = vec![255_u8; 4 * 4 * 4];
    let _ = scene_host
        .shm_cache
        .upload_full(
            panel_host.context(),
            id,
            4,
            4,
            16,
            ShmPixelFormat::Abgr8888,
            &pixels,
        )
        .expect("upload test shm");
    assert!(scene_host.shm_cache.contains(id));

    scene_host.evict_client_buffers(&[id]);
    assert!(!scene_host.shm_cache.contains(id));

    let display: Display<KylverState> = Display::new().expect("display");
    let state = KylverState::new(
        display.handle(),
        "kylver-scanout-empty-test".to_owned(),
        Size::new(640, 480),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    let caps = OutputScanoutCaps {
        output_size: Size::new(640, 480),
        scale: 1.0,
        transform: OutputTransform::Normal,
        primary_plane_formats: Vec::new(),
        supports_explicit_sync: false,
        has_hardware_cursor: true,
        has_ctm_color_override: false,
        supports_async_flip: false,
        tearing_policy: kylver_gpu::TearingPolicy::Off,
        hdr_enabled: false,
        output_transfer: kylver_gpu::ScanoutTransfer::Sdr,
        output_primaries: kylver_gpu::ScanoutPrimaries::Rec709,
        has_output_hdr_shader_override: false,
        disallow_overlays_for_capture_tap: false,
    };
    assert_eq!(
        scene_host.evaluate_output_scanout(&state, &caps),
        DirectScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::NoCandidate,
        }
    );

    let _ = panel_host.register_panel(PanelId(1), "test-bar", 640, 30);
    scene_host
        .reset_for_gpu_lost(&mut panel_host)
        .expect("GPU reset recovery must succeed cleanly");
    assert_eq!(scene_host.scanout_stats.total_frames, 0);
}

#[test]
fn stage_b_single_pixel_eviction_bounds_scene_compositor_bind_groups() {
    let _gpu = scene_gpu_guard();
    let (panel_host, mut host) = init_headless_panel_and_scene();
    let ctx = panel_host.context();
    host.single_pixel_cache = SinglePixelTextureCache::with_capacity(8);
    let (_tex, view) = create_offscreen_target(ctx, 16, 16, wgpu::TextureUsages::RENDER_ATTACHMENT);

    for idx in 0_u8..32 {
        let rgba = [idx, idx.wrapping_mul(3), idx.wrapping_mul(7), 255];
        let (_, evicted) = host
            .single_pixel_cache
            .get_or_create_with_evicted(ctx, rgba)
            .expect("create single-pixel texture");
        if let Some(evicted_rgba) = evicted {
            let _ = host
                .compositor
                .evict_texture(SceneTextureKey::SinglePixel(evicted_rgba));
        }
        let items = [SceneItem::TexturedQuad {
            texture: SceneTextureKey::SinglePixel(rgba),
            quad: SceneQuad::new(WindowPose {
                rect: Rect::new(0.0, 0.0, 16.0, 16.0),
                ..WindowPose::default()
            }),
        }];
        let frame = SceneFrame::new(16, 16, [0.0, 0.0, 0.0, 1.0], &items);
        let mut resources = SceneResources {
            single_pixel: Some(&host.single_pixel_cache),
            ..SceneResources::default()
        };
        let mut enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-spb-bound-enc"),
            });
        host.compositor
            .encode_scene_pass(
                ctx,
                &mut enc,
                &view,
                wgpu::TextureFormat::Rgba8Unorm,
                &frame,
                &mut resources,
            )
            .expect("encode single-pixel pass");
        let _ = ctx.queue().submit([enc.finish()]);
        let _ = ctx.device().poll(wgpu::PollType::Poll);

        assert!(host.single_pixel_cache.len() <= 8);
        assert!(
            host.compositor.stats().cached_bind_groups <= 8,
            "evicting displaced single-pixel colors must cap cached_bind_groups (got {})",
            host.compositor.stats().cached_bind_groups
        );
    }
}

#[test]
fn hidden_panel_swaps_pending_ring_without_allocating_or_rendering() {
    let _gpu = scene_gpu_guard();
    let (mut panel_host, _scene_host) = init_headless_panel_and_scene();
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-hidden-ring-swap-test".to_owned(),
        Size::new(640, 480),
        true,
        None,
        None,
        None,
    )
    .expect("init state");

    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");
    let conn = Connection::from_socket(client_sock).expect("connect shell");
    let mut queue = conn.new_event_queue::<MockShellClient>();
    let qh = queue.handle();
    let mut client = MockShellClient::default();
    let _registry = conn.display().get_registry(&qh, ());
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );

    let comp = client.compositor.as_ref().expect("wl_compositor");
    let mgr = client.manager.as_ref().expect("kylver_shell_manager_v1");

    // Panel A: registered and rendered once while visible.
    let surf_a = comp.create_surface(&qh, ());
    let panel_a = mgr.create_panel(
        &surf_a,
        None,
        PanelRole::Panel,
        PanelLayer::Overlay,
        "popup:registered".to_owned(),
        &qh,
        (),
    );
    let large_layout = RingLayout::new(1024, 2048, 256).expect("large layout");
    let large_writer = ShmRingWriter::create("hidden-swap-large", large_layout).expect("large");
    let mut rt = Runtime::new(
        TestPanelModel {
            bg: Color::srgba_u8(10, 20, 30, 255),
            label: "hi",
        },
        test_panel_view,
        (160.0, 48.0),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    let _ = rt.frame(0.0);
    let inst_bytes: &[u8] = bytemuck::cast_slice(rt.instances.as_slice());
    let count = large_writer
        .write_slot_instances(0, inst_bytes)
        .expect("write instances");
    let atlas_h = u32::try_from(rt.text.atlas.data.len() / 2048).expect("atlas h");
    large_writer
        .write_slot_atlas_rows(0, 0, atlas_h, &rt.text.atlas.data)
        .expect("write atlas");
    panel_a.attach_ring(
        large_writer.as_fd(),
        u32::try_from(large_writer.byte_size()).expect("size"),
    );
    panel_a.commit_frame(0, 1, count, 0, atlas_h, 2048, atlas_h, 0, 255, 0);

    // Panel B: never registered, hidden, with a pending ring.
    let surf_b = comp.create_surface(&qh, ());
    let panel_b = mgr.create_panel(
        &surf_b,
        None,
        PanelRole::Panel,
        PanelLayer::Overlay,
        "popup:unregistered".to_owned(),
        &qh,
        (),
    );
    let compact_layout = RingLayout::new(256, 2048, 128).expect("compact layout");
    let compact_b = ShmRingWriter::create("hidden-swap-b", compact_layout).expect("compact b");
    panel_b.attach_ring(
        compact_b.as_fd(),
        u32::try_from(compact_b.byte_size()).expect("size"),
    );
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );

    let id_a = state
        .shell
        .panels_mut()
        .find(|p| p.panel_key == "popup:registered")
        .expect("panel a")
        .id;
    let id_b = state
        .shell
        .panels_mut()
        .find(|p| p.panel_key == "popup:unregistered")
        .expect("panel b")
        .id;
    state.shell.panel_mut(id_a).expect("panel a").visible = true;
    state.shell.panel_mut(id_b).expect("panel b").visible = false;

    let mut deferred = Vec::new();
    let mut enc =
        panel_host
            .context()
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("hidden-ring-swap-enc-1"),
            });
    let dirty =
        panels::sync_shell_panel_records(&mut state, &mut panel_host, &mut enc, &mut deferred)
            .expect("initial sync");
    let _ = panel_host.context().queue().submit([enc.finish()]);
    let _ = panel_host.context().device().poll(wgpu::PollType::Poll);
    assert_eq!(dirty, 1);
    assert_eq!(
        panel_host
            .panel(id_a)
            .expect("panel a host")
            .last_frame_seq(),
        Some(1)
    );
    assert_eq!(
        panel_host.panel(id_a).expect("panel a host").render_count(),
        1
    );
    assert!(
        panel_host.panel(id_b).is_none(),
        "unregistered hidden panel must not allocate a GPU target"
    );

    // Hide panel A and attach a compact replacement ring with no pending commit.
    state.shell.panel_mut(id_a).expect("panel a").visible = false;
    let compact_a = ShmRingWriter::create("hidden-swap-a", compact_layout).expect("compact a");
    panel_a.attach_ring(
        compact_a.as_fd(),
        u32::try_from(compact_a.byte_size()).expect("size"),
    );
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    assert!(
        state
            .shell
            .panel_mut(id_a)
            .expect("panel a")
            .pending_ring
            .is_some()
    );

    let mut enc2 =
        panel_host
            .context()
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("hidden-ring-swap-enc-2"),
            });
    let dirty2 =
        panels::sync_shell_panel_records(&mut state, &mut panel_host, &mut enc2, &mut deferred)
            .expect("hidden ring swap sync");
    assert_eq!(dirty2, 0, "swapping ring while hidden must not render");
    assert!(
        state
            .shell
            .panel_mut(id_a)
            .expect("panel a")
            .pending_ring
            .is_none(),
        "pending compact ring must be consumed while hidden"
    );
    let host_a = panel_host.panel(id_a).expect("panel a still registered");
    assert!(host_a.has_ring());
    assert_eq!(host_a.last_frame_seq(), None);
    assert!(host_a.atlas().atlas().data.is_empty());
    assert_eq!(host_a.render_count(), 1);

    assert!(
        panel_host.panel(id_b).is_none(),
        "unregistered hidden panel must remain unregistered"
    );
    assert!(
        state
            .shell
            .panel_mut(id_b)
            .expect("panel b")
            .pending_ring
            .is_some(),
        "unregistered hidden panel keeps its pending ring until shown"
    );
}
