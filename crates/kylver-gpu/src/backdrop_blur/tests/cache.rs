// SPDX-License-Identifier: MIT

use super::super::{MAX_CACHED_SOURCE_BIND_GROUPS, backdrop_blur_halo_px};
use super::*;

#[test]
fn cached_source_bind_group_reuses_in_steady_state_rebuilds_on_generation_and_resets_on_invalidate()
{
    let (ctx, mut pipeline) = test_pipeline();

    let w = 128_u32;
    let h = 128_u32;
    let original = make_vertical_stripe_rgba(w, h, 4);
    let (_scene_a, view_a) = create_scene_texture(&ctx, w, h, &original);
    let (_scene_b, view_b) = create_scene_texture(&ctx, w, h, &original);
    let (_target_tex, target_view) = create_scene_texture(&ctx, w, h, &original);

    let region = BackdropBlurRegion {
        rect: Rect::new(16.0, 16.0, 96.0, 96.0),
        corner_radii_px: [8.0; 4],
        blur_px: 12,
        opacity_u8: 220,
        tint_rgba: [0.1, 0.1, 0.15, 0.25],
        ..BackdropBlurRegion::default()
    };

    // 5 steady-state frames with the same (source_id=7, gen=1) allocate exactly 1 bind group.
    for _ in 0..5 {
        pipeline.begin_frame();
        let scene = Scene::new(&ctx, &view_a, &target_view, (w, h));
        let _ = scene.draw(
            &mut pipeline,
            Panels::Cached(&region, (7, 1)),
            ("kylver-test-cached-src-bg", "encode cached blur"),
        );
    }
    assert_eq!(pipeline.source_bind_group_allocation_count(), 1);

    // Bumping generation to (7, 2) with a new view rebuilds the cached bind group once.
    pipeline.begin_frame();
    let scene = Scene::new(&ctx, &view_b, &target_view, (w, h));
    let _ = scene.draw(
        &mut pipeline,
        Panels::Cached(&region, (7, 2)),
        ("kylver-test-cached-src-bump", "encode bumped gen blur"),
    );
    assert_eq!(pipeline.source_bind_group_allocation_count(), 2);

    // invalidate() drops cached source bind groups and resets allocation counter to 0.
    pipeline.invalidate();
    assert_eq!(pipeline.source_bind_group_allocation_count(), 0);
}

#[test]
fn cached_source_bind_group_evicts_cleanly_beyond_capacity_without_stale_entries() {
    let (ctx, mut pipeline) = test_pipeline();

    let w = 64_u32;
    let h = 64_u32;
    let total_sources = MAX_CACHED_SOURCE_BIND_GROUPS + 4;
    let sources = colored_sources(&ctx, (w, h), total_sources);

    let target_pixels = make_solid_rgba(w, h, [0, 0, 0, 255]);
    let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &target_pixels);
    let region = BackdropBlurRegion {
        rect: Rect::new(8.0, 8.0, 48.0, 48.0),
        corner_radii_px: [4.0; 4],
        blur_px: 8,
        ..BackdropBlurRegion::default()
    };

    let frames = SourceFrames {
        ctx: &ctx,
        sources: &sources,
        target: &target_view,
        size: (w, h),
        region: &region,
    };
    // Insert `MAX_CACHED_SOURCE_BIND_GROUPS + 4` distinct sources, triggering FIFO eviction of
    // the oldest 4 entries cleanly.
    for idx in 0..sources.len() {
        frames.draw(
            &mut pipeline,
            idx,
            ("kylver-test-source-bg-evict", "encode cached source"),
        );
    }
    assert_eq!(
        pipeline.source_bind_group_allocation_count(),
        total_sources as u64
    );

    // Most recently inserted source is still resident in cache (0 new allocations).
    frames.draw(
        &mut pipeline,
        total_sources - 1,
        ("kylver-test-source-bg-hit", "encode resident source hit"),
    );
    assert_eq!(
        pipeline.source_bind_group_allocation_count(),
        total_sources as u64
    );

    // Oldest source (id=1, bright red) was evicted and must re-allocate cleanly (+1) and
    // render bright red pixels into target_tex.
    frames.draw(
        &mut pipeline,
        0,
        (
            "kylver-test-source-bg-reinsert",
            "re-encode evicted source 1",
        ),
    );
    assert_eq!(
        pipeline.source_bind_group_allocation_count(),
        (total_sources as u64) + 1
    );

    frames.assert_reinserted(&target_tex);
}

#[test]
fn cached_backdrop_matches_uncached_pixels_across_transforms_scales_corners_and_shadows() {
    assert_eq!(backdrop_blur_halo_px(0), 0);
    assert!(backdrop_blur_halo_px(16) >= 22);
    assert!(backdrop_blur_halo_px(32) > backdrop_blur_halo_px(16));

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");

    parity::compare_frames(&ctx);
}

#[test]
fn cached_backdrop_invalidates_on_fingerprint_region_format_size_and_eviction() {
    let (ctx, mut pipeline) = test_pipeline();
    let w = 128_u32;
    let h = 96_u32;
    let pixels = make_vertical_stripe_rgba(w, h, 4);
    let (_src_tex, src_view) = create_scene_texture(&ctx, w, h, &pixels);

    let key_a = BackdropCacheKey::new(1, 10);
    let key_b = BackdropCacheKey::new(1, 20);
    let fp_1 = BackdropContentFingerprint(1);
    let fp_2 = BackdropContentFingerprint(2);
    let base_region = BackdropBlurRegion {
        rect: Rect::new(8.0, 8.0, 96.0, 32.0),
        corner_radii_px: [6.0; 4],
        blur_px: 10,
        opacity_u8: 210,
        tint_rgba: [0.1, 0.2, 0.3, 0.2],
        shadow_radius_px: 0.0,
        shadow_offset: [0.0, 0.0],
        shadow_color: [0.0; 4],
    };

    let scene = PanelScene {
        ctx: &ctx,
        src_view: &src_view,
        size: (w, h),
    };
    // 1. Cold miss allocates 1 cached backdrop texture.
    let (q1, s1) = scene.update(&mut pipeline, key_a, (&base_region, fp_1));
    assert!(q1.is_some());
    assert_cache_reblur(s1);
    assert_eq!(pipeline.cached_backdrop_count(), 1);
    assert_eq!(pipeline.cached_backdrop_allocation_count(), 1);

    // 2. Identical signature hits cache with 0 blur passes and 0 allocations.
    let (q2, s2) = scene.update(&mut pipeline, key_a, (&base_region, fp_1));
    assert_eq!(q2, q1);
    assert_warm_hit(s2);
    assert_eq!(pipeline.cached_backdrop_allocation_count(), 1);

    // 3. Fingerprint change re-blurs IN PLACE without reallocating the panel's texture!
    let (q3, s3) = scene.update(&mut pipeline, key_a, (&base_region, fp_2));
    assert_eq!(
        q3, q1,
        "same-size miss must reuse backing texture & generation"
    );
    assert_cache_reblur(s3);
    assert_eq!(pipeline.cached_backdrop_allocation_count(), 1);

    // 4. Region parameter changes (blur_px, any single corner radius, tint, opacity) all miss cleanly.
    let mut diff_corner = base_region;
    for corner in 0..4 {
        diff_corner.corner_radii_px[corner] += 2.0;
        let (_, s_corner) = scene.update(&mut pipeline, key_a, (&diff_corner, fp_2));
        assert_eq!(
            s_corner.backdrop_cache_misses, 1,
            "corner index {corner} change must miss cache"
        );
    }
    let mut diff_blur = diff_corner;
    diff_blur.blur_px = 16;
    let (_, s_blur) = scene.update(&mut pipeline, key_a, (&diff_blur, fp_2));
    assert_eq!(s_blur.backdrop_cache_misses, 1);

    let mut diff_tint = diff_blur;
    diff_tint.tint_rgba[0] = 0.5;
    let (_, s_tint) = scene.update(&mut pipeline, key_a, (&diff_tint, fp_2));
    assert_eq!(s_tint.backdrop_cache_misses, 1);

    // 5. Panel resize reallocates texture & advances generation.
    let mut resized = diff_tint;
    resized.rect.height = 48.0;
    let (q_res, s_res) = scene.update(&mut pipeline, key_a, (&resized, fp_2));
    assert_eq!(s_res.backdrop_cache_misses, 1);
    assert_eq!(pipeline.cached_backdrop_allocation_count(), 2);
    assert_ne!(
        q_res.expect("resized quad").generation,
        q1.expect("orig quad").generation
    );

    // 6. Second panel + retention / eviction frees VRAM cleanly.
    let _ = scene.update(&mut pipeline, key_b, (&base_region, fp_1));
    assert_eq!(pipeline.cached_backdrop_count(), 2);
    let evicted = pipeline.retain_cached_panels(|k| k == key_a);
    assert_eq!(evicted, vec![key_b]);
    assert_eq!(pipeline.cached_backdrop_count(), 1);
    assert!(pipeline.cached_backdrop_view(key_b).is_none());

    pipeline.invalidate();
    assert_eq!(pipeline.cached_backdrop_count(), 0);
    assert!(pipeline.cached_backdrop_view(key_a).is_none());
}

fn assert_cache_reblur(stats: BlurPassStats) {
    assert_eq!(stats.backdrop_cache_misses, 1);
    assert_eq!(stats.blur_passes_executed, 2);
}

fn assert_warm_hit(stats: BlurPassStats) {
    assert_eq!(stats.backdrop_cache_hits, 1);
    assert_eq!(stats.backdrop_cache_misses, 0);
    assert_eq!(stats.blur_passes_executed, 0);
}

#[test]
fn cached_panels_cap_rejects_excess_allocations() {
    let (ctx, mut pipeline) = test_pipeline();
    let w = 64_u32;
    let h = 64_u32;
    let pixels = make_vertical_stripe_rgba(w, h, 4);
    let (_src_tex, src_view) = create_scene_texture(&ctx, w, h, &pixels);
    let region = BackdropBlurRegion {
        rect: Rect::new(0.0, 0.0, 8.0, 8.0),
        corner_radii_px: [0.0; 4],
        blur_px: 4,
        opacity_u8: 200,
        tint_rgba: [0.0; 4],
        shadow_radius_px: 0.0,
        shadow_offset: [0.0, 0.0],
        shadow_color: [0.0; 4],
    };
    let scene = PanelScene {
        ctx: &ctx,
        src_view: &src_view,
        size: (w, h),
    };
    let fp = BackdropContentFingerprint(1);
    let limit = super::super::cache::MAX_CACHED_BACKDROP_PANELS;
    for i in 0..(limit + 8) {
        let key = BackdropCacheKey::new(1, i as u64 + 1);
        let _ = scene.update(&mut pipeline, key, (&region, fp));
    }
    assert_eq!(pipeline.cached_backdrop_count(), limit);
}
