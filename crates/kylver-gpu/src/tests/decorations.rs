// SPDX-License-Identifier: MIT

use crate::{PanelRenderOutput, VulkanHostContext};
use rune::render::Instance;

#[test]
fn decoration_host_renders_nine_slice_shadow_and_border_with_clear_interior_and_caches() {
    use rune::render::{KIND_RECT, KIND_SHADOW, NO_CLIP};

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = crate::DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");
    host.begin_frame();

    // 128x128 patch with a 64x64 window centered at (32, 32): punched-out outer glow + 4px blue border.
    let instances = vec![
        Instance {
            rect: [32.0, 32.0, 64.0, 64.0],
            radii: [8.0, 8.0, 8.0, 8.0],
            fill: [0.2, 0.5, 0.9, 0.7],
            border: [0.0; 4],
            params: [0.0, KIND_SHADOW, 6.0, 1.0],
            uv: [0.0, 0.0, 64.0, 64.0],
            clip: NO_CLIP,
            fade: [0; 4],
        },
        Instance {
            rect: [28.0, 28.0, 72.0, 72.0],
            radii: [12.0; 4],
            fill: [0.0; 4],
            border: [0.35, 0.65, 1.0, 1.0],
            params: [4.0, KIND_RECT, 0.5, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        },
    ];

    let (meta1, evicted) = host
        .ensure_nine_slice_patch(&ctx, 0xABCD, 128, 128, &instances, &[])
        .expect("render patch");
    assert!(meta1.rendered);
    assert!(evicted.is_empty());
    assert_eq!(host.render_count(), 1);

    let rgba = host
        .output(meta1.surface_id)
        .and_then(PanelRenderOutput::as_pixels)
        .expect("offscreen pixels");
    // Center of window (64, 64) must remain completely transparent (punched-out shadow + hollow border)
    let center_idx = ((64 * 128 + 64) * 4) as usize;
    assert_eq!(
        rgba[center_idx + 3],
        0,
        "interior center must be clear for translucent windows"
    );
    // Top border edge (64, 30) must be bright blue opaque
    let border_idx = ((30 * 128 + 64) * 4) as usize;
    assert!(
        rgba[border_idx + 2] > 180 && rgba[border_idx + 3] > 200,
        "expected bright blue border pixel, got {:?}",
        &rgba[border_idx..border_idx + 4]
    );
    // Outer glow halo (64, 22) outside the border must have non-zero alpha
    let halo_idx = ((22 * 128 + 64) * 4) as usize;
    assert!(
        rgba[halo_idx + 3] > 5,
        "expected outer glow alpha outside border, got {:?}",
        &rgba[halo_idx..halo_idx + 4]
    );

    // Cache hit must skip GPU work completely
    let (meta2, _) = host
        .ensure_nine_slice_patch(&ctx, 0xABCD, 128, 128, &instances, &[])
        .expect("cache hit");
    assert!(!meta2.rendered);
    assert_eq!(host.render_count(), 1);
}

#[test]
fn decoration_host_renders_conic_gradient_ring_via_effect_hook_with_clear_interior() {
    use kylver_core::{MAX_DECORATION_GRADIENT_STOPS, WindowId};
    use rune::render::{KIND_EFFECT, NO_CLIP};

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = crate::DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");

    let mut stops = [(0.0_f32, [0.0_f32; 4]); MAX_DECORATION_GRADIENT_STOPS];
    stops[0] = (0.0, [1.0, 0.2, 0.4, 1.0]);
    stops[1] = (0.5, [0.2, 0.9, 0.6, 1.0]);
    stops[2] = (1.0, [1.0, 0.2, 0.4, 1.0]);

    let effects = vec![crate::GradientRingDraw {
        rect: [8.0, 8.0, 112.0, 112.0],
        radii: [-12.0; 4],
        widths: [4.0; 4],
        is_conic: true,
        angle_rad: 0.75,
        stop_count: 3,
        stops,
    }];
    let instances = vec![Instance {
        rect: [8.0, 8.0, 112.0, 112.0],
        radii: [-12.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [0.0, 0.0, 0.0, 0.0],
        params: [0.0, KIND_EFFECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }];

    let meta = host
        .render_window_full_frame(&ctx, WindowId(3), 1, 0x1234, 128, 128, &instances, &effects)
        .expect("render conic gradient ring");
    assert!(meta.rendered);
    assert_eq!(meta.target_width, 128);
    assert_eq!(meta.target_height, 128);

    let rgba = host
        .output(meta.surface_id)
        .and_then(PanelRenderOutput::as_pixels)
        .expect("gradient pixels");
    // Center must be clear
    let center_idx = ((64 * 128 + 64) * 4) as usize;
    assert_eq!(
        rgba[center_idx + 3],
        0,
        "gradient ring center must be clear"
    );
    // Top border edge (64, 10) must be opaque colored
    let edge_idx = ((10 * 128 + 64) * 4) as usize;
    assert!(
        rgba[edge_idx + 3] > 200,
        "expected opaque gradient border pixel at (64, 10), got {:?}",
        &rgba[edge_idx..edge_idx + 4]
    );
}

fn render_fx_test_frame(
    host: &mut crate::DecorationRenderHost,
    ctx: &VulkanHostContext,
    window_and_cache: (u64, u8, u64),
    draw: crate::PlasmaBorderDraw,
) -> Vec<u8> {
    use kylver_core::{PLASMA_EFFECT_MARK_BASE, WindowId};
    use rune::render::{KIND_EFFECT, NO_CLIP};

    let (win_id, pass_tag, cache_key) = window_and_cache;
    let mark = PLASMA_EFFECT_MARK_BASE;
    let instances = [Instance {
        rect: draw.rect,
        radii: [10.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [
            (mark & 0xffff) as f32,
            ((mark >> 16) & 0xffff) as f32,
            0.0,
            0.0,
        ],
        params: [0.0, KIND_EFFECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }];
    let effects = [draw];
    let meta = host
        .render_window_full_frame_with_effects(
            ctx,
            crate::WindowFullFrameDraw {
                window_id: WindowId(win_id),
                pass_tag,
                cache_key,
                size: (256, 256),
                instances: &instances,
                effects: crate::BorderOverlayEffects {
                    gradients: &[],
                    plasma: &effects,
                },
            },
        )
        .expect("render border fx frame");
    host.output(meta.surface_id)
        .and_then(PanelRenderOutput::as_pixels)
        .expect("fx pixels")
        .to_vec()
}

fn count_lit_rect(rgba: &[u8], xs: std::ops::Range<usize>, ys: std::ops::Range<usize>) -> usize {
    ys.flat_map(|y| xs.clone().map(move |x| (y * 256 + x) * 4))
        .filter(|&idx| is_lit_plasma_pixel(&rgba[idx..idx + 4]))
        .count()
}

fn is_lit_plasma_pixel(rgba: &[u8]) -> bool {
    rgba[3] > 20 && rgba[..3].iter().any(|&c| c > 30)
}

fn fx_draw(kind: crate::BorderFxKind, time: f32) -> crate::PlasmaBorderDraw {
    match kind {
        crate::BorderFxKind::PlasmaLightning => crate::PlasmaBorderDraw {
            kind,
            rect: [44.0, 44.0, 168.0, 168.0],
            radii: [10.0; 4],
            color: [0.45, 0.78, 0.96, 1.0],
            thickness: 3.0,
            opacity: 1.0,
            intensity: 1.0,
            time,
            seed: 19,
            is_light: false,
        },
        crate::BorderFxKind::Fire => crate::PlasmaBorderDraw {
            kind,
            rect: [40.0, 88.0, 176.0, 128.0],
            radii: [12.0; 4],
            color: [0.98, 0.42, 0.12, 1.0],
            thickness: 4.0,
            opacity: 1.0,
            intensity: 1.0,
            time,
            seed: 29,
            is_light: false,
        },
        crate::BorderFxKind::LiquidMetal => crate::PlasmaBorderDraw {
            kind,
            rect: [36.0, 44.0, 184.0, 168.0],
            radii: [14.0; 4],
            color: [0.84, 0.88, 0.94, 1.0],
            thickness: 8.0,
            opacity: 1.0,
            intensity: 1.0,
            time,
            seed: 37,
            is_light: false,
        },
    }
}

#[test]
fn decoration_host_renders_plasma_lightning_border_via_rune_fx_and_animates() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = crate::DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");

    let frame_a = render_fx_test_frame(
        &mut host,
        &ctx,
        (9, 1, 0x2001),
        fx_draw(crate::BorderFxKind::PlasmaLightning, 0.25),
    );
    let lit_outer = count_lit_rect(&frame_a, 60..196, 20..42);
    assert!(
        lit_outer > 200,
        "expected luminous plasma/lightning pixels outside top edge, got {lit_outer}"
    );

    let frame_b = render_fx_test_frame(
        &mut host,
        &ctx,
        (9, 1, 0x2002),
        fx_draw(crate::BorderFxKind::PlasmaLightning, 1.15),
    );
    assert_ne!(
        frame_a, frame_b,
        "plasma lightning animation must vary across timestamps"
    );

    host.handle_gpu_reset(&ctx).expect("gpu reset");
    let frame_after_reset = render_fx_test_frame(
        &mut host,
        &ctx,
        (9, 1, 0x2003),
        fx_draw(crate::BorderFxKind::PlasmaLightning, 0.25),
    );
    let lit_after_reset = count_lit_rect(&frame_after_reset, 60..196, 20..42);
    assert!(
        lit_after_reset > 200,
        "plasma pipeline must recover cleanly after GPU reset, got {lit_after_reset}"
    );
}

#[test]
fn plasma_border_respects_color_alpha_and_sanitizes_non_finite_inputs() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = crate::DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");
    let draw = crate::PlasmaBorderDraw {
        radii: [f32::NAN; 4],
        color: [0.45, 0.78, 0.96, 0.0],
        thickness: f32::INFINITY,
        intensity: f32::NAN,
        time: f32::NEG_INFINITY,
        seed: 0,
        ..fx_draw(crate::BorderFxKind::PlasmaLightning, 0.0)
    };
    let pixels = render_fx_test_frame(&mut host, &ctx, (10, 1, 0x2010), draw);
    let lit = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| is_lit_plasma_pixel(*px))
        .count();
    assert_eq!(lit, 0, "zero color alpha must produce no lit plasma pixels");
}

#[test]
fn decoration_host_renders_fire_top_border_only_above_top_edge_and_animates() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = crate::DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");

    let frame_a = render_fx_test_frame(
        &mut host,
        &ctx,
        (11, 0, 0x3001),
        fx_draw(crate::BorderFxKind::Fire, 0.35),
    );
    let lit_above_top = count_lit_rect(&frame_a, 64..192, 46..86);
    let lit_below_bottom = count_lit_rect(&frame_a, 64..192, 220..250);
    assert!(
        lit_above_top > 300,
        "expected luminous fire pixels above top edge, got {lit_above_top}"
    );
    assert_eq!(
        lit_below_bottom, 0,
        "fire border must burn only along the top edge, got {lit_below_bottom} pixels below bottom"
    );

    let frame_b = render_fx_test_frame(
        &mut host,
        &ctx,
        (11, 0, 0x3002),
        fx_draw(crate::BorderFxKind::Fire, 1.25),
    );
    assert_ne!(
        frame_a, frame_b,
        "fire flames must animate across timestamps"
    );

    let plasma_after_fire = render_fx_test_frame(
        &mut host,
        &ctx,
        (12, 1, 0x3003),
        fx_draw(crate::BorderFxKind::PlasmaLightning, 0.25),
    );
    assert!(
        count_lit_rect(&plasma_after_fire, 60..196, 20..42) > 200,
        "switching from 1-layer Fire to 2-layer PlasmaLightning must update slot ranges cleanly"
    );
}

#[test]
fn decoration_host_renders_liquid_metal_border_via_rune_fx_and_animates() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = crate::DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");

    let frame_a = render_fx_test_frame(
        &mut host,
        &ctx,
        (13, 1, 0x4001),
        fx_draw(crate::BorderFxKind::LiquidMetal, 0.25),
    );
    let lit_top = count_lit_rect(&frame_a, 60..196, 44..54);
    let lit_bottom = count_lit_rect(&frame_a, 60..196, 202..212);
    let lit_interior = count_lit_rect(&frame_a, 72..184, 80..176);
    assert!(
        lit_top > 300 && lit_bottom > 300,
        "expected bright metallic tube pixels on top ({lit_top}) and bottom ({lit_bottom}) edges"
    );
    assert_eq!(
        lit_interior, 0,
        "liquid metal border must leave the window interior clear, got {lit_interior}"
    );

    let frame_b = render_fx_test_frame(
        &mut host,
        &ctx,
        (13, 1, 0x4002),
        fx_draw(crate::BorderFxKind::LiquidMetal, 1.45),
    );
    assert_ne!(
        frame_a, frame_b,
        "liquid metal specular flow must animate across timestamps"
    );

    let square = render_fx_test_frame(
        &mut host,
        &ctx,
        (13, 1, 0x4003),
        crate::PlasmaBorderDraw {
            radii: [0.0; 4],
            ..fx_draw(crate::BorderFxKind::LiquidMetal, 0.25)
        },
    );
    let corner_lit = count_lit_rect(&square, 36..44, 44..52);
    assert!(
        corner_lit > 20,
        "square-corner liquid metal must light the 90-degree corner, got {corner_lit}"
    );

    let zero_alpha = render_fx_test_frame(
        &mut host,
        &ctx,
        (13, 1, 0x4004),
        crate::PlasmaBorderDraw {
            radii: [f32::NAN; 4],
            color: [0.84, 0.88, 0.94, 0.0],
            thickness: f32::INFINITY,
            time: f32::NAN,
            ..fx_draw(crate::BorderFxKind::LiquidMetal, 0.0)
        },
    );
    assert_eq!(count_lit_rect(&zero_alpha, 0..256, 0..256), 0);

    host.handle_gpu_reset(&ctx).expect("gpu reset");
    let after_reset = render_fx_test_frame(
        &mut host,
        &ctx,
        (13, 1, 0x4005),
        fx_draw(crate::BorderFxKind::PlasmaLightning, 0.25),
    );
    assert!(
        count_lit_rect(&after_reset, 60..196, 20..42) > 200,
        "switching from 1-layer LiquidMetal to 2-layer PlasmaLightning after GPU reset must render"
    );
}

#[test]
fn decoration_host_renders_single_edge_solid_borders_only_on_selected_edge() {
    use rune::render::{KIND_RECT, NO_CLIP};

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = crate::DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");
    host.begin_frame();

    let edge_samples = [
        ("top", [4.0, 0.0, 0.0, 0.0], (64usize, 30usize)),
        ("right", [0.0, 4.0, 0.0, 0.0], (97usize, 64usize)),
        ("bottom", [0.0, 0.0, 4.0, 0.0], (64usize, 97usize)),
        ("left", [0.0, 0.0, 0.0, 4.0], (30usize, 64usize)),
    ];

    for (idx, &(name, widths, _)) in edge_samples.iter().enumerate() {
        let instances = [Instance {
            rect: [28.0, 28.0, 72.0, 72.0],
            radii: [0.0; 4],
            fill: [0.0; 4],
            border: [0.35, 0.65, 1.0, 1.0],
            params: [4.0, KIND_RECT, 0.5, 1.0],
            uv: widths,
            clip: NO_CLIP,
            fade: [0; 4],
        }];
        let (meta, _) = host
            .ensure_nine_slice_patch(&ctx, 0xE000 + idx as u64, 128, 128, &instances, &[])
            .expect("render single-edge solid border");
        let rgba = host
            .output(meta.surface_id)
            .and_then(PanelRenderOutput::as_pixels)
            .expect("offscreen pixels");

        assert_single_lit_edge(rgba, 128, name, &edge_samples);
    }
}

fn assert_single_lit_edge(
    rgba: &[u8],
    stride: usize,
    expected: &str,
    samples: &[(&str, [f32; 4], (usize, usize))],
) {
    for &(sample_name, _, (x, y)) in samples {
        let offset = (y * stride + x) * 4;
        let alpha = rgba[offset + 3];
        if sample_name == expected {
            assert!(
                alpha > 200,
                "{expected} edge must be lit at ({x}, {y}), got {:?}",
                &rgba[offset..offset + 4]
            );
        } else {
            assert_eq!(
                alpha,
                0,
                "{expected} border must not draw on {sample_name} edge ({x}, {y}), got {:?}",
                &rgba[offset..offset + 4]
            );
        }
    }
    let center_offset = (64 * stride + 64) * 4;
    assert_eq!(
        rgba[center_offset + 3],
        0,
        "{expected} border interior must stay clear"
    );
}

#[test]
fn decoration_host_renders_single_edge_gradient_border_only_on_selected_edge() {
    use kylver_core::{MAX_DECORATION_GRADIENT_STOPS, WindowId};
    use rune::render::{KIND_EFFECT, NO_CLIP};

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = crate::DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");

    let mut stops = [(0.0_f32, [0.0_f32; 4]); MAX_DECORATION_GRADIENT_STOPS];
    stops[0] = (0.0, [1.0, 0.2, 0.4, 1.0]);
    stops[1] = (1.0, [0.2, 0.9, 0.6, 1.0]);

    let effects = [crate::GradientRingDraw {
        rect: [8.0, 8.0, 112.0, 112.0],
        radii: [0.0; 4],
        widths: [4.0, 0.0, 0.0, 0.0],
        is_conic: false,
        angle_rad: 0.0,
        stop_count: 2,
        stops,
    }];
    let instances = [Instance {
        rect: [8.0, 8.0, 112.0, 112.0],
        radii: [0.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_EFFECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }];

    let meta = host
        .render_window_full_frame(&ctx, WindowId(4), 1, 0xE100, 128, 128, &instances, &effects)
        .expect("render single-edge gradient border");
    let rgba = host
        .output(meta.surface_id)
        .and_then(PanelRenderOutput::as_pixels)
        .expect("gradient pixels");

    let top = (10 * 128 + 64) * 4;
    assert!(
        rgba[top + 3] > 200,
        "top gradient edge must be opaque, got {:?}",
        &rgba[top..top + 4]
    );
    for (edge, (x, y)) in [
        ("right", (117usize, 64usize)),
        ("bottom", (64usize, 117usize)),
        ("left", (10usize, 64usize)),
        ("center", (64usize, 64usize)),
    ] {
        let off = (y * 128 + x) * 4;
        assert_eq!(
            rgba[off + 3],
            0,
            "top-only gradient border must not draw on {edge} ({x}, {y}), got {:?}",
            &rgba[off..off + 4]
        );
    }
}
