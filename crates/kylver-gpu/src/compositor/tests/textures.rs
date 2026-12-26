// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn rotated_anchored_scaled_textured_quad_matches_window_pose_math() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

    let tex_w = 40_u32;
    let tex_h = 20_u32;
    let mut tex_pixels = Vec::with_capacity((tex_w * tex_h * 4) as usize);
    for _ in 0..(tex_w * tex_h) {
        tex_pixels.extend_from_slice(&[240, 50, 30, 255]);
    }
    let (view, _tex) = create_rgba_texture(&ctx, tex_w, tex_h, &tex_pixels);

    // Pose: 40x20 rect at (80, 60), anchor (0.25, 0.5) => anchor_local = (10, 10),
    // screen anchor origin = (90, 70). Scale = 2.0, rotation = +90 deg clockwise (+Y down):
    // local (0..40, 0..20) relative to (10, 10) is ([-10..30], [-10..10])
    // scaled by 2.0 => ([-20..60], [-20..20])
    // rotated +90 deg CW: x' = -y, y' = +x => x' in [-20..20], y' in [-20..60]
    // screen rect => x in [70..110], y in [50..130]!
    let pose = WindowPose {
        rect: Rect::new(80.0, 60.0, 40.0, 20.0),
        scale: 2.0,
        anchor: Anchor { x: 0.25, y: 0.5 },
        rotation: FRAC_PI_2,
        z_index: 0,
        opacity: 1.0,
        ..WindowPose::default()
    };

    // Cross-check our analytical screen bounds against WindowPose::hit_test_local!
    assert!(pose.hit_test_local(90.0, 115.0).is_some());
    assert!(pose.hit_test_local(105.0, 55.0).is_some());

    assert_outside_pose(&pose);
    let items = [SceneItem::TexturedQuad {
        texture: SceneTextureKey::ExternalView(1),
        quad: SceneQuad::new(pose),
    }];
    let frame = unscaled((200, 200), [0.0, 0.0, 0.0, 0.0], &items);
    let ext = [external(1, &view)];
    let mut resources = SceneResources {
        external_views: &ext,
        ..SceneResources::default()
    };

    let rgba = compositor
        .render_offscreen_rgba(&ctx, &frame, &mut resources)
        .expect("render rotated quad");

    assert_rotated_pixels(&rgba);
}

fn assert_outside_pose(pose: &WindowPose) {
    assert!(pose.hit_test_local(65.0, 70.0).is_none());
    assert!(pose.hit_test_local(115.0, 70.0).is_none());
    assert!(pose.hit_test_local(90.0, 45.0).is_none());
    assert!(pose.hit_test_local(90.0, 135.0).is_none());
}

fn assert_rotated_pixels(rgba: &[u8]) {
    // Interior points inside [70..110] x [50..130] must be bright red-orange.
    for &(x, y) in &[(90, 70), (75, 55), (105, 55), (90, 125), (105, 125)] {
        let p = pixel_at(rgba, 200, x, y);
        assert!(
            p[0] >= 235 && p[1] >= 45 && p[1] <= 55 && p[2] >= 25 && p[2] <= 35 && p[3] == 255,
            "expected lit rotated pixel at ({x}, {y}), got {p:?}"
        );
    }

    // Exterior points outside the rotated/scaled footprint must remain transparent black.
    for &(x, y) in &[
        (65, 70),
        (115, 70),
        (90, 45),
        (90, 135),
        (140, 70),
        (10, 10),
    ] {
        let p = pixel_at(rgba, 200, x, y);
        assert_eq!(
            p,
            [0, 0, 0, 0],
            "expected transparent background outside rotated quad at ({x}, {y}), got {p:?}"
        );
    }
}

fn quadrants() -> Vec<u8> {
    let mut quad_pixels = Vec::with_capacity(16 * 16 * 4);
    for y in 0..16_u32 {
        for x in 0..16_u32 {
            let px: [u8; 4] = match (x >= 8, y >= 8) {
                (false, false) => [255, 0, 0, 255],
                (true, false) => [0, 255, 0, 255],
                (false, true) => [0, 0, 255, 255],
                (true, true) => [255, 255, 255, 255],
            };
            quad_pixels.extend_from_slice(&px);
        }
    }

    quad_pixels
}

fn flag_items(buf_id: ClientBufferId) -> [SceneItem<'static>; 4] {
    let mut crop_quad = SceneQuad::new(WindowPose {
        rect: Rect::new(40.0, 0.0, 16.0, 16.0),
        ..WindowPose::default()
    });
    crop_quad.uv_rect = Rect::new(0.5, 0.0, 0.5, 0.5);

    let mut rb_quad = SceneQuad::new(WindowPose {
        rect: Rect::new(20.0, 0.0, 16.0, 16.0),
        ..WindowPose::default()
    });
    rb_quad.flags.swap_rb = true;

    let mut straight_quad = SceneQuad::new(WindowPose {
        rect: Rect::new(60.0, 0.0, 16.0, 16.0),
        ..WindowPose::default()
    });
    straight_quad.flags.straight_alpha = true;

    [
        SceneItem::TexturedQuad {
            texture: SceneTextureKey::ShmBuffer(buf_id),
            quad: SceneQuad::new(WindowPose {
                rect: Rect::new(0.0, 0.0, 16.0, 16.0),
                ..WindowPose::default()
            }),
        },
        SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(1),
            quad: rb_quad,
        },
        SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(2),
            quad: crop_quad,
        },
        SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(3),
            quad: straight_quad,
        },
    ]
}

#[test]
fn force_opaque_and_swap_rb_and_uv_crop_and_straight_alpha_flags_work() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

    // 1. XBGR8888 texture with alpha = 0 bytes uploaded through ShmTextureCache must render
    //    fully opaque (alpha = 255) automatically via `ClientFormatInfo::is_opaque`.
    let mut shm = ShmTextureCache::new();
    let xbgr_pixels = [200_u8, 100, 50, 0].repeat(16 * 16);
    let buf_id = ClientBufferId(10);
    let _ = shm
        .upload_full(
            &ctx,
            buf_id,
            16,
            16,
            16 * 4,
            ShmPixelFormat::Xbgr8888,
            &xbgr_pixels,
        )
        .expect("upload xbgr8888");

    // 2. Swap RB texture (R=230, G=40, B=20, A=255) with `swap_rb = true` -> (20, 40, 230, 255).
    let rb_pixels = [230_u8, 40, 20, 255].repeat(16 * 16);
    let (rb_view, _rb_tex) = create_rgba_texture(&ctx, 16, 16, &rb_pixels);

    // 3. 16x16 quadrant texture (8x8 texels per quadrant) for UV crop verification:
    //    TL=(255,0,0,255), TR=(0,255,0,255), BL=(0,0,255,255), BR=(255,255,255,255)
    let quad_pixels = quadrants();
    let (crop_view, _crop_tex) = create_rgba_texture(&ctx, 16, 16, &quad_pixels);

    // 4. Straight-alpha texture [200, 100, 0, 128] over opaque black -> premultiplied [~100, ~50, 0, 255]
    let straight_pixels = [200_u8, 100, 0, 128].repeat(16 * 16);
    let (straight_view, _straight_tex) = create_rgba_texture(&ctx, 16, 16, &straight_pixels);

    let items = flag_items(buf_id);
    let frame = unscaled((80, 20), [0.0, 0.0, 0.0, 1.0], &items);
    let ext = [
        external(1, &rb_view),
        external(2, &crop_view),
        external(3, &straight_view),
    ];
    let mut resources = SceneResources {
        shm: Some(&shm),
        external_views: &ext,
        ..SceneResources::default()
    };

    let rgba = compositor
        .render_offscreen_rgba(&ctx, &frame, &mut resources)
        .expect("render flag tests");

    // XBGR8888 with zero alpha bytes rendered fully opaque
    assert_eq!(pixel_at(&rgba, 80, 8, 8), [200, 100, 50, 255]);

    // Swap RB
    assert_eq!(pixel_at(&rgba, 80, 28, 8), [20, 40, 230, 255]);

    // UV crop top-right green quadrant
    assert_eq!(pixel_at(&rgba, 80, 48, 8), [0, 255, 0, 255]);

    // Straight alpha [200, 100, 0, 128] premultiplied over opaque black
    let sp = pixel_at(&rgba, 80, 68, 8);
    assert!(
        sp[0].abs_diff(100) <= 2 && sp[1].abs_diff(50) <= 2 && sp[2] == 0 && sp[3] == 255,
        "expected premultiplied straight-alpha pixel (~100, ~50, 0, 255), got {sp:?}"
    );
}

#[test]
fn resize_crossfade_blends_overlapping_quads_with_premultiplied_alpha() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

    let new_pixels = [0_u8, 0, 200, 255].repeat(32 * 32);
    let old_pixels = [200_u8, 0, 0, 255].repeat(32 * 32);
    let (new_view, _new_tex) = create_rgba_texture(&ctx, 32, 32, &new_pixels);
    let (old_view, _old_tex) = create_rgba_texture(&ctx, 32, 32, &old_pixels);

    let pose = WindowPose {
        rect: Rect::new(4.0, 4.0, 32.0, 32.0),
        ..WindowPose::default()
    };
    let mut old_quad = SceneQuad::new(pose.clone());
    old_quad.opacity_override = Some(0.4);

    let items = [
        SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(1),
            quad: SceneQuad::new(pose),
        },
        SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(2),
            quad: old_quad,
        },
    ];
    let frame = unscaled((40, 40), [0.0, 0.0, 0.0, 1.0], &items);
    let ext = [external(1, &new_view), external(2, &old_view)];
    let mut resources = SceneResources {
        external_views: &ext,
        ..SceneResources::default()
    };

    let rgba = compositor
        .render_offscreen_rgba(&ctx, &frame, &mut resources)
        .expect("render crossfade");

    // Premultiplied blend: 0.4 * (200, 0, 0, 255) + 0.6 * (0, 0, 200, 255) = (80, 0, 120, 255)
    let blended = pixel_at(&rgba, 40, 20, 20);
    assert!(
        blended[0].abs_diff(80) <= 2
            && blended[1] == 0
            && blended[2].abs_diff(120) <= 2
            && blended[3] == 255,
        "expected crossfaded pixel (~80, 0, ~120, 255), got {blended:?}"
    );
}

#[test]
fn scene_quad_flags_from_client_format_matches_table_invariants() {
    for info in crate::format_table::CLIENT_FORMAT_TABLE {
        let flags = crate::compositor::SceneQuadFlags::from_client_format(*info);
        assert_eq!(flags.force_opaque, info.is_opaque);
        assert_eq!(flags.swap_rb, info.swaps_red_blue());
        assert!(!flags.straight_alpha);
    }
}

fn make_quad(c: [u8; 4], x: f32) -> SceneItem<'static> {
    SceneItem::TexturedQuad {
        texture: SceneTextureKey::SinglePixel(c),
        quad: SceneQuad::new(WindowPose {
            rect: Rect::new(x, 0.0, 16.0, 16.0),
            ..WindowPose::default()
        }),
    }
}

#[test]
fn indexed_bind_group_cache_eviction_and_retention_stay_consistent() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let mut single_pixel = crate::SinglePixelTextureCache::new();

    let c1 = [240_u8, 40, 40, 255];
    let c2 = [40_u8, 240, 40, 255];
    let c3 = [40_u8, 40, 240, 255];
    let _ = single_pixel.get_or_create(&ctx, c1).expect("sp c1");
    let _ = single_pixel.get_or_create(&ctx, c2).expect("sp c2");
    let _ = single_pixel.get_or_create(&ctx, c3).expect("sp c3");

    let items_all = [
        make_quad(c1, 0.0),
        make_quad(c2, 16.0),
        make_quad(c3, 32.0),
        // Consecutive same-texture draw exercises bind-group deduplication during draw encoding.
        make_quad(c3, 48.0),
    ];
    let frame_all = unscaled((64, 16), [0.0, 0.0, 0.0, 1.0], &items_all);
    let mut res = SceneResources {
        single_pixel: Some(&single_pixel),
        ..SceneResources::default()
    };
    let rgba_1 = compositor
        .render_offscreen_rgba(&ctx, &frame_all, &mut res)
        .expect("render 3 textures");
    assert_eq!(compositor.stats().cached_bind_groups, 3);

    assert_cached_pixels(&rgba_1, [c1, c2, c3]);
    // Evict middle entry (swap-remove moves c3 into index 0/1) and verify remaining entries
    // still map to the exact right textures without corruption.
    assert!(compositor.evict_texture(SceneTextureKey::SinglePixel(c1)));
    assert_eq!(compositor.stats().cached_bind_groups, 2);

    let items_rem = [make_quad(c2, 16.0), make_quad(c3, 32.0)];
    let frame_rem = SceneFrame {
        items: &items_rem,
        ..frame_all
    };
    let rgba_2 = compositor
        .render_offscreen_rgba(&ctx, &frame_rem, &mut res)
        .expect("render after swap-remove");
    assert_eq!(compositor.stats().bind_groups_created_last_frame, 0);
    assert_eq!(pixel_at(&rgba_2, 64, 20, 8), c2);
    assert_eq!(pixel_at(&rgba_2, 64, 36, 8), c3);

    // Advance one frame using only c3, then prune entries older than 0 frames (removes c2).
    let items_c3 = [make_quad(c3, 32.0)];
    let frame_c3 = SceneFrame {
        items: &items_c3,
        ..frame_all
    };
    let _ = compositor
        .render_offscreen_rgba(&ctx, &frame_c3, &mut res)
        .expect("render c3 only");
    let pruned = compositor.prune_stale_bind_groups(0);
    assert_eq!(pruned, 1);
    assert_eq!(compositor.stats().cached_bind_groups, 1);

    let rgba_3 = compositor
        .render_offscreen_rgba(&ctx, &frame_c3, &mut res)
        .expect("render c3 after prune");
    assert_eq!(compositor.stats().bind_groups_created_last_frame, 0);
    assert_eq!(pixel_at(&rgba_3, 64, 36, 8), c3);
}

fn assert_cached_pixels(rgba_1: &[u8], [c1, c2, c3]: [[u8; 4]; 3]) {
    assert_eq!(pixel_at(rgba_1, 64, 4, 8), c1);
    assert_eq!(pixel_at(rgba_1, 64, 20, 8), c2);
    assert_eq!(pixel_at(rgba_1, 64, 36, 8), c3);
    assert_eq!(pixel_at(rgba_1, 64, 52, 8), c3);
}
