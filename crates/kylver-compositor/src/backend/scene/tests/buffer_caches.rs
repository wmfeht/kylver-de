// SPDX-License-Identifier: MIT

use kylver_gpu::ShmPixelFormat;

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
