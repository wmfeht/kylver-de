// SPDX-License-Identifier: MIT

use crate::wgpu;
use kylver_core::Rect;

use super::{
    BackdropBlurPipeline, BackdropBlurRegion, BackdropCacheKey, BackdropContentFingerprint,
    BlurPassStats, CachedBackdropQuad,
};
use crate::capture_readback::{AsyncCaptureReadback, CaptureCropRect};
use crate::device::VulkanHostContext;
use crate::direct_scanout::OutputTransform;
use crate::error::GpuError;

mod cache;
mod checks;
mod fixtures;
mod parity;
mod planning;

use checks::*;
use fixtures::*;

fn test_pipeline() -> (VulkanHostContext, BackdropBlurPipeline) {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    (ctx, BackdropBlurPipeline::new())
}

#[test]
fn blur_px_zero_executes_zero_passes_and_allocates_zero_scratch_textures() {
    let (ctx, mut pipeline) = test_pipeline();
    assert!(!pipeline.has_scratch_textures());
    assert_eq!(pipeline.scratch_allocation_count(), 0);

    let w = 128_u32;
    let h = 128_u32;
    let pixels = make_vertical_stripe_rgba(w, h, 4);
    let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &pixels);
    let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &pixels);

    let region = BackdropBlurRegion {
        rect: Rect::new(32.0, 32.0, 64.0, 64.0),
        corner_radii_px: [12.0; 4],
        blur_px: 0,
        ..BackdropBlurRegion::default()
    };

    let scene = Scene::new(&ctx, &scene_view, &target_view, (w, h));
    let stats = scene.draw(
        &mut pipeline,
        Panels::Single(&region),
        ("kylver-test-zero-blur", "encode zero blur"),
    );

    assert_zero_work(stats, (w, h));
    assert!(
        !pipeline.has_scratch_textures(),
        "blur_px == 0 must allocate zero scratch textures"
    );
    assert_eq!(pipeline.scratch_allocation_count(), 0);

    let mut readback = AsyncCaptureReadback::new();
    let captured = scene.capture(&mut readback, &target_tex, "readback zero-blur target");

    assert_eq!(
        captured.rgba, pixels,
        "zero-blur pass must leave target pixels untouched"
    );
}

#[test]
fn scissor_clipped_backdrop_blur_blurs_inside_rounded_rect_and_leaves_outside_crisp() {
    let (ctx, mut pipeline) = test_pipeline();

    let w = 256_u32;
    let h = 256_u32;
    // 4px alternating pure white (255) and pure black (0) vertical stripes.
    let original = make_vertical_stripe_rgba(w, h, 4);
    let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &original);
    let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &original);

    let region = BackdropBlurRegion {
        rect: Rect::new(64.0, 64.0, 128.0, 128.0),
        corner_radii_px: [16.0; 4],
        blur_px: 12,
        ..BackdropBlurRegion::default()
    };

    let scene = Scene::new(&ctx, &scene_view, &target_view, (w, h));
    let stats = scene.draw(
        &mut pipeline,
        Panels::Single(&region),
        ("kylver-test-backdrop-blur", "encode backdrop blur"),
    );

    assert_eq!(stats.blur_passes_executed, 2);
    assert_eq!(stats.shadow_passes_executed, 0);
    assert_eq!(stats.output_pixels, 256 * 256);
    // Half-res scratch (128×128): half_rect=(32,32,64,64), half_radius=6, pad=7 -> 78×78 (~3.8× fewer pixels than 152×152).
    assert_eq!(stats.total_blur_pixels, 78 * 78);
    assert_half_resolution_scratch(&pipeline, (w, h));

    let mut readback = AsyncCaptureReadback::new();
    let captured = scene.capture(&mut readback, &target_tex, "readback blurred target");

    let pixels = PixelComparison {
        rgba: &captured.rgba,
        original: &original,
        size: (w, h),
    };
    pixels.assert_clipped_exterior();
    pixels.assert_blurred_interior();

    // 4. Re-encoding another frame at the same output size/format reuses scratch textures with
    //    zero additional allocations.
    let _ = scene.draw(
        &mut pipeline,
        Panels::Single(&region),
        (
            "kylver-test-backdrop-blur-reuse",
            "second encode reuses scratch",
        ),
    );
    assert_eq!(
        pipeline.scratch_allocation_count(),
        1,
        "steady-state frame must reuse ping-pong scratch textures without reallocating"
    );

    // 5. Invalidate drops scratch textures cleanly.
    pipeline.invalidate();
    assert!(!pipeline.has_scratch_textures());
    assert_eq!(pipeline.scratch_dimensions(), None);
}

#[test]
fn analytical_drop_shadow_darkens_outer_perimeter_smoothly_without_allocating_blur_scratch() {
    let (ctx, mut pipeline) = test_pipeline();

    let w = 256_u32;
    let h = 256_u32;
    // Bright uniform gray backdrop so drop-shadow darkening is crystal clear.
    let base_color = [220_u8, 220, 220, 255];
    let original = make_solid_rgba(w, h, base_color);
    let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &original);
    let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &original);

    let region = BackdropBlurRegion {
        rect: Rect::new(64.0, 64.0, 128.0, 128.0),
        corner_radii_px: [12.0; 4],
        blur_px: 0, // shadow-only: must NOT allocate blur scratch textures!
        opacity_u8: 255,
        tint_rgba: [0.0, 0.0, 0.0, 0.0],
        shadow_radius_px: 16.0,
        shadow_offset: [0.0, 4.0],
        shadow_color: [0.0, 0.0, 0.0, 0.75],
    };

    let scene = Scene::new(&ctx, &scene_view, &target_view, (w, h));
    let stats = scene.draw(
        &mut pipeline,
        Panels::Single(&region),
        ("kylver-test-drop-shadow", "encode drop shadow"),
    );

    assert_eq!(stats.blur_passes_executed, 0);
    assert_eq!(stats.shadow_passes_executed, 1);
    assert!(
        !pipeline.has_scratch_textures(),
        "shadow-only pass with blur_px == 0 must not allocate blur scratch textures"
    );

    let mut readback = AsyncCaptureReadback::new();
    let captured = scene.capture(&mut readback, &target_tex, "readback shadow target");

    PixelComparison {
        rgba: &captured.rgba,
        original: &original,
        size: (w, h),
    }
    .assert_shadow_falloff(base_color);

    scene.assert_device_lost(&mut pipeline, &region);
}

#[test]
fn multi_region_single_encoder_with_tint_and_bgra_format_switch() {
    let (ctx, mut pipeline) = test_pipeline();

    let w = 256_u32;
    let h = 192_u32;
    let original = make_vertical_stripe_rgba(w, h, 4);
    let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &original);
    let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &original);

    let regions = tinted_panels();

    let scene = Scene::new(&ctx, &scene_view, &target_view, (w, h));
    let stats = scene.draw(
        &mut pipeline,
        Panels::Batch(&regions),
        (
            "kylver-test-multi-region",
            "encode multiple regions into single encoder",
        ),
    );

    assert_eq!(stats.blur_passes_executed, 4);
    assert_eq!(stats.shadow_passes_executed, 2);
    assert_eq!(pipeline.scratch_allocation_count(), 1);

    let mut readback = AsyncCaptureReadback::new();
    let captured = scene.capture(&mut readback, &target_tex, "readback multi-region target");

    PixelComparison {
        rgba: &captured.rgba,
        original: &original,
        size: (w, h),
    }
    .assert_tinted_panels();

    // Switching target format to Bgra8Unorm lazily compiles Bgra8Unorm pipelines and
    // reallocates scratch targets for the new format cleanly.
    let (_bgra_tex, bgra_view) = bgra_target(&ctx, (w, h));
    let mut bgra_enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-test-blur-bgra-enc"),
        });
    let bgra_stats = pipeline
        .encode_region_backdrop(
            &ctx,
            &mut bgra_enc,
            &bgra_view,
            &bgra_view,
            wgpu::TextureFormat::Bgra8Unorm,
            (w, h),
            &regions[0],
        )
        .expect("encode Bgra8Unorm region");
    ctx.queue().submit(Some(bgra_enc.finish()));
    assert_eq!(bgra_stats.blur_passes_executed, 2);
    assert_eq!(pipeline.scratch_allocation_count(), 2);
}

#[test]
fn clear_frosted_glass_zero_opacity_and_partial_opacity_avoid_sharp_ghosting() {
    let (ctx, mut pipeline) = test_pipeline();

    let w = 256_u32;
    let h = 256_u32;
    let original = make_vertical_stripe_rgba(w, h, 4);

    // 1. Clear frosted glass: blur_px > 0 && opacity_u8 == 0 with a strong red tint_rgba.
    //    Must still run blur (full SDF coverage) with ZERO tint applied, and still cast its
    //    drop shadow around the visible glass silhouette.
    let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &original);
    let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &original);
    let clear_glass = clear_panel();

    let scene = Scene::new(&ctx, &scene_view, &target_view, (w, h));
    let stats_1 = scene.draw(
        &mut pipeline,
        Panels::Single(&clear_glass),
        (
            "kylver-test-clear-frosted-glass",
            "encode clear frosted glass",
        ),
    );

    assert_eq!(stats_1.blur_passes_executed, 2);
    assert_eq!(stats_1.shadow_passes_executed, 1);

    let mut readback = AsyncCaptureReadback::new();
    let cap_1 = scene.capture(&mut readback, &target_tex, "readback clear frosted glass");

    PixelComparison {
        rgba: &cap_1.rgba,
        original: &original,
        size: (w, h),
    }
    .assert_clear_glass();

    // 2. Partial opacity (opacity_u8 = 128) must composite blurred backdrop at full SDF
    //    coverage with NO sharp-behind-blur ghosting!
    let (target_tex_2, target_view_2) = create_scene_texture(&ctx, w, h, &original);
    let partial_glass = BackdropBlurRegion {
        rect: Rect::new(64.0, 64.0, 128.0, 128.0),
        corner_radii_px: [12.0; 4],
        blur_px: 12,
        opacity_u8: 128,
        tint_rgba: [0.0, 0.0, 0.0, 0.0],
        ..BackdropBlurRegion::default()
    };
    pipeline.begin_frame();
    let partial_scene = Scene::new(&ctx, &scene_view, &target_view_2, (w, h));
    let _ = partial_scene.draw(
        &mut pipeline,
        Panels::Single(&partial_glass),
        (
            "kylver-test-partial-opacity-no-ghost",
            "encode partial opacity glass",
        ),
    );
    let cap_2 = partial_scene.capture(
        &mut readback,
        &target_tex_2,
        "readback partial opacity glass",
    );

    // Compare an interior pixel over a black stripe vs adjacent white stripe: if sharp
    // background were ghosting through at 50%, they'd differ by ~127! At full SDF coverage
    // they stay smoothly blurred near 128.
    let over_white = pixel_at(&cap_2.rgba, w, 128, 128)[0];
    let over_black = pixel_at(&cap_2.rgba, w, 132, 128)[0];
    assert!(
        over_white.abs_diff(over_black) <= 10,
        "partial opacity_u8 must not ghost sharp stripes behind blur: white_col={over_white}, black_col={over_black}"
    );

    check_invisible(&partial_scene);
}

#[test]
fn uniform_buffer_grows_without_clobbering_over_128_regions_and_begin_frame_reuses_slots() {
    let (ctx, mut pipeline) = test_pipeline();

    let w = 192_u32;
    let h = 64_u32;
    let original = make_solid_rgba(w, h, [128, 128, 128, 255]);
    let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &original);
    let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &original);

    let regions = growth_regions();
    let scene = Scene::new(&ctx, &scene_view, &target_view, (w, h));
    let stats = scene.draw(
        &mut pipeline,
        Panels::Batch(&regions),
        (
            "kylver-test-uniform-growth",
            "encode 140 regions into single encoder",
        ),
    );

    assert_eq!(stats.blur_passes_executed, 280);
    assert_eq!(stats.shadow_passes_executed, 140);
    assert_eq!(
        pipeline.uniform_buffer_allocation_count(),
        2,
        "exceeding 512 uniform slots in one encoder must grow the uniform buffer cleanly"
    );

    let mut readback = AsyncCaptureReadback::new();
    let cap = scene.capture(&mut readback, &target_tex, "readback grown-uniform frame");

    PixelComparison {
        rgba: &cap.rgba,
        original: &original,
        size: (w, h),
    }
    .assert_growth_colors();

    // Calling begin_frame() resets the uniform cursor cleanly so subsequent steady-state
    // frames perform ZERO additional uniform buffer allocations.
    for _ in 0..3 {
        pipeline.begin_frame();
        let _ = scene.draw(
            &mut pipeline,
            Panels::Batch(&regions[..10]),
            (
                "kylver-test-begin-frame-reuse",
                "steady-state frame after begin_frame",
            ),
        );
    }
    assert_eq!(
        pipeline.uniform_buffer_allocation_count(),
        2,
        "begin_frame() must reuse the uniform buffer across frames with zero extra allocations"
    );
}

#[test]
fn srgb_targets_avoid_double_gamma_and_sanitize_non_finite_colors() {
    let (ctx, mut pipeline) = test_pipeline();
    let mut readback = AsyncCaptureReadback::new();

    let w = 64_u32;
    let h = 64_u32;
    let base_pixels = make_solid_rgba(w, h, [20, 20, 20, 255]);

    let tint_region = srgb_tint();
    for format in [
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Bgra8UnormSrgb,
    ] {
        let (tex, view) = scene_texture(
            &ctx,
            (w, h),
            &base_pixels,
            ("kylver-test-blur-srgb", format),
        );

        pipeline.begin_frame();
        let mut enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-srgb-enc"),
            });
        let _ = pipeline
            .encode_region_backdrop(&ctx, &mut enc, &view, &view, format, (w, h), &tint_region)
            .expect("encode sRGB backdrop blur");
        ctx.queue().submit(Some(enc.finish()));

        let cap = readback
            .read_region_sync(&ctx, &tex, format, (w, h), CaptureCropRect::full(w, h))
            .expect("readback sRGB target");
        let px = pixel_at(&cap.rgba, w, 32, 32);
        assert!(
            px[0].abs_diff(128) <= 2 && px[1].abs_diff(64) <= 2 && px[2].abs_diff(191) <= 2,
            "sRGB target {format:?} must avoid double-gamma encoding (expected ~[128, 64, 191, 255], got {px:?})"
        );
    }

    // Non-finite channels in tint_rgba & shadow_color must sanitize cleanly to 0.0 (never NaN).
    let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &base_pixels);
    let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &base_pixels);
    let nan_region = nonfinite_panel();
    pipeline.begin_frame();
    let scene = Scene::new(&ctx, &scene_view, &target_view, (w, h));
    let nan_stats = scene.draw(
        &mut pipeline,
        Panels::Single(&nan_region),
        (
            "kylver-test-nan-sanitize",
            "encode sanitized non-finite region",
        ),
    );
    assert_eq!(nan_stats.shadow_passes_executed, 0);

    let cap_nan = scene.capture(&mut readback, &target_tex, "readback sanitized target");

    assert_eq!(
        pixel_at(&cap_nan.rgba, w, 32, 32),
        [0, 0, 0, 255],
        "non-finite tint channels must sanitize cleanly to 0.0"
    );
}

#[test]
fn half_res_backdrop_blur_handles_odd_output_dimensions_cleanly() {
    let (ctx, mut pipeline) = test_pipeline();

    let w = 255_u32;
    let h = 191_u32;
    let original = make_vertical_stripe_rgba(w, h, 4);
    let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &original);
    let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &original);

    let region = BackdropBlurRegion {
        rect: Rect::new(47.0, 35.0, 161.0, 121.0),
        corner_radii_px: [12.0; 4],
        blur_px: 12,
        ..BackdropBlurRegion::default()
    };

    let scene = Scene::new(&ctx, &scene_view, &target_view, (w, h));
    let stats = scene.draw(
        &mut pipeline,
        Panels::Cached(&region, (1, 1)),
        ("kylver-test-odd-dims-blur", "encode odd-dimension blur"),
    );

    assert_eq!(stats.blur_passes_executed, 2);
    assert_eq!(
        pipeline.scratch_dimensions(),
        Some((w.div_ceil(2), h.div_ceil(2)))
    );

    let mut readback = AsyncCaptureReadback::new();
    let captured = scene.capture(&mut readback, &target_tex, "readback odd-dims target");

    PixelComparison {
        rgba: &captured.rgba,
        original: &original,
        size: (w, h),
    }
    .assert_odd_blur();
}

#[test]
fn backdrop_blur_transformed_blurs_strictly_inside_rotated_scaled_panel_region() {
    use crate::direct_scanout::OutputTransform;

    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };

    // Physical target: 192 x 120 @ scale 1.5, Rotate90 (CCW) -> logical portrait 80 x 128.
    let phys_w = 192_u32;
    let phys_h = 120_u32;
    let logical_size = [80.0_f32, 128.0_f32];
    let scale = 1.5_f32;

    // High-contrast 4px vertical stripes in physical framebuffer space (alternating 0 and 255).
    let stripes = make_vertical_stripe_rgba(phys_w, phys_h, 4);
    let (scene_tex, scene_view) = create_scene_texture(&ctx, phys_w, phys_h, &stripes);

    // Logical panel at top-left of portrait space: (8, 8, 40, 32).
    // Under Wayland CCW Rotate90 @ 1.5x:
    //   px in [8*1.5, 40*1.5] = [12, 60] (width 48)
    //   py in [120 - 48*1.5, 120 - 8*1.5] = [48, 108] (height 60)
    let logical_panel = BackdropBlurRegion {
        rect: Rect::new(8.0, 8.0, 40.0, 32.0),
        corner_radii_px: [0.0; 4],
        blur_px: 10,
        opacity_u8: 0,
        tint_rgba: [0.0, 0.0, 0.0, 0.0],
        ..BackdropBlurRegion::default()
    };

    let mut pipeline = BackdropBlurPipeline::new();
    pipeline.begin_frame();
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-test-rotated-scaled-blur"),
        });
    let stats = pipeline
        .encode_region_backdrop_transformed(
            &ctx,
            &mut encoder,
            &scene_view,
            None,
            &scene_view,
            wgpu::TextureFormat::Rgba8Unorm,
            (phys_w, phys_h),
            logical_size,
            scale,
            OutputTransform::Rotate90,
            &logical_panel,
        )
        .expect("encode rotated/scaled backdrop blur");
    ctx.queue().submit(Some(encoder.finish()));
    assert_eq!(stats.blur_passes_executed, 2);

    let mut readback = AsyncCaptureReadback::new();
    let captured = readback
        .read_region_sync(
            &ctx,
            &scene_tex,
            wgpu::TextureFormat::Rgba8Unorm,
            (phys_w, phys_h),
            CaptureCropRect::full(phys_w, phys_h),
        )
        .expect("readback rotated/scaled blur");

    PixelComparison {
        rgba: &captured.rgba,
        original: &stripes,
        size: (phys_w, phys_h),
    }
    .assert_rotated_panel();
}

fn assert_zero_work(stats: BlurPassStats, (w, h): (u32, u32)) {
    assert_eq!(stats.blur_passes_executed, 0);
    assert_eq!(stats.shadow_passes_executed, 0);
    assert_eq!(stats.total_blur_pixels, 0);
    assert_eq!(stats.output_pixels, u64::from(w) * u64::from(h));
}

fn assert_half_resolution_scratch(pipeline: &BackdropBlurPipeline, (w, h): (u32, u32)) {
    assert!(pipeline.has_scratch_textures());
    assert_eq!(
        pipeline.scratch_dimensions(),
        Some((w.div_ceil(2), h.div_ceil(2)))
    );
    assert_eq!(pipeline.scratch_allocation_count(), 1);
}

fn check_invisible(scene: &Scene<'_>) {
    // 3. Invisible non-blurred region (blur_px == 0 && opacity_u8 == 0) executes 0 passes.
    let mut fresh = BackdropBlurPipeline::new();
    let invisible = BackdropBlurRegion {
        rect: Rect::new(64.0, 64.0, 128.0, 128.0),
        corner_radii_px: [12.0; 4],
        blur_px: 0,
        opacity_u8: 0,
        tint_rgba: [1.0, 0.0, 0.0, 1.0],
        shadow_radius_px: 12.0,
        shadow_offset: [0.0, 4.0],
        shadow_color: [0.0, 0.0, 0.0, 0.75],
    };
    let stats_3 = scene.draw(
        &mut fresh,
        Panels::Single(&invisible),
        ("kylver-test-invisible-region", "encode invisible region"),
    );
    assert_eq!(stats_3.blur_passes_executed, 0);
    assert_eq!(stats_3.shadow_passes_executed, 0);
    assert!(!fresh.has_scratch_textures());
}

fn srgb_tint() -> BackdropBlurRegion {
    // Mid-tone sRGB tint `[0.5, 0.25, 0.75, 1.0]` -> expected encoded sRGB bytes `[128, 64, 191]`.
    // Without sRGB->linear conversion, hardware sRGB encoding would double-gamma to `[187, 137, 223]`!
    BackdropBlurRegion {
        rect: Rect::new(8.0, 8.0, 48.0, 48.0),
        corner_radii_px: [0.0; 4],
        blur_px: 4,
        opacity_u8: 255,
        tint_rgba: [0.5, 0.25, 0.75, 1.0],
        shadow_radius_px: 0.0,
        shadow_offset: [0.0, 0.0],
        shadow_color: [0.0, 0.0, 0.0, 0.0],
    }
}

fn clear_panel() -> BackdropBlurRegion {
    BackdropBlurRegion {
        rect: Rect::new(64.0, 64.0, 128.0, 128.0),
        corner_radii_px: [12.0; 4],
        blur_px: 12,
        opacity_u8: 0,
        tint_rgba: [1.0, 0.0, 0.0, 1.0],
        shadow_radius_px: 12.0,
        shadow_offset: [0.0, 4.0],
        shadow_color: [0.0, 0.0, 0.0, 0.75],
    }
}

fn nonfinite_panel() -> BackdropBlurRegion {
    BackdropBlurRegion {
        rect: Rect::new(8.0, 8.0, 48.0, 48.0),
        corner_radii_px: [f32::NAN; 4],
        blur_px: 4,
        tint_rgba: [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.0],
        shadow_radius_px: 6.0,
        shadow_offset: [0.0, 2.0],
        shadow_color: [f32::NAN, 0.0, 0.0, f32::NAN],
        ..BackdropBlurRegion::default()
    }
}

#[test]
fn per_corner_blur_keeps_top_square_and_rounds_bottom_corners() {
    let (ctx, mut pipeline) = test_pipeline();
    let w = 120_u32;
    let h = 120_u32;
    let scene_pixels = make_solid_rgba(w, h, [0, 0, 0, 255]);
    let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &scene_pixels);
    let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &scene_pixels);
    let region = BackdropBlurRegion {
        rect: Rect::new(10.0, 10.0, 100.0, 100.0),
        corner_radii_px: [0.0, 0.0, 20.0, 20.0],
        blur_px: 8,
        opacity_u8: 255,
        tint_rgba: [1.0, 0.0, 0.0, 1.0],
        ..BackdropBlurRegion::default()
    };
    let scene = Scene::new(&ctx, &scene_view, &target_view, (w, h));
    let _ = scene.draw(
        &mut pipeline,
        Panels::Single(&region),
        ("kylver-test-per-corner-blur", "encode per-corner blur"),
    );
    let out = crate::readback_texture_rgba(&ctx, &target_tex, w, h).expect("readback");
    assert_eq!(
        pixel_at(&out, w, 10, 10)[0],
        255,
        "TL square must stay tinted"
    );
    assert_eq!(
        pixel_at(&out, w, 109, 10)[0],
        255,
        "TR square must stay tinted"
    );
    assert_eq!(
        pixel_at(&out, w, 109, 109)[0],
        0,
        "BR rounded must stay clipped"
    );
    assert_eq!(
        pixel_at(&out, w, 10, 109)[0],
        0,
        "BL rounded must stay clipped"
    );
}
