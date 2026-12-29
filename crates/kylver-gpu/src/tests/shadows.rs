// SPDX-License-Identifier: MIT

use crate::{DecorationRenderHost, PanelRenderOutput, VulkanHostContext};
use rune::render::{Instance, KIND_SHADOW, NO_CLIP};

#[test]
fn decoration_host_renders_smooth_uniform_punched_out_shadow_and_preserves_after_reset() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");
    host.begin_frame();

    // Realistic soft shadow (sigma = 14.0, blur = 28) with a punched-out 64x64 hole at (32, 32).
    let instances = [Instance {
        rect: [32.0, 38.0, 64.0, 64.0],
        radii: [12.0, 12.0, 12.0, 12.0],
        fill: [0.0, 0.0, 0.0, 0.45],
        border: [0.0; 4],
        params: [0.0, KIND_SHADOW, 14.0, 1.0],
        uv: [0.0, -6.0, 64.0, 64.0],
        clip: NO_CLIP,
        fade: [0; 4],
    }];

    let (meta, _) = host
        .ensure_nine_slice_patch(&ctx, 0xF001, 128, 128, &instances, &[])
        .expect("render shadow patch");
    let rgba = host
        .output(meta.surface_id)
        .and_then(PanelRenderOutput::as_pixels)
        .expect("offscreen pixels");
    assert_smooth_uniform_shadow(rgba, 128);

    host.handle_gpu_reset(&ctx).expect("gpu reset");
    let (meta_reset, _) = host
        .ensure_nine_slice_patch(&ctx, 0xF001, 128, 128, &instances, &[])
        .expect("render shadow patch after reset");
    let rgba_reset = host
        .output(meta_reset.surface_id)
        .and_then(PanelRenderOutput::as_pixels)
        .expect("offscreen pixels after reset");
    assert_smooth_uniform_shadow(rgba_reset, 128);
}

fn assert_smooth_uniform_shadow(rgba: &[u8], stride: usize) {
    let alpha_at = |x: usize, y: usize| rgba[(y * stride + x) * 4 + 3];

    // Straight 4px center span (stretched in 9-slice) must be uniform with no dither streaks.
    for y in 0..32usize {
        let first = alpha_at(62, y);
        for x in 63..66usize {
            assert_eq!(
                alpha_at(x, y),
                first,
                "9-slice straight shadow span must be uniform at y={y}, x={x}"
            );
        }
    }

    // Falloff toward the top window edge must be monotonic (no TPDF oscillation).
    let falloff: Vec<u8> = (0..32usize).map(|y| alpha_at(64, y)).collect();
    assert!(
        falloff.windows(2).all(|w| w[1] >= w[0]),
        "shadow alpha falloff must be non-decreasing, got {falloff:?}"
    );
    // Analytic Gaussian tail stays light far from the edge (FlatCore feathered rect is ~25 here).
    assert!(
        falloff[16] > 0 && falloff[16] < 12,
        "expected smooth Gaussian tail alpha at y=16, got {}",
        falloff[16]
    );
    assert!(
        falloff[31] > 25,
        "expected visible shadow near top edge at y=31, got {}",
        falloff[31]
    );
    // Interior hole must stay completely transparent (FlatCore drops interior cutouts).
    assert_eq!(alpha_at(64, 64), 0, "punched-out center must be clear");
    assert_eq!(
        alpha_at(64, 34),
        0,
        "punched-out hole interior must be clear"
    );
}
