// SPDX-License-Identifier: MIT

use crate::ctm::ColorTransformMatrix;
use kylver_gpu::wgpu;

use super::*;

fn assert_approx(actual: f32, expected: f32, tol: f32, label: &str) {
    assert!(
        (actual - expected).abs() < tol,
        "{label}: expected {expected} (±{tol}), got {actual}"
    );
}

fn assert_rect_approx(actual: Rect, expected: Rect, tol: f32, label: &str) {
    assert_approx(actual.x, expected.x, tol, &format!("{label}.x"));
    assert_approx(actual.y, expected.y, tol, &format!("{label}.y"));
    assert_approx(actual.width, expected.width, tol, &format!("{label}.w"));
    assert_approx(actual.height, expected.height, tol, &format!("{label}.h"));
}

fn make_native_buffer(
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

fn assert_mirror_case(src: [f32; 2], dst: [f32; 2], expected_scale: f32, expected_dst: Rect) {
    let vp = compute_mirror_letterbox_viewport(src, dst);
    assert_approx(vp.scale, expected_scale, 1e-4, "mirror scale");
    assert_approx(vp.offset_x, expected_dst.x, 1e-3, "mirror offset_x");
    assert_approx(vp.offset_y, expected_dst.y, 1e-3, "mirror offset_y");
    assert_rect_approx(vp.dst_rect, expected_dst, 1e-3, "mirror dst_rect");
}

#[test]
fn unscale_clip_for_pose_aligns_scaled_content_with_screen_viewport_clip() {
    let pose = WindowPose {
        rect: Rect::new(100.0, -40.0, 600.0, 400.0),
        scale: 0.5,
        anchor: Anchor { x: 0.5, y: 0.5 },
        ..WindowPose::default()
    };
    let sliding_pose = WindowPose {
        rect: Rect::new(100.0, -140.0, 600.0, 400.0),
        ..pose
    };
    let screen_clip = Rect::new(0.0, 36.0, 1280.0, 684.0);
    let pose_clip = unscale_clip_for_pose(screen_clip, &sliding_pose);
    let (clipped, _) =
        clip_rect_with_uv(sliding_pose.rect, Rect::new(0.0, 0.0, 1.0, 1.0), pose_clip)
            .expect("clipped rect");

    let pivot_y = sliding_pose.rect.y + sliding_pose.rect.height * sliding_pose.anchor.y;
    let screen_top = pivot_y + (clipped.y - pivot_y) * sliding_pose.scale;
    let screen_bottom = pivot_y + (clipped.y + clipped.height - pivot_y) * sliding_pose.scale;
    assert_approx(screen_top, 36.0, 1e-3, "scaled clipped top edge");
    assert_approx(screen_bottom, 160.0, 1e-3, "scaled clipped bottom edge");
}

#[test]
fn unscale_clip_for_pose_handles_non_uniform_scale_and_passes_through_3d_tilt() {
    let non_uniform = WindowPose {
        rect: Rect::new(100.0, 100.0, 400.0, 200.0),
        scale: 1.0,
        scale_x: 0.5,
        scale_y: 2.0,
        anchor: Anchor { x: 0.5, y: 0.5 },
        ..WindowPose::default()
    };
    let screen_clip = Rect::new(250.0, 100.0, 150.0, 200.0);
    let local_clip = unscale_clip_for_pose(screen_clip, &non_uniform);
    // Pivot is (300, 200); x0: 300 + (250-300)/0.5 = 200, x1: 300 + (400-300)/0.5 = 500
    // y0: 200 + (100-200)/2 = 150, y1: 200 + (300-200)/2 = 250
    assert_rect_approx(
        local_clip,
        Rect::new(200.0, 150.0, 300.0, 100.0),
        1e-3,
        "non-uniform unscaled clip",
    );

    let tilted = WindowPose {
        rotate_y: 0.35,
        perspective: 600.0,
        ..non_uniform
    };
    assert_eq!(unscale_clip_for_pose(screen_clip, &tilted), screen_clip);
}

#[test]
fn mirror_letterbox_viewport_preserves_aspect_ratio_across_letterbox_pillarbox_and_equal() {
    // 1. Identical aspect ratio (16:9 -> 16:9 scaled up): zero bars.
    assert_mirror_case(
        [1920.0, 1080.0],
        [2560.0, 1440.0],
        2560.0 / 1920.0,
        Rect::new(0.0, 0.0, 2560.0, 1440.0),
    );
    // 2. Ultrawide source (2560x1080) onto 16:9 target (1920x1080): top/bottom letterboxing.
    assert_mirror_case(
        [2560.0, 1080.0],
        [1920.0, 1080.0],
        0.75,
        Rect::new(0.0, 135.0, 1920.0, 810.0),
    );
    // 3. 4:3 source (1024x768) onto 16:9 target (1920x1080): left/right pillarboxing.
    assert_mirror_case(
        [1024.0, 768.0],
        [1920.0, 1080.0],
        1.40625,
        Rect::new(240.0, 0.0, 1440.0, 1080.0),
    );
}

fn scanout_caps_for_transform(transform: OutputTransform) -> OutputScanoutCaps {
    OutputScanoutCaps {
        output_size: Size::new(1920, 1080),
        scale: 1.5,
        transform,
        primary_plane_formats: Vec::new(),
        supports_explicit_sync: true,
        has_hardware_cursor: true,
        has_ctm_color_override: false,
        supports_async_flip: false,
        tearing_policy: kylver_gpu::TearingPolicy::Off,
        hdr_enabled: false,
        output_transfer: kylver_gpu::ScanoutTransfer::Sdr,
        output_primaries: kylver_gpu::ScanoutPrimaries::Rec709,
        has_output_hdr_shader_override: false,
        disallow_overlays_for_capture_tap: false,
    }
}

#[test]
fn output_render_target_spec_and_logical_to_physical_scanout_rect_cover_scale_and_transforms() {
    let spec = OutputRenderTargetSpec {
        output_id: OutputId(2),
        logical_rect: Rect::new(1920.0, 0.0, 0.0, 0.0),
        physical_size: (1920, 1080),
        scale: 1.5,
        transform: OutputTransform::Rotate90,
        mirror_source: None,
        color_matrix: None,
        target_encoding: kylver_gpu::OutputTargetEncoding::SdrSrgb,
        hdr_swap_rb: false,
    };
    assert_approx(spec.effective_scale(), 1.5, 1e-6, "effective_scale");
    let derived = spec.effective_logical_size();
    assert_approx(derived[0], 720.0, 1e-3, "derived logical width");
    assert_approx(derived[1], 1280.0, 1e-3, "derived logical height");

    let caps_r90 = scanout_caps_for_transform(OutputTransform::Rotate90);
    assert_rect_approx(
        logical_to_physical_scanout_rect(Rect::new(0.0, 0.0, 720.0, 1280.0), &caps_r90),
        Rect::new(0.0, 0.0, 1920.0, 1080.0),
        1e-3,
        "rotate90 full",
    );
    assert_rect_approx(
        logical_to_physical_scanout_rect(Rect::new(0.0, 0.0, 720.0, 640.0), &caps_r90),
        Rect::new(0.0, 0.0, 960.0, 1080.0),
        1e-3,
        "rotate90 half",
    );

    let sample = Rect::new(40.0, 20.0, 200.0, 60.0);
    let transform_cases = [
        (
            OutputTransform::Rotate90,
            Rect::new(30.0, 720.0, 90.0, 300.0),
        ),
        (
            OutputTransform::Rotate270,
            Rect::new(1800.0, 60.0, 90.0, 300.0),
        ),
        (
            OutputTransform::Flipped90,
            Rect::new(30.0, 60.0, 90.0, 300.0),
        ),
        (
            OutputTransform::Flipped270,
            Rect::new(1800.0, 720.0, 90.0, 300.0),
        ),
    ];
    for (transform, expected) in transform_cases {
        let caps = scanout_caps_for_transform(transform);
        assert_rect_approx(
            logical_to_physical_scanout_rect(sample, &caps),
            expected,
            1e-3,
            "swapped transform sample",
        );
    }
}

fn assert_mirror_ctm_pixels(rgba: &[u8], ctm_3400: &ColorTransformMatrix) {
    assert_eq!(
        (pixel_at(rgba, 96, 4, 24), pixel_at(rgba, 96, 90, 24)),
        ([0, 0, 0, 255], [0, 0, 0, 255]),
        "left & right pillarbox bars must be opaque black"
    );
    let center = pixel_at(rgba, 96, 48, 24);
    let exp_r = (ctm_3400.matrix[0] * 255.0).round() as f32;
    let exp_g = (ctm_3400.matrix[4] * 255.0).round() as f32;
    let exp_b = (ctm_3400.matrix[8] * 255.0).round() as f32;
    assert_approx(f32::from(center[0]), exp_r, 2.5, "CTM center R");
    assert_approx(f32::from(center[1]), exp_g, 2.5, "CTM center G");
    assert_approx(f32::from(center[2]), exp_b, 2.5, "CTM center B");
    assert_eq!(center[3], 255);
}

#[test]
fn render_output_frame_applies_color_matrix_and_mirror_pillarbox_bars() {
    let _gpu = scene_gpu_guard();
    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

    let mut white_tokens = SemanticTokens::dark_default();
    white_tokens.surface.base = Rgba::from_rgb8(255, 255, 255);
    white_tokens.wallpaper = None;

    let display = Display::<KylverState>::new().expect("display");
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-wp032-mirror-ctm-test".to_owned(),
        Size::new(64, 48),
        true,
        None,
        None,
        None,
        kylver_tokens::ThemeStore::new(white_tokens),
    )
    .expect("init KylverState");

    let (target, target_view) = create_offscreen_target(
        panel_host.context(),
        96,
        48,
        wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
    );

    let ctm_3400 = ColorTransformMatrix::from_kelvin(3400);
    let mirror_spec = OutputRenderTargetSpec {
        output_id: OutputId(2),
        logical_rect: Rect::new(64.0, 0.0, 96.0, 48.0),
        physical_size: (96, 48),
        scale: 1.0,
        transform: OutputTransform::Normal,
        mirror_source: Some(OutputId::DEFAULT),
        color_matrix: Some(ctm_3400.matrix.map(|v| v as f32)),
        target_encoding: kylver_gpu::OutputTargetEncoding::SdrSrgb,
        hdr_swap_rb: false,
    };
    let opts = StageBRenderOptions {
        include_cursor: false,
        ..StageBRenderOptions::display()
    };

    let report = host
        .render_output_frame_into_view(
            &mut state,
            &mut panel_host,
            &target_view,
            Some(&target),
            wgpu::TextureFormat::Rgba8Unorm,
            mirror_spec,
            opts,
        )
        .expect("render mirrored + CTM output frame");
    assert_eq!(report.compositor_stats.color_matrix_passes_last_frame, 1);

    let rgba = readback_texture_rgba(panel_host.context(), &target, 96, 48)
        .expect("readback mirror frame");
    assert_mirror_ctm_pixels(&rgba, &ctm_3400);
}

#[test]
fn xwayland_native_buffers_draw_one_to_one_on_scaled_and_unscaled_outputs() {
    // Output B: 3840x2160 @ 1.5x (logical 2560x1440).
    let buf_b = make_native_buffer(1, (3840, 2160), (2560, 1440));
    let (eff_w_b, eff_h_b, native_x_b, native_y_b) =
        resolve_surface_logical_draw_size(&buf_b, (1.5, 1.5), true);
    assert!(native_x_b && native_y_b);
    assert_approx(eff_w_b, 2560.0, 1e-3, "scaled native width");
    assert_approx(eff_h_b, 1440.0, 1e-3, "scaled native height");

    let content_b = Rect::new(0.0, 0.0, 2560.0, 1440.0);
    let pose_b = screen_pose(content_b, 1.0);
    let quad_b = build_root_surface_quad(
        &SurfaceQuadLayout {
            pose: &pose_b,
            content_rect: content_b,
            clipped_content_rect: content_b,
            content_radii_px: [0.0; 4],
            geo_offset: (0, 0).into(),
            anchor_offset: (0.0, 0.0),
            px_per_logical: (1.5, 1.5),
            snap_pixel_grid: true,
        },
        &buf_b,
    )
    .expect("4K XWayland quad");
    assert_rect_approx(quad_b.pose.rect, content_b, 1e-3, "4K XWayland rect");
    assert_rect_approx(
        quad_b.uv_rect,
        Rect::new(0.0, 0.0, 1.0, 1.0),
        1e-5,
        "4K XWayland uv",
    );

    // Output A: 1600x900 @ 1.0x (logical 1600x900).
    let buf_a = make_native_buffer(2, (1600, 900), (1600, 900));
    let (eff_w_a, eff_h_a, native_x_a, native_y_a) =
        resolve_surface_logical_draw_size(&buf_a, (1.0, 1.0), true);
    assert!(native_x_a && native_y_a);
    assert_approx(eff_w_a, 1600.0, 1e-3, "unscaled native width");
    assert_approx(eff_h_a, 900.0, 1e-3, "unscaled native height");
}
