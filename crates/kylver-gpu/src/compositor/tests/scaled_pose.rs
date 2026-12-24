// SPDX-License-Identifier: MIT

use super::hdr::encode_scene_to_f16;
use super::*;
use crate::compositor::{
    ALPHA_MODE_STRAIGHT, QuadColorUniforms, SceneQuadFlags, readback_texture_rgba_f32,
};
use kylver_core::hdr::rec709_to_bt2020_matrix;
use kylver_tokens::hdr::{DEFAULT_SDR_WHITE_NITS, SdrEotfMode, SdrToHdrConfig};

fn build_rgba8(width: u32, height: u32, pixel_fn: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            pixels.extend_from_slice(&pixel_fn(x, y));
        }
    }
    pixels
}

fn sdr_color_uniforms() -> QuadColorUniforms {
    let sdr_cfg = SdrToHdrConfig {
        eotf: SdrEotfMode::SrgbPiecewise,
        ..SdrToHdrConfig::default()
    };
    QuadColorUniforms::from_sdr_config(&sdr_cfg, rec709_to_bt2020_matrix(), ALPHA_MODE_STRAIGHT)
}

#[test]
fn downscale_filtering_averages_high_frequency_stripes_at_half_and_third_scale() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let stripes = build_rgba8(64, 64, |x, _| {
        let v = if x % 2 == 0 { 255 } else { 0 };
        [v, v, v, 255]
    });
    let (view, _tex) = create_rgba_texture(&ctx, 64, 64, &stripes);
    let ext = [external(1, &view)];
    let mut resources = SceneResources {
        external_views: &ext,
        ..SceneResources::default()
    };

    for scale in [0.5_f32, 0.33_f32] {
        let items = [SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(1),
            quad: SceneQuad::new(WindowPose {
                rect: Rect::new(0.0, 0.0, 64.0, 64.0),
                scale,
                anchor: Anchor { x: 0.0, y: 0.0 },
                ..WindowPose::default()
            }),
        }];
        let frame = unscaled((64, 64), [0.0; 4], &items);
        let rgba = compositor
            .render_offscreen_rgba(&ctx, &frame, &mut resources)
            .expect("render downscaled stripes");
        let (range, max_x) = if scale < 0.4 {
            (80..=176, ((64.0 * scale) as u32).saturating_sub(2))
        } else {
            (96..=160, ((64.0 * scale) as u32).saturating_sub(2))
        };
        let y = (32.0 * scale) as u32;
        let mut sum = 0_u32;
        let mut count = 0_u32;
        for x in 2..max_x {
            let p = pixel_at(&rgba, 64, x, y);
            assert!(
                range.contains(&p[0]),
                "scale={scale} x={x}: expected filtered mid-gray in {range:?}, got {p:?}"
            );
            sum += u32::from(p[0]);
            count += 1;
        }
        let mean = sum / count.max(1);
        assert!(
            (112..=144).contains(&mean),
            "scale={scale}: expected row mean near 128, got {mean}"
        );
    }
}

#[test]
fn downscale_filtering_clamps_taps_to_uv_crop_bounds() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let split = build_rgba8(64, 64, |x, _| {
        if x < 32 {
            [255, 0, 0, 255]
        } else {
            [0, 255, 0, 255]
        }
    });
    let (view, _tex) = create_rgba_texture(&ctx, 64, 64, &split);
    let ext = [external(1, &view)];
    let mut resources = SceneResources {
        external_views: &ext,
        ..SceneResources::default()
    };

    let mut quad = SceneQuad::new(WindowPose {
        rect: Rect::new(0.0, 0.0, 32.0, 64.0),
        scale: 0.35,
        anchor: Anchor { x: 0.0, y: 0.0 },
        ..WindowPose::default()
    });
    quad.uv_rect = Rect::new(0.0, 0.0, 0.5, 1.0);
    let items = [SceneItem::TexturedQuad {
        texture: SceneTextureKey::ExternalView(1),
        quad,
    }];
    let frame = unscaled((32, 32), [0.0; 4], &items);
    let rgba = compositor
        .render_offscreen_rgba(&ctx, &frame, &mut resources)
        .expect("render cropped downscaled quad");
    for y in 1..20 {
        for x in 1..11 {
            let p = pixel_at(&rgba, 32, x, y);
            assert_eq!(p[0], 255, "crop ({x},{y}) must remain red: {p:?}");
            assert_eq!(p[1], 0, "crop ({x},{y}) must not bleed green: {p:?}");
        }
    }
}

#[test]
fn hdr_downscale_filters_in_linear_light() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let sdr_color = sdr_color_uniforms();
    let checker = build_rgba8(64, 64, |x, y| {
        let v = if (x + y) % 2 == 0 { 255 } else { 0 };
        [v, v, v, 255]
    });
    let (checker_view, _checker_tex) = create_rgba_texture(&ctx, 64, 64, &checker);
    let ext = [external(1, &checker_view)];
    let mut resources = SceneResources {
        external_views: &ext,
        ..SceneResources::default()
    };

    for scale in [0.5_f32, 0.33_f32] {
        let items = [SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(1),
            quad: SceneQuad {
                color_uniforms: Some(sdr_color),
                ..SceneQuad::new(WindowPose {
                    rect: Rect::new(0.0, 0.0, 64.0, 64.0),
                    scale,
                    anchor: Anchor { x: 0.0, y: 0.0 },
                    ..WindowPose::default()
                })
            },
        }];
        let frame = SceneFrame {
            output_width: 64,
            output_height: 64,
            hdr_chrome: Some(sdr_color),
            items: &items,
            ..SceneFrame::default()
        };
        let (tex, _) = encode_scene_to_f16(&ctx, &mut compositor, &frame, &mut resources);
        let px = readback_texture_rgba_f32(&ctx, &tex, 64, 64).expect("readback hdr checker");
        let cx = (32.0 * scale) as usize;
        let cy = (32.0 * scale) as usize;
        let sample = px[cy * 64 + cx];
        let expected = 0.5 * DEFAULT_SDR_WHITE_NITS;
        assert!(
            (sample[0] - expected).abs() < 18.0,
            "scale={scale}: linear-light HDR downscale expected ~{expected} nits, got {sample:?}"
        );
    }
}

#[test]
fn hdr_downscale_avoids_straight_alpha_dark_fringe() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let sdr_color = sdr_color_uniforms();
    let edge_px = build_rgba8(64, 64, |x, _| {
        if x < 31 {
            [255, 255, 255, 255]
        } else {
            [0, 0, 0, 0]
        }
    });
    let (edge_view, _edge_tex) = create_rgba_texture(&ctx, 64, 64, &edge_px);
    let ext = [external(2, &edge_view)];
    let mut resources = SceneResources {
        external_views: &ext,
        ..SceneResources::default()
    };

    let items = [SceneItem::TexturedQuad {
        texture: SceneTextureKey::ExternalView(2),
        quad: SceneQuad {
            flags: SceneQuadFlags {
                straight_alpha: true,
                ..SceneQuadFlags::default()
            },
            color_uniforms: Some(sdr_color),
            ..SceneQuad::new(WindowPose {
                rect: Rect::new(0.0, 0.0, 64.0, 64.0),
                scale: 0.5,
                anchor: Anchor { x: 0.0, y: 0.0 },
                ..WindowPose::default()
            })
        },
    }];
    let frame = SceneFrame {
        output_width: 64,
        output_height: 64,
        clear_color: [0.0; 4],
        hdr_chrome: Some(sdr_color),
        items: &items,
        ..SceneFrame::default()
    };
    let (tex, _) = encode_scene_to_f16(&ctx, &mut compositor, &frame, &mut resources);
    let px = readback_texture_rgba_f32(&ctx, &tex, 64, 64).expect("readback hdr edge");
    let semi_transparent: Vec<_> = px
        .iter()
        .take(64 * 32)
        .filter(|p| p[3] > 0.1 && p[3] < 0.9)
        .collect();
    assert!(
        !semi_transparent.is_empty(),
        "expected filtered semi-transparent pixels along white/transparent edge"
    );
    for p in semi_transparent {
        let unpremul_r = p[0] / p[3];
        assert!(
            (unpremul_r - DEFAULT_SDR_WHITE_NITS).abs() < 2.0,
            "straight-alpha edge must not darken: unpremul={unpremul_r}, raw={p:?}"
        );
    }
}

fn count_aa_edge_pixels(rgba: &[u8], width: u32, height: u32) -> usize {
    let mut count = 0;
    for y in 0..height {
        for x in 0..width {
            let a = pixel_at(rgba, width, x, y)[3];
            if a > 0 && a < 255 {
                count += 1;
            }
        }
    }
    count
}

#[test]
fn rotated_sharp_quad_renders_analytical_aa_edges_in_sdr_and_hdr() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let pose = WindowPose {
        rect: Rect::new(32.0, 32.0, 64.0, 64.0),
        scale: 1.0,
        anchor: Anchor { x: 0.5, y: 0.5 },
        rotation: 0.35,
        ..WindowPose::default()
    };

    let sdr_items = [SceneItem::SolidRect {
        pose: pose.clone(),
        corner_radius_px: 0.0,
        color: [1.0, 1.0, 1.0, 1.0],
        clip_rect: None,
        color_uniforms: None,
    }];
    let mut resources = SceneResources::default();
    let sdr_rgba = compositor
        .render_offscreen_rgba(
            &ctx,
            &unscaled((128, 128), [0.0; 4], &sdr_items),
            &mut resources,
        )
        .expect("render rotated sdr quad");
    let sdr_aa = count_aa_edge_pixels(&sdr_rgba, 128, 128);
    assert!(
        sdr_aa >= 60,
        "expected smooth 1px AA pixels along rotated SDR quad edges, got {sdr_aa}"
    );
    assert_eq!(pixel_at(&sdr_rgba, 128, 64, 64), [255, 255, 255, 255]);
    assert_eq!(pixel_at(&sdr_rgba, 128, 4, 4), [0, 0, 0, 0]);

    let chrome = QuadColorUniforms::desktop_chrome_sdr(
        DEFAULT_SDR_WHITE_NITS,
        SdrEotfMode::Gamma22,
        ALPHA_MODE_STRAIGHT,
    );
    let hdr_items = [SceneItem::SolidRect {
        pose,
        corner_radius_px: 0.0,
        color: [1.0, 1.0, 1.0, 1.0],
        clip_rect: None,
        color_uniforms: Some(chrome),
    }];
    let hdr_frame = SceneFrame {
        output_width: 128,
        output_height: 128,
        clear_color: [0.0; 4],
        hdr_chrome: Some(chrome),
        items: &hdr_items,
        ..SceneFrame::default()
    };
    let (hdr_tex, _) = encode_scene_to_f16(&ctx, &mut compositor, &hdr_frame, &mut resources);
    let hdr_px = readback_texture_rgba_f32(&ctx, &hdr_tex, 128, 128).expect("readback rotated hdr");
    let hdr_aa = hdr_px.iter().filter(|p| p[3] > 0.01 && p[3] < 0.99).count();
    assert!(
        hdr_aa >= 60,
        "expected smooth 1px AA pixels along rotated HDR quad edges, got {hdr_aa}"
    );
}

#[test]
fn perspective_yaw_and_non_uniform_scale_render_with_foreshortening_in_sdr_and_hdr() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let pose = WindowPose {
        rect: Rect::new(32.0, 32.0, 64.0, 64.0),
        scale: 1.0,
        scale_x: 1.2,
        scale_y: 0.85,
        anchor: Anchor { x: 0.5, y: 0.5 },
        rotate_y: -0.55,
        perspective: 180.0,
        ..WindowPose::default()
    };

    let sdr_items = [SceneItem::SolidRect {
        pose: pose.clone(),
        corner_radius_px: 0.0,
        color: [1.0, 1.0, 1.0, 1.0],
        clip_rect: None,
        color_uniforms: None,
    }];
    let mut resources = SceneResources::default();
    let sdr_rgba = compositor
        .render_offscreen_rgba(
            &ctx,
            &unscaled((128, 128), [0.0; 4], &sdr_items),
            &mut resources,
        )
        .expect("render tilted sdr quad");
    // For rotate_y = -0.55, u.z = -sin(-0.55) > 0, so the right side (x > anchor) is closer
    // to the camera (taller vertical span) and the left side is farther (shorter span).
    let col_height = |x: u32| -> usize {
        (0..128_u32)
            .filter(|&y| pixel_at(&sdr_rgba, 128, x, y)[3] > 128)
            .count()
    };
    let left_h = col_height(46);
    let right_h = col_height(82);
    assert!(
        right_h > left_h + 4,
        "expected right edge closer/taller than left edge under yaw perspective: left={left_h}, right={right_h}"
    );
    assert!(count_aa_edge_pixels(&sdr_rgba, 128, 128) >= 40);

    let chrome = QuadColorUniforms::desktop_chrome_sdr(
        DEFAULT_SDR_WHITE_NITS,
        SdrEotfMode::Gamma22,
        ALPHA_MODE_STRAIGHT,
    );
    let hdr_items = [SceneItem::SolidRect {
        pose,
        corner_radius_px: 0.0,
        color: [1.0, 1.0, 1.0, 1.0],
        clip_rect: None,
        color_uniforms: Some(chrome),
    }];
    let hdr_frame = SceneFrame {
        output_width: 128,
        output_height: 128,
        clear_color: [0.0; 4],
        hdr_chrome: Some(chrome),
        items: &hdr_items,
        ..SceneFrame::default()
    };
    let (hdr_tex, _) = encode_scene_to_f16(&ctx, &mut compositor, &hdr_frame, &mut resources);
    let hdr_px = readback_texture_rgba_f32(&ctx, &hdr_tex, 128, 128).expect("readback tilted hdr");
    let hdr_col_height = |x: usize| -> usize {
        (0..128_usize)
            .filter(|&y| hdr_px[y * 128 + x][3] > 0.5)
            .count()
    };
    assert!(hdr_col_height(82) > hdr_col_height(46) + 4);
}

#[test]
fn degenerate_and_near_plane_poses_are_safely_skipped() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let edge_on = WindowPose {
        rect: Rect::new(32.0, 32.0, 64.0, 64.0),
        rotate_y: std::f32::consts::FRAC_PI_2,
        perspective: 200.0,
        ..WindowPose::default()
    };
    let near_plane = WindowPose {
        rect: Rect::new(32.0, 32.0, 200.0, 64.0),
        rotate_y: 1.0,
        perspective: 80.0,
        ..WindowPose::default()
    };
    let items = [
        SceneItem::SolidRect {
            pose: edge_on,
            corner_radius_px: 0.0,
            color: [1.0, 0.0, 0.0, 1.0],
            clip_rect: None,
            color_uniforms: None,
        },
        SceneItem::SolidRect {
            pose: near_plane,
            corner_radius_px: 0.0,
            color: [0.0, 1.0, 0.0, 1.0],
            clip_rect: None,
            color_uniforms: None,
        },
    ];
    let mut resources = SceneResources::default();
    let rgba = compositor
        .render_offscreen_rgba(
            &ctx,
            &unscaled((128, 128), [0.0; 4], &items),
            &mut resources,
        )
        .expect("render degenerate poses");
    assert!(rgba.iter().all(|&b| b == 0));
}

#[test]
fn tilted_quad_screen_space_uv_samples_backdrop_at_screen_position() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    // Left half red, right half blue in screen space.
    let backdrop = build_rgba8(128, 128, |x, _| {
        if x < 64 {
            [255, 0, 0, 255]
        } else {
            [0, 0, 255, 255]
        }
    });
    let (view, _tex) = create_rgba_texture(&ctx, 128, 128, &backdrop);
    let ext = [external(1, &view)];
    let mut resources = SceneResources {
        external_views: &ext,
        ..SceneResources::default()
    };
    let pose = WindowPose {
        rect: Rect::new(24.0, 24.0, 80.0, 80.0),
        rotate_y: 0.45,
        perspective: 240.0,
        ..WindowPose::default()
    };
    let mut quad = SceneQuad::new(pose);
    quad.flags.screen_space_uv = true;
    let items = [SceneItem::TexturedQuad {
        texture: SceneTextureKey::ExternalView(1),
        quad,
    }];
    let rgba = compositor
        .render_offscreen_rgba(
            &ctx,
            &unscaled((128, 128), [0.0; 4], &items),
            &mut resources,
        )
        .expect("render screen_space_uv tilted quad");
    // With screen-space UVs the midpoint split stays anchored at screen x = 64 regardless of tilt.
    let left_of_split = pixel_at(&rgba, 128, 56, 64);
    let right_of_split = pixel_at(&rgba, 128, 72, 64);
    assert!(
        left_of_split[0] > 200 && left_of_split[2] < 40,
        "{left_of_split:?}"
    );
    assert!(
        right_of_split[2] > 200 && right_of_split[0] < 40,
        "{right_of_split:?}"
    );
}

#[test]
fn set_screen_clip_scissors_tilted_quad_in_screen_space() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let pose = WindowPose {
        rect: Rect::new(16.0, 16.0, 96.0, 96.0),
        rotate_y: 0.35,
        perspective: 240.0,
        ..WindowPose::default()
    };
    let items = [
        SceneItem::SetScreenClip(Some(Rect::new(0.0, 48.0, 128.0, 80.0))),
        SceneItem::SolidRect {
            pose,
            corner_radius_px: 0.0,
            color: [0.0, 1.0, 0.0, 1.0],
            clip_rect: None,
            color_uniforms: None,
        },
        SceneItem::SetScreenClip(None),
    ];
    let mut resources = SceneResources::default();
    let rgba = compositor
        .render_offscreen_rgba(
            &ctx,
            &unscaled((128, 128), [0.0; 4], &items),
            &mut resources,
        )
        .expect("render clipped tilted quad");
    assert_eq!(pixel_at(&rgba, 128, 64, 32), [0, 0, 0, 0]);
    assert_eq!(pixel_at(&rgba, 128, 64, 64), [0, 255, 0, 255]);
}
