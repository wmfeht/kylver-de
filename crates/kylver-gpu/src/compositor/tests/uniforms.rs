// SPDX-License-Identifier: MIT

use super::*;
use crate::wgpu;

#[test]
fn multi_pass_single_encoder_preserves_distinct_uniform_slots() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

    let target = render_target(
        &ctx,
        "kylver-multipass-target",
        (64, 32),
        wgpu::TextureFormat::Rgba8Unorm,
    );
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());

    let base_items = [solid(Rect::new(0.0, 0.0, 32.0, 32.0), [1.0, 0.0, 0.0, 1.0])];
    let overlay_items = [solid(
        Rect::new(32.0, 0.0, 32.0, 32.0),
        [0.0, 0.0, 1.0, 1.0],
    )];

    let base_frame = unscaled((64, 32), [0.0, 0.0, 0.0, 1.0], &base_items);
    let overlay_frame = unscaled((64, 32), [0.0, 0.0, 0.0, 0.0], &overlay_items);

    submit_layers(&ctx, &mut compositor, &view, [base_frame, overlay_frame]);
    let rgba = readback_texture_rgba(&ctx, &target, 64, 32).expect("readback multipass");
    assert_eq!(
        pixel_at(&rgba, 64, 16, 16),
        [255, 0, 0, 255],
        "left half must retain base pass red"
    );
    assert_eq!(
        pixel_at(&rgba, 64, 48, 16),
        [0, 0, 255, 255],
        "right half must show overlay pass blue"
    );
}

fn submit_layers(
    ctx: &VulkanHostContext,
    compositor: &mut SceneCompositor,
    view: &wgpu::TextureView,
    [base_frame, overlay_frame]: [SceneFrame<'_>; 2],
) {
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-multipass-encoder"),
        });
    let mut resources = SceneResources::default();
    compositor.begin_frame();
    compositor
        .encode_pass(
            ctx,
            &mut encoder,
            view,
            wgpu::TextureFormat::Rgba8Unorm,
            &base_frame,
            &mut resources,
            SceneLoadOp::Clear,
        )
        .expect("base pass");
    compositor
        .encode_pass(
            ctx,
            &mut encoder,
            view,
            wgpu::TextureFormat::Rgba8Unorm,
            &overlay_frame,
            &mut resources,
            SceneLoadOp::Load,
        )
        .expect("overlay pass");
    let _sub = ctx.queue().submit([encoder.finish()]);
}

#[test]
fn uniform_slab_grows_once_and_caches_multiple_target_formats() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

    // Create 80 solid rects (> initial 64-slot slab) so the slab grows once, then verify
    // steady-state frames perform zero grows.
    let items = grid(80, 0.0, [0.2, 0.8, 0.4, 1.0]);
    let frame = unscaled((40, 32), [0.0, 0.0, 0.0, 1.0], &items);
    let mut resources = SceneResources::default();
    let _ = compositor
        .render_offscreen_rgba(&ctx, &frame, &mut resources)
        .expect("render 80 quads frame 1");
    assert_eq!(compositor.stats().draws_last_frame, 80);
    assert_eq!(compositor.stats().uniform_slab_grows_last_frame, 1);
    assert!(compositor.stats().uniform_slab_capacity >= 80);

    // Second 80-quad frame: zero slab reallocations!
    let _ = compositor
        .render_offscreen_rgba(&ctx, &frame, &mut resources)
        .expect("render 80 quads frame 2");
    assert_eq!(compositor.stats().uniform_slab_grows_last_frame, 0);

    check_target_formats(&ctx, &mut compositor, &items[0], &mut resources);
}

fn check_target_formats(
    ctx: &VulkanHostContext,
    compositor: &mut SceneCompositor,
    item: &SceneItem<'_>,
    resources: &mut SceneResources<'_>,
) {
    // Verify lazy pipeline creation for Bgra8Unorm, Rgba8UnormSrgb, Bgra8UnormSrgb targets.
    for format in [
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Bgra8UnormSrgb,
    ] {
        let target = render_target(ctx, "kylver-multiformat-target", (16, 16), format);
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-multiformat-enc"),
            });
        let single_item = [item.clone()];
        let small_frame = unscaled((16, 16), [0.0, 0.0, 0.0, 1.0], &single_item);
        compositor
            .encode_scene_pass(ctx, &mut encoder, &view, format, &small_frame, resources)
            .expect("encode multi-format pass");
        let _sub = ctx.queue().submit([encoder.finish()]);
    }
}

fn grid(count: u32, top: f32, color: [f32; 4]) -> Vec<SceneItem<'static>> {
    let mut items = Vec::with_capacity(count as usize);
    for i in 0..count {
        let x = (i % 10) as f32 * 4.0;
        let y = top + (i / 10) as f32 * 4.0;
        items.push(solid(Rect::new(x, y, 4.0, 4.0), color));
    }
    items
}

#[test]
fn multi_pass_mid_frame_slab_growth_and_premultiplied_clear_color() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

    let mut empty_res = SceneResources::default();

    check_clear(&ctx, &mut compositor, &mut empty_res);
    // 2. Multi-pass single-encoder mid-frame uniform slab growth:
    //    Pass 1 draws 50 red quads (fits inside initial 64-slot slab).
    //    Pass 2 draws 30 blue quads in the SAME CommandEncoder (50 + 30 = 80 > 64 -> slab
    //    grows mid-encoder!). Both Pass 1 and Pass 2 must render intact.
    let pass1_items = grid(50, 0.0, [1.0, 0.0, 0.0, 1.0]);
    let pass2_items = grid(30, 20.0, [0.0, 0.0, 1.0, 1.0]);
    let target = render_target(
        &ctx,
        "kylver-midframe-grow-target",
        (40, 32),
        wgpu::TextureFormat::Rgba8Unorm,
    );
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());

    let pass1_frame = unscaled((40, 32), [0.0, 0.0, 0.0, 1.0], &pass1_items);
    let pass2_frame = unscaled((40, 32), [0.0, 0.0, 0.0, 0.0], &pass2_items);

    submit_growth(
        &ctx,
        &mut compositor,
        Layers {
            view: &view,
            base: pass1_frame,
            overlay: pass2_frame,
        },
        &mut empty_res,
    );
    let rgba = readback_texture_rgba(&ctx, &target, 40, 32).expect("readback mid-frame grow");

    // Verify Pass 1 red quads (y in 0..20) and Pass 2 blue quads (y in 20..32) both rendered intact.
    for &(x, y) in &[(2, 2), (38, 2), (18, 10), (38, 18)] {
        assert_eq!(
            pixel_at(&rgba, 40, x, y),
            [255, 0, 0, 255],
            "pass 1 red quad at ({x}, {y}) must survive mid-frame slab growth"
        );
    }
    for &(x, y) in &[(2, 22), (38, 22), (18, 26), (38, 30)] {
        assert_eq!(
            pixel_at(&rgba, 40, x, y),
            [0, 0, 255, 255],
            "pass 2 blue quad at ({x}, {y}) must render cleanly after mid-frame slab growth"
        );
    }
}

fn check_clear(
    ctx: &VulkanHostContext,
    compositor: &mut SceneCompositor,
    empty_res: &mut SceneResources<'_>,
) {
    // 1. Verify straight-RGBA `SceneFrame::clear_color` is premultiplied on Clear.
    let clear_frame = SceneFrame {
        output_width: 16,
        output_height: 16,
        clear_color: [1.0, 0.5, 0.0, 0.5],
        items: &[],
        ..SceneFrame::default()
    };

    let cleared = compositor
        .render_offscreen_rgba(ctx, &clear_frame, empty_res)
        .expect("render premultiplied clear");
    let cp = pixel_at(&cleared, 16, 8, 8);
    assert!(
        cp[0].abs_diff(128) <= 2
            && cp[1].abs_diff(64) <= 2
            && cp[2] == 0
            && cp[3].abs_diff(128) <= 2,
        "straight clear_color [1.0, 0.5, 0.0, 0.5] must clear to premultiplied (~128, ~64, 0, ~128), got {cp:?}"
    );
}

struct Layers<'a> {
    view: &'a wgpu::TextureView,
    base: SceneFrame<'a>,
    overlay: SceneFrame<'a>,
}

fn submit_growth(
    ctx: &VulkanHostContext,
    compositor: &mut SceneCompositor,
    layers: Layers<'_>,
    empty_res: &mut SceneResources<'_>,
) {
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-midframe-grow-enc"),
        });
    compositor.begin_frame();
    compositor
        .encode_pass(
            ctx,
            &mut encoder,
            layers.view,
            wgpu::TextureFormat::Rgba8Unorm,
            &layers.base,
            empty_res,
            SceneLoadOp::Clear,
        )
        .expect("pass 1");
    assert_eq!(compositor.stats().uniform_slab_grows_last_frame, 0);

    compositor
        .encode_pass(
            ctx,
            &mut encoder,
            layers.view,
            wgpu::TextureFormat::Rgba8Unorm,
            &layers.overlay,
            empty_res,
            SceneLoadOp::Load,
        )
        .expect("pass 2 triggering mid-frame slab growth");
    assert_eq!(compositor.stats().uniform_slab_grows_last_frame, 1);
    assert_eq!(compositor.stats().draws_last_frame, 80);

    let _sub = ctx.queue().submit([encoder.finish()]);
}
