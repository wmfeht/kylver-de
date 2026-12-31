// SPDX-License-Identifier: MIT

use super::*;
use crate::compositor::RoundedClipRect;

#[test]
fn sdf_corner_clipping_sharp_vs_rounded_with_smooth_aa_and_clamping() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

    let pose = WindowPose {
        rect: Rect::new(10.0, 10.0, 100.0, 100.0),
        ..WindowPose::default()
    };
    let mut resources = SceneResources::default();

    let mut render = |pose: WindowPose, corner_radius_px, label: &str| {
        let items = [SceneItem::SolidRect {
            pose,
            corner_radius_px,
            color: [1.0; 4],
            clip_rect: None,
            color_uniforms: None,
        }];
        compositor
            .render_offscreen_rgba(
                &ctx,
                &unscaled((120, 120), [0.0; 4], &items),
                &mut resources,
            )
            .expect(label)
    };
    // 1. Sharp corners (`corner_radius_px = 0.0`): corner pixel (10, 10) must be fully lit.
    let sharp_rgba = render(pose.clone(), 0.0, "render sharp rect");
    assert_eq!(pixel_at(&sharp_rgba, 120, 10, 10), [255, 255, 255, 255]);
    assert_eq!(pixel_at(&sharp_rgba, 120, 109, 109), [255, 255, 255, 255]);

    // 2. Rounded corners (`corner_radius_px = 24.0`):
    //    - Outer corner (10, 10) clipped to background [0, 0, 0, 0]
    //    - Interior center (60, 60) fully lit [255, 255, 255, 255]
    //    - Diagonal traversal from (10, 10) toward circle center (34, 34) is monotonically
    //      non-decreasing and exhibits an anti-aliased transition pixel (0 < alpha < 255).
    let rounded_rgba = render(pose.clone(), 24.0, "render rounded rect");
    assert_eq!(
        pixel_at(&rounded_rgba, 120, 10, 10),
        [0, 0, 0, 0],
        "outer top-left corner must be clipped to transparent"
    );
    assert_eq!(
        pixel_at(&rounded_rgba, 120, 109, 10),
        [0, 0, 0, 0],
        "outer top-right corner must be clipped to transparent"
    );
    assert_eq!(
        pixel_at(&rounded_rgba, 120, 60, 60),
        [255, 255, 255, 255],
        "interior center must be fully lit"
    );

    assert_rounded_aa(&rounded_rgba);
    // 3. Oversized radius (200% roundness, `corner_radius_px = 200.0` > half-size 50.0)
    //    must clamp cleanly to a 50px circle without inverting the SDF.
    let pill_rgba = render(pose, 200.0, "render clamped pill");
    assert_eq!(pixel_at(&pill_rgba, 120, 60, 60), [255, 255, 255, 255]);
    assert_eq!(pixel_at(&pill_rgba, 120, 15, 15), [0, 0, 0, 0]);
}

fn assert_rounded_aa(rounded_rgba: &[u8]) {
    let mut prev_alpha = 0_u8;
    for step in 0..=24_u32 {
        let p = pixel_at(rounded_rgba, 120, 10 + step, 10 + step);
        assert!(
            p[3] >= prev_alpha,
            "SDF AA alpha must increase monotonically along diagonal at step {step}: prev={prev_alpha}, cur={}",
            p[3]
        );
        prev_alpha = p[3];
    }
    assert_eq!(prev_alpha, 255, "circle center must reach full opacity");

    // Scan the 24x24 top-left corner quadrant for the 1px analytical AA band along the arc
    // (along a single 45-degree diagonal, step size sqrt(2) > 1.0 can hop over a 1px band).
    let mut aa_pixels = 0_usize;
    for y in 10..34_u32 {
        let mut row_prev = 0_u8;
        for x in 10..34_u32 {
            let alpha = pixel_at(rounded_rgba, 120, x, y)[3];
            assert!(
                alpha >= row_prev,
                "SDF AA alpha must increase monotonically across row y={y} at x={x}: prev={row_prev}, cur={alpha}"
            );
            if alpha > 0 && alpha < 255 {
                aa_pixels += 1;
            }
            row_prev = alpha;
        }
    }
    assert!(
        aa_pixels >= 10,
        "expected smooth intermediate AA band pixels along the rounded corner arc, got {aa_pixels}"
    );
}

fn clipped_quads() -> [SceneItem<'static>; 3] {
    let window_rect = Rect::new(10.0, 10.0, 100.0, 100.0);
    let window_clip = RoundedClipRect::new(window_rect, 20.0);

    // 1. Top-half subsurface `[10..110, 10..60]` clipped to the rounded window `[10..110, 10..110]`:
    //    - Top-left `(10, 10)` and top-right `(109, 10)` touch the window's rounded corners -> clipped!
    //    - Bottom-left `(10, 59)` and bottom-right `(109, 59)` are in the window interior -> SHARP!
    // 2. Interior green subsurface `[30..90, 30..80]` clipped to the same rounded window:
    //    - All 4 of its corners `(30, 30)`, `(89, 30)`, `(30, 79)`, `(89, 79)` -> SHARP!
    // 3. Degenerate zero-width clip rect must discard cleanly (not draw anything).
    let mut top_half_quad = SceneQuad::new(WindowPose {
        rect: Rect::new(10.0, 10.0, 100.0, 50.0),
        ..WindowPose::default()
    });
    top_half_quad.clip_rect = Some(window_clip);

    let mut interior_quad = SceneQuad::new(WindowPose {
        rect: Rect::new(30.0, 30.0, 60.0, 50.0),
        ..WindowPose::default()
    });
    interior_quad.clip_rect = Some(window_clip);

    let mut degenerate_quad = SceneQuad::new(WindowPose {
        rect: Rect::new(0.0, 0.0, 120.0, 120.0),
        ..WindowPose::default()
    });
    degenerate_quad.clip_rect = Some(RoundedClipRect::new(Rect::new(0.0, 0.0, 0.0, 50.0), 8.0));

    [
        SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(1),
            quad: top_half_quad,
        },
        SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(2),
            quad: interior_quad,
        },
        SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(1),
            quad: degenerate_quad,
        },
    ]
}

#[test]
fn rounded_clip_rect_clips_corner_subsurface_without_rounding_interior_edges_and_respects_transforms()
 {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

    let solid_red = [240_u8, 20, 20, 255].repeat(16 * 16);
    let solid_green = [20_u8, 235, 20, 255].repeat(16 * 16);
    let (red_view, _red_tex) = create_rgba_texture(&ctx, 16, 16, &solid_red);
    let (green_view, _green_tex) = create_rgba_texture(&ctx, 16, 16, &solid_green);

    let items = clipped_quads();
    let ext = [external(1, &red_view), external(2, &green_view)];
    let frame = unscaled((120, 120), [0.0, 0.0, 0.0, 0.0], &items);
    let mut resources = SceneResources {
        external_views: &ext,
        ..SceneResources::default()
    };
    let rgba = compositor
        .render_offscreen_rgba(&ctx, &frame, &mut resources)
        .expect("render clipped subsurfaces");

    assert_subsurfaces(&rgba);
    // 4. Verify RoundedClipRect follows a scaled + 90°-rotated child pose sharing parent pivot:
    //    Parent `[40..120, 40..120]` (80x80) centered at `(80, 80)`, scale = 0.5 -> screen `[60..100, 60..100]`,
    //    rotated 90° CW with radius 20 logical px (= 10 screen px).
    let mut transformed_quad = SceneQuad::new(WindowPose {
        rect: Rect::new(40.0, 40.0, 80.0, 80.0),
        scale: 0.5,
        anchor: Anchor { x: 0.5, y: 0.5 },
        rotation: FRAC_PI_2,
        ..WindowPose::default()
    });
    transformed_quad.clip_rect = Some(RoundedClipRect::new(
        Rect::new(40.0, 40.0, 80.0, 80.0),
        20.0,
    ));
    let tf_items = [SceneItem::TexturedQuad {
        texture: SceneTextureKey::ExternalView(1),
        quad: transformed_quad,
    }];
    let tf_frame = unscaled((160, 160), [0.0, 0.0, 0.0, 0.0], &tf_items);
    let tf_rgba = compositor
        .render_offscreen_rgba(&ctx, &tf_frame, &mut resources)
        .expect("render transformed clipped subsurface");
    assert_eq!(
        pixel_at(&tf_rgba, 160, 60, 60),
        [0, 0, 0, 0],
        "outer corner of scaled/rotated clipped quad must be discarded"
    );
    assert_eq!(
        pixel_at(&tf_rgba, 160, 80, 80),
        [240, 20, 20, 255],
        "center of scaled/rotated clipped quad must be lit"
    );
}

fn assert_subsurfaces(rgba: &[u8]) {
    // Top corners of top-half subsurface are outside the window's 20px rounded curve.
    assert_eq!(pixel_at(rgba, 120, 10, 10), [0, 0, 0, 0]);
    assert_eq!(pixel_at(rgba, 120, 109, 10), [0, 0, 0, 0]);
    // Bottom corners of top-half subsurface are on the straight side edges of the window -> SHARP red!
    assert_eq!(pixel_at(rgba, 120, 10, 59), [240, 20, 20, 255]);
    assert_eq!(pixel_at(rgba, 120, 109, 59), [240, 20, 20, 255]);
    // All 4 corners of interior green subsurface remain completely SHARP green!
    for &(x, y) in &[(30, 30), (89, 30), (30, 79), (89, 79)] {
        assert_eq!(
            pixel_at(rgba, 120, x, y),
            [20, 235, 20, 255],
            "interior subsurface corner ({x}, {y}) must stay sharp"
        );
    }
    // Outside the window remains transparent (degenerate clip drew nothing).
    assert_eq!(pixel_at(rgba, 120, 2, 2), [0, 0, 0, 0]);
}

#[test]
fn per_corner_quad_and_clip_radii_render_square_and_rounded_corners_in_sdr_and_hdr() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let white = [255_u8, 255, 255, 255].repeat(8 * 8);
    let (white_view, _white_tex) = create_rgba_texture(&ctx, 8, 8, &white);
    let ext = [external(1, &white_view)];
    let mut resources = SceneResources {
        external_views: &ext,
        ..SceneResources::default()
    };

    for (name, hdr) in [
        ("sdr", None),
        (
            "hdr",
            Some(crate::compositor::QuadColorUniforms::desktop_chrome_sdr(
                203.0,
                kylver_tokens::hdr::SdrEotfMode::SrgbPiecewise,
                crate::compositor::ALPHA_MODE_PREMULTIPLIED_ELECTRICAL,
            )),
        ),
    ] {
        // Mixed quad corner radii: TL=0, TR=0, BR=24, BL=24.
        let mut quad = SceneQuad::new(WindowPose {
            rect: Rect::new(10.0, 10.0, 100.0, 100.0),
            ..WindowPose::default()
        });
        quad.corner_radii_px = [0.0, 0.0, 24.0, 24.0];
        quad.color_uniforms = hdr;
        let items = [SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(1),
            quad,
        }];
        let rgba = compositor
            .render_offscreen_rgba(
                &ctx,
                &unscaled((120, 120), [0.0; 4], &items),
                &mut resources,
            )
            .expect("render mixed quad radii");
        assert_eq!(
            pixel_at(&rgba, 120, 10, 10),
            [255, 255, 255, 255],
            "{name} quad TL square"
        );
        assert_eq!(
            pixel_at(&rgba, 120, 109, 10),
            [255, 255, 255, 255],
            "{name} quad TR square"
        );
        assert_eq!(
            pixel_at(&rgba, 120, 109, 109),
            [0, 0, 0, 0],
            "{name} quad BR rounded"
        );
        assert_eq!(
            pixel_at(&rgba, 120, 10, 109),
            [0, 0, 0, 0],
            "{name} quad BL rounded"
        );

        // Mixed clip radii: TL=24, TR=0, BR=0, BL=24.
        let mut clipped = SceneQuad::new(WindowPose {
            rect: Rect::new(10.0, 10.0, 100.0, 100.0),
            ..WindowPose::default()
        });
        clipped.clip_rect = Some(RoundedClipRect::with_radii(
            Rect::new(10.0, 10.0, 100.0, 100.0),
            [24.0, 0.0, 0.0, 24.0],
        ));
        clipped.color_uniforms = hdr;
        let clip_items = [SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(1),
            quad: clipped,
        }];
        let clip_rgba = compositor
            .render_offscreen_rgba(
                &ctx,
                &unscaled((120, 120), [0.0; 4], &clip_items),
                &mut resources,
            )
            .expect("render mixed clip radii");
        assert_eq!(
            pixel_at(&clip_rgba, 120, 10, 10),
            [0, 0, 0, 0],
            "{name} clip TL rounded"
        );
        assert_eq!(
            pixel_at(&clip_rgba, 120, 109, 10),
            [255, 255, 255, 255],
            "{name} clip TR square"
        );
        assert_eq!(
            pixel_at(&clip_rgba, 120, 109, 109),
            [255, 255, 255, 255],
            "{name} clip BR square"
        );
        assert_eq!(
            pixel_at(&clip_rgba, 120, 10, 109),
            [0, 0, 0, 0],
            "{name} clip BL rounded"
        );
    }
}
