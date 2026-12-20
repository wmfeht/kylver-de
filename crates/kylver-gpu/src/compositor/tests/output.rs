// SPDX-License-Identifier: MIT

use super::*;

use crate::direct_scanout::OutputTransform;

type Corner = (f32, f32);

type Orientation = (OutputTransform, [f32; 2], Corner, Corner, Corner);
// Check corner mapping of logical top-left (0, 0), top-right (lw, 0), bottom-left (0, lh)
// for all 8 Wayland CCW wl_output::Transform orientations at fractional scale 1.5 on a
// 1920x1080 physical target.
const CASES: &[Orientation] = &[
    (
        OutputTransform::Normal,
        [1280.0, 720.0],
        (0.0, 0.0),
        (1.0, 0.0),
        (0.0, 1.0),
    ),
    (
        OutputTransform::Rotate90,
        [720.0, 1280.0],
        (0.0, 1.0),
        (0.0, 0.0),
        (1.0, 1.0),
    ),
    (
        OutputTransform::Rotate180,
        [1280.0, 720.0],
        (1.0, 1.0),
        (0.0, 1.0),
        (1.0, 0.0),
    ),
    (
        OutputTransform::Rotate270,
        [720.0, 1280.0],
        (1.0, 0.0),
        (1.0, 1.0),
        (0.0, 0.0),
    ),
    (
        OutputTransform::Flipped,
        [1280.0, 720.0],
        (1.0, 0.0),
        (0.0, 0.0),
        (1.0, 1.0),
    ),
    (
        OutputTransform::Flipped90,
        [720.0, 1280.0],
        (0.0, 0.0),
        (0.0, 1.0),
        (1.0, 0.0),
    ),
    (
        OutputTransform::Flipped180,
        [1280.0, 720.0],
        (0.0, 1.0),
        (1.0, 1.0),
        (0.0, 0.0),
    ),
    (
        OutputTransform::Flipped270,
        [720.0, 1280.0],
        (1.0, 1.0),
        (1.0, 0.0),
        (0.0, 1.0),
    ),
];

#[test]
fn output_ndc_basis_maps_all_eight_orientations_and_fractional_scales() {
    use crate::compositor::compute_output_ndc_basis;

    // Converts wgpu NDC `[nx, ny]` back to normalized physical `[px/pw, py/ph]` in `[0, 1]`.
    let ndc_to_phys_norm =
        |ndc: [f32; 2]| -> (f32, f32) { ((ndc[0] + 1.0) * 0.5, (1.0 - ndc[1]) * 0.5) };
    let assert_close = |actual: (f32, f32), expected: (f32, f32), label: &str| {
        assert!(
            (actual.0 - expected.0).abs() < 1e-5 && (actual.1 - expected.1).abs() < 1e-5,
            "{label}: expected {expected:?}, got {actual:?}"
        );
    };

    for &(transform, logical, exp_tl, exp_tr, exp_bl) in CASES {
        let basis = compute_output_ndc_basis(1920, 1080, logical, 1.5, transform);
        assert!((basis.effective_output_scale - 1.5).abs() < 1e-6);
        assert_close(
            ndc_to_phys_norm(basis.project_logical_point(0.0, 0.0)),
            exp_tl,
            &format!("{transform:?} TL"),
        );
        assert_close(
            ndc_to_phys_norm(basis.project_logical_point(logical[0], 0.0)),
            exp_tr,
            &format!("{transform:?} TR"),
        );
        assert_close(
            ndc_to_phys_norm(basis.project_logical_point(0.0, logical[1])),
            exp_bl,
            &format!("{transform:?} BL"),
        );

        // Derived logical_size when [0.0, 0.0] matches explicit logical dimensions.
        let derived = compute_output_ndc_basis(1920, 1080, [0.0, 0.0], 1.5, transform);
        assert_close(
            (
                derived.effective_logical_size[0],
                derived.effective_logical_size[1],
            ),
            (logical[0], logical[1]),
            &format!("{transform:?} derived logical size"),
        );
    }

    // Clamping of fractional scales into 0.5..=4.0 and invalid scale fallback to 1.0.
    assert!(
        (compute_output_ndc_basis(1920, 1080, [0.0, 0.0], 0.25, OutputTransform::Normal)
            .effective_output_scale
            - 0.5)
            .abs()
            < 1e-6
    );
    assert!(
        (compute_output_ndc_basis(1920, 1080, [0.0, 0.0], 8.0, OutputTransform::Normal)
            .effective_output_scale
            - 4.0)
            .abs()
            < 1e-6
    );
    assert!(
        (compute_output_ndc_basis(1920, 1080, [0.0, 0.0], f32::NAN, OutputTransform::Normal)
            .effective_output_scale
            - 1.0)
            .abs()
            < 1e-6
    );
}

#[test]
fn color_matrix_uniforms_packing_identity_and_hidpi_ssd_surface_size() {
    use std::mem::size_of;

    use crate::compositor::ColorMatrixUniforms;
    assert_eq!(size_of::<ColorMatrixUniforms>(), 48);

    assert_identity_detection();
    let packed = ColorMatrixUniforms::from_row_major([1.0, 0.1, 0.2, 0.3, 0.8, 0.4, 0.5, 0.6, 0.7]);
    assert_eq!(packed.row0, [1.0, 0.1, 0.2, 0.0]);
    assert_eq!(packed.row1, [0.3, 0.8, 0.4, 0.0]);
    assert_eq!(packed.row2, [0.5, 0.6, 0.7, 0.0]);

    // Non-finite input sanitizes cleanly to exact identity rows.
    let sanitized = ColorMatrixUniforms::from_row_major([
        1.0,
        0.0,
        f32::INFINITY,
        0.0,
        1.0,
        0.0,
        0.0,
        0.0,
        1.0,
    ]);
    assert_eq!(sanitized.row0, [1.0, 0.0, 0.0, 0.0]);
    assert_eq!(sanitized.row1, [0.0, 1.0, 0.0, 0.0]);
    assert_eq!(sanitized.row2, [0.0, 0.0, 1.0, 0.0]);

    assert_hidpi_sizes();
}

fn assert_identity_detection() {
    use crate::compositor::{IDENTITY_COLOR_MATRIX, is_identity_color_matrix};
    assert!(is_identity_color_matrix(IDENTITY_COLOR_MATRIX));
    assert!(!is_identity_color_matrix([
        1.0, 0.0, 0.0, 0.0, 0.85, 0.0, 0.0, 0.0, 0.62,
    ]));
    assert!(!is_identity_color_matrix([
        f32::NAN,
        0.0,
        0.0,
        0.0,
        1.0,
        0.0,
        0.0,
        0.0,
        1.0,
    ]));
}

fn assert_hidpi_sizes() {
    use crate::compositor::hidpi_ssd_surface_size;
    // HiDPI SSD surface sizing rounds up via ceil(logical_dim * scale).
    for (width, height, scale, limit, expected) in [
        (100.0, 35.0, 1.5, 8192, (150, 53)),
        (101.0, 33.0, 1.25, 8192, (127, 42)),
        (5000.0, 100.0, 2.0, 4096, (4096, 200)),
        (0.0, -5.0, 2.0, 4096, (1, 1)),
    ] {
        assert_eq!(
            hidpi_ssd_surface_size(width, height, scale, limit),
            expected
        );
    }
}

#[test]
fn fractional_scale_1_5x_composites_quads_and_crisp_sdf_corners_at_exact_physical_coords() {
    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

    // 1920x1080 physical target at 1.5x fractional scale -> 1280x720 logical space.
    let phys_w = 1920_u32;
    let phys_h = 1080_u32;
    let logical_size = [1280.0_f32, 720.0_f32];
    let scale = 1.5_f32;

    // Logical quad at (100, 80, 200, 120) with 20px logical corner radius (= 30px physical):
    // Physical bounds: x in [150, 450), y in [120, 300).
    let items = [SceneItem::SolidRect {
        pose: WindowPose {
            rect: Rect::new(100.0, 80.0, 200.0, 120.0),
            ..WindowPose::default()
        },
        corner_radius_px: 20.0,
        color: [0.0, 1.0, 0.0, 1.0],
        clip_rect: None,
        color_uniforms: None,
    }];
    let frame = SceneFrame {
        output_width: phys_w,
        output_height: phys_h,
        logical_size,
        output_scale: scale,
        output_transform: OutputTransform::Normal,
        color_matrix: None,
        clear_color: [0.0, 0.0, 0.0, 1.0],
        hdr_chrome: None,
        items: &items,
    };
    let mut res = SceneResources::default();
    let rgba = compositor
        .render_offscreen_rgba(&ctx, &frame, &mut res)
        .expect("render 1920x1080 @ 1.5x");

    assert_eq!(compositor.stats().color_matrix_passes_last_frame, 0);

    // Center of physical rect (300, 210) must be solid green.
    // Just inside left/top straight edges away from corner arc: (152, 210), (300, 122).
    for (x, y) in [(300, 210), (152, 210), (300, 122)] {
        assert_eq!(pixel_at(&rgba, phys_w, x, y), [0, 255, 0, 255]);
    }

    assert_outside_edges(&rgba, phys_w);
    // Rounded corner check: top-left bounding corner (151, 121) is outside the 30px physical
    // corner radius arc (distance from arc center (180, 150) is ~41px > 30px) -> black!
    assert_eq!(pixel_at(&rgba, phys_w, 151, 121), [0, 0, 0, 255]);
    // Arc interior (165, 135): distance from (180, 150) is ~21.2px < 30px -> solid green!
    assert_eq!(pixel_at(&rgba, phys_w, 165, 135), [0, 255, 0, 255]);
}

fn assert_outside_edges(rgba: &[u8], phys_w: u32) {
    // Just outside left/right/top/bottom edges: (148, 210), (452, 210), (300, 118), (300, 302).
    for (x, y) in [(148, 210), (452, 210), (300, 118), (300, 302)] {
        assert_eq!(pixel_at(rgba, phys_w, x, y), [0, 0, 0, 255]);
    }
}

#[test]
fn output_transforms_rotate_90_180_270_and_flipped_map_top_left_quadrant_to_expected_corners() {
    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

    // 96 x 64 physical framebuffer at 1.0x scale.
    // Draw a bright red marker in the top-left logical quadrant `[0..24, 0..16]`.
    let phys_w = 96_u32;
    let phys_h = 64_u32;
    let items = [solid(Rect::new(0.0, 0.0, 24.0, 16.0), [1.0, 0.0, 0.0, 1.0])];

    // Expected physical sample inside the red 24x16 marker (chosen near the long 24px edge so
    // axis-swapped vs unswapped orientations at the same corner are uniquely distinguished)
    // and an opposite corner sample (black) for all 8 Wayland CCW OutputTransform orientations.
    let cases = &[
        // Normal: px in [0, 24], py in [0, 16]
        (OutputTransform::Normal, [96.0, 64.0], (20, 8), (8, 20)),
        // Rotate90 (CCW): px in [0, 16], py in [40, 64]
        (OutputTransform::Rotate90, [64.0, 96.0], (8, 44), (20, 56)),
        // Rotate180: px in [72, 96], py in [48, 64]
        (OutputTransform::Rotate180, [96.0, 64.0], (76, 56), (88, 44)),
        // Rotate270 (CCW): px in [80, 96], py in [0, 24]
        (OutputTransform::Rotate270, [64.0, 96.0], (88, 20), (76, 8)),
        // Flipped: px in [72, 96], py in [0, 16]
        (OutputTransform::Flipped, [96.0, 64.0], (76, 8), (88, 20)),
        // Flipped90 (CCW): px in [0, 16], py in [0, 24]
        (OutputTransform::Flipped90, [64.0, 96.0], (8, 20), (20, 8)),
        // Flipped180: px in [0, 24], py in [48, 64]
        (OutputTransform::Flipped180, [96.0, 64.0], (20, 56), (8, 44)),
        // Flipped270 (CCW): px in [80, 96], py in [40, 64]
        (
            OutputTransform::Flipped270,
            [64.0, 96.0],
            (88, 44),
            (76, 56),
        ),
    ];

    for &(transform, logical_size, red_px, black_px) in cases {
        let frame = SceneFrame {
            output_width: phys_w,
            output_height: phys_h,
            logical_size,
            output_scale: 1.0,
            output_transform: transform,
            color_matrix: None,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            hdr_chrome: None,
            items: &items,
        };
        let mut res = SceneResources::default();
        let rgba = compositor
            .render_offscreen_rgba(&ctx, &frame, &mut res)
            .expect("render transformed orientation");
        assert_eq!(
            pixel_at(&rgba, phys_w, red_px.0, red_px.1),
            [255, 0, 0, 255],
            "{transform:?}: expected red marker at {red_px:?}"
        );
        assert_eq!(
            pixel_at(&rgba, phys_w, black_px.0, black_px.1),
            [0, 0, 0, 255],
            "{transform:?}: expected black background at {black_px:?}"
        );
    }
}

#[test]
fn color_matrix_pass_attenuates_3400k_identically_and_none_or_identity_is_zero_pass_bit_exact() {
    use crate::compositor::IDENTITY_COLOR_MATRIX;

    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

    let items = [solid(Rect::new(4.0, 4.0, 24.0, 24.0), [1.0, 1.0, 1.0, 1.0])];

    // 1. Baseline with color_matrix = None: 0 extra passes.
    let base_frame = SceneFrame {
        output_width: 32,
        output_height: 32,
        logical_size: [32.0, 32.0],
        output_scale: 1.0,
        output_transform: OutputTransform::Normal,
        color_matrix: None,
        clear_color: [0.2, 0.4, 0.8, 1.0],
        hdr_chrome: None,
        items: &items,
    };
    let mut res = SceneResources::default();
    let baseline = compositor
        .render_offscreen_rgba(&ctx, &base_frame, &mut res)
        .expect("render baseline");
    assert_eq!(compositor.stats().color_matrix_passes_last_frame, 0);
    assert_eq!(pixel_at(&baseline, 32, 16, 16), [255, 255, 255, 255]);

    // 2. Identity color_matrix = Some(IDENTITY): 0 extra passes and bit-exact pixels.
    let id_frame = SceneFrame {
        color_matrix: Some(IDENTITY_COLOR_MATRIX),
        ..base_frame
    };
    let identity_out = compositor
        .render_offscreen_rgba(&ctx, &id_frame, &mut res)
        .expect("render identity matrix");
    assert_eq!(compositor.stats().color_matrix_passes_last_frame, 0);
    assert_eq!(
        identity_out, baseline,
        "identity color_matrix must leave pixels bit-exact"
    );

    // 3. Warm Night Light (~3400K Tanner Helland blackbody gains: R=1.0, G≈0.752, B≈0.486).
    let g_gain = 0.752_f32;
    let b_gain = 0.486_f32;
    let warm_3400k = [1.0, 0.0, 0.0, 0.0, g_gain, 0.0, 0.0, 0.0, b_gain];
    let warm_frame = SceneFrame {
        color_matrix: Some(warm_3400k),
        ..base_frame
    };
    let warm_out = compositor
        .render_offscreen_rgba(&ctx, &warm_frame, &mut res)
        .expect("render warm 3400K");
    assert_eq!(compositor.stats().color_matrix_passes_last_frame, 1);

    assert_warm_pixels(&warm_out, g_gain, b_gain);
}

fn assert_warm_pixels(warm_out: &[u8], g_gain: f32, b_gain: f32) {
    let white_warm = pixel_at(warm_out, 32, 16, 16);
    assert_eq!(white_warm[0], 255);
    let exp_g = (255.0 * g_gain).round() as i32;
    assert!(
        (i32::from(white_warm[1]) - exp_g).abs() <= 1,
        "expected warm green ~{exp_g}, got {}",
        white_warm[1]
    );
    let exp_b = (255.0 * b_gain).round() as i32;
    assert!(
        (i32::from(white_warm[2]) - exp_b).abs() <= 1,
        "expected warm blue ~{exp_b}, got {}",
        white_warm[2]
    );
    assert_eq!(white_warm[3], 255);

    // Background clear color (0.2, 0.4, 0.8) must ALSO be color-corrected by the post-composite
    // pass, matching hardware DRM CRTC CTM behavior.
    let bg_warm = pixel_at(warm_out, 32, 1, 1);
    let exp_bg_b = (0.8 * b_gain * 255.0).round() as i32;
    assert!(
        (i32::from(bg_warm[2]) - exp_bg_b).abs() <= 2,
        "expected warm background blue ~{exp_bg_b}, got {}",
        bg_warm[2]
    );
}

fn stripe_pixels((tex_w, tex_h): (u32, u32)) -> Vec<u8> {
    let mut stripes = Vec::with_capacity((tex_w * tex_h * 4) as usize);
    for _y in 0..tex_h {
        for x in 0..tex_w {
            let v = if x % 2 == 0 { 255_u8 } else { 0_u8 };
            stripes.extend_from_slice(&[v, v, v, 255]);
        }
    }

    stripes
}

#[test]
fn pixel_snapped_fractional_scale_quad_renders_crisp_1px_stripes_without_linear_blur() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

    // 1px alternating black/white vertical stripes (40x20 texels).
    let tex_w = 40_u32;
    let tex_h = 20_u32;

    let stripes = stripe_pixels((tex_w, tex_h));
    let (view, _tex) = create_rgba_texture(&ctx, tex_w, tex_h, &stripes);
    let ext = [external(1, &view)];
    let mut resources = SceneResources {
        external_views: &ext,
        ..SceneResources::default()
    };

    // Output: 160x100 physical at 1.25x fractional scale -> 128x80 logical.
    // 1. Unsnapped logical origin x = 10.0 lands at physical x = 12.5 -> linear sampler
    //    averages adjacent 0 and 255 columns into ~127 grey!
    let unsnapped_items = [SceneItem::TexturedQuad {
        texture: SceneTextureKey::ExternalView(1),
        quad: SceneQuad::new(WindowPose {
            rect: Rect::new(10.0, 10.0, tex_w as f32 / 1.25, tex_h as f32 / 1.25),
            ..WindowPose::default()
        }),
    }];
    let unsnapped_frame = SceneFrame {
        output_width: 160,
        output_height: 100,
        logical_size: [128.0, 80.0],
        output_scale: 1.25,
        output_transform: OutputTransform::Normal,
        color_matrix: None,
        clear_color: [0.0, 0.0, 0.0, 1.0],
        hdr_chrome: None,
        items: &unsnapped_items,
    };
    let unsnapped_rgba = compositor
        .render_offscreen_rgba(&ctx, &unsnapped_frame, &mut resources)
        .expect("render unsnapped");
    let blurry_px = pixel_at(&unsnapped_rgba, 160, 20, 20);
    assert!(
        blurry_px[0] > 60 && blurry_px[0] < 195,
        "control: unsnapped fractional physical origin 12.5 must blur 1px stripes into grey, got {blurry_px:?}"
    );

    // 2. Snapped logical origin `(10.0 * 1.25).round() / 1.25 = 10.4` (`13.0` physical) with
    //    1:1 buffer logical extent `(tex_w / 1.25, tex_h / 1.25)` renders exact 0/255 stripes!
    let snapped_x = (10.0_f32 * 1.25).round() / 1.25;
    let snapped_y = (10.0_f32 * 1.25).round() / 1.25;
    let snapped_items = [SceneItem::TexturedQuad {
        texture: SceneTextureKey::ExternalView(1),
        quad: SceneQuad::new(WindowPose {
            rect: Rect::new(
                snapped_x,
                snapped_y,
                tex_w as f32 / 1.25,
                tex_h as f32 / 1.25,
            ),
            ..WindowPose::default()
        }),
    }];
    let snapped_frame = SceneFrame {
        items: &snapped_items,
        ..unsnapped_frame
    };
    let snapped_rgba = compositor
        .render_offscreen_rgba(&ctx, &snapped_frame, &mut resources)
        .expect("render snapped");

    assert_stripes(&snapped_rgba, tex_w);
}

fn assert_stripes(snapped_rgba: &[u8], tex_w: u32) {
    for i in 0..tex_w {
        let px = pixel_at(snapped_rgba, 160, 13 + i, 20);
        let expected = if i % 2 == 0 { 255_u8 } else { 0_u8 };
        assert_eq!(
            px[0], expected,
            "snapped physical column {i} at 1.25x scale must be exact {expected} without blur, got {px:?}"
        );
    }
}
