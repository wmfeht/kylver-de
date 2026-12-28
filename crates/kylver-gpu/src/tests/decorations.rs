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

fn render_plasma_test_frame(
    host: &mut crate::DecorationRenderHost,
    ctx: &VulkanHostContext,
    cache_key: u64,
    time: f32,
) -> Vec<u8> {
    use kylver_core::{PLASMA_EFFECT_MARK_BASE, WindowId};
    use rune::render::{KIND_EFFECT, NO_CLIP};

    let plasma = [crate::PlasmaBorderDraw {
        rect: [44.0, 44.0, 168.0, 168.0],
        radii: [10.0; 4],
        color: [0.45, 0.78, 0.96, 1.0],
        thickness: 3.0,
        opacity: 1.0,
        intensity: 1.0,
        time,
        seed: 19,
        is_light: false,
    }];
    let mark = PLASMA_EFFECT_MARK_BASE;
    let instances = [Instance {
        rect: [44.0, 44.0, 168.0, 168.0],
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
    let meta = host
        .render_window_full_frame_with_effects(
            ctx,
            crate::WindowFullFrameDraw {
                window_id: WindowId(9),
                pass_tag: 1,
                cache_key,
                size: (256, 256),
                instances: &instances,
                effects: crate::BorderOverlayEffects {
                    gradients: &[],
                    plasma: &plasma,
                },
            },
        )
        .expect("render plasma frame");
    host.output(meta.surface_id)
        .and_then(PanelRenderOutput::as_pixels)
        .expect("plasma pixels")
        .to_vec()
}

fn is_lit_plasma_pixel(rgba: &[u8]) -> bool {
    rgba[3] > 20 && rgba[..3].iter().any(|&c| c > 30)
}

#[test]
fn decoration_host_renders_plasma_lightning_border_via_rune_fx_and_animates() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = crate::DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");

    let frame_a = render_plasma_test_frame(&mut host, &ctx, 0x2001, 0.25);
    let lit_outer: usize = (20..42)
        .flat_map(|y| (60..196).map(move |x| (y * 256 + x) * 4))
        .filter(|&idx| is_lit_plasma_pixel(&frame_a[idx..idx + 4]))
        .count();
    assert!(
        lit_outer > 200,
        "expected luminous plasma/lightning pixels outside top edge, got {lit_outer}"
    );

    let frame_b = render_plasma_test_frame(&mut host, &ctx, 0x2002, 1.15);
    assert_ne!(
        frame_a, frame_b,
        "plasma lightning animation must vary across timestamps"
    );

    host.handle_gpu_reset(&ctx).expect("gpu reset");
    let frame_after_reset = render_plasma_test_frame(&mut host, &ctx, 0x2003, 0.25);
    let lit_after_reset: usize = (20..42)
        .flat_map(|y| (60..196).map(move |x| (y * 256 + x) * 4))
        .filter(|&idx| is_lit_plasma_pixel(&frame_after_reset[idx..idx + 4]))
        .count();
    assert!(
        lit_after_reset > 200,
        "plasma pipeline must recover cleanly after GPU reset, got {lit_after_reset}"
    );
}

#[test]
fn plasma_border_respects_color_alpha_and_sanitizes_non_finite_inputs() {
    use kylver_core::{PLASMA_EFFECT_MARK_BASE, WindowId};
    use rune::render::{KIND_EFFECT, NO_CLIP};

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = crate::DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");
    let plasma = [crate::PlasmaBorderDraw {
        rect: [44.0, 44.0, 168.0, 168.0],
        radii: [f32::NAN; 4],
        color: [0.45, 0.78, 0.96, 0.0],
        thickness: f32::INFINITY,
        opacity: 1.0,
        intensity: f32::NAN,
        time: f32::NEG_INFINITY,
        seed: 0,
        is_light: false,
    }];
    let mark = PLASMA_EFFECT_MARK_BASE;
    let instances = [Instance {
        rect: [44.0, 44.0, 168.0, 168.0],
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
    let meta = host
        .render_window_full_frame_with_effects(
            &ctx,
            crate::WindowFullFrameDraw {
                window_id: WindowId(10),
                pass_tag: 1,
                cache_key: 0x2010,
                size: (256, 256),
                instances: &instances,
                effects: crate::BorderOverlayEffects {
                    gradients: &[],
                    plasma: &plasma,
                },
            },
        )
        .expect("render zero-alpha plasma frame");
    let pixels = host
        .output(meta.surface_id)
        .and_then(PanelRenderOutput::as_pixels)
        .expect("pixels");
    let lit = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| is_lit_plasma_pixel(*px))
        .count();
    assert_eq!(lit, 0, "zero color alpha must produce no lit plasma pixels");
}
