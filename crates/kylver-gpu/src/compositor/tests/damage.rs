// SPDX-License-Identifier: MIT

use super::*;
use crate::wgpu;

use crate::compositor::{PhysicalRect, sanitize_scissor_rects};

#[test]
fn sanitize_scissor_rects_clamps_merges_overlaps_and_collapses_full_screen() {
    // Out-of-bounds and empty rects are dropped cleanly.
    let empty = sanitize_scissor_rects(
        &[
            PhysicalRect::new(0, 0, 0, 10),
            PhysicalRect::new(100, 100, 20, 20),
            PhysicalRect::new(200, 0, 50, 50),
        ],
        100,
        100,
    );
    assert!(empty.is_empty());

    // Overlapping + partially out-of-bounds rects clamp and merge into pairwise-disjoint rects.
    let merged = sanitize_scissor_rects(
        &[
            PhysicalRect::new(10, 10, 30, 30),
            PhysicalRect::new(25, 20, 30, 30),
            PhysicalRect::new(90, 90, 50, 50),
        ],
        100,
        100,
    );

    assert_merged(&merged);
    // Full-output coverage collapses to a single full-output rect.
    let full = sanitize_scissor_rects(
        &[
            PhysicalRect::new(0, 0, 60, 100),
            PhysicalRect::new(60, 0, 40, 100),
        ],
        100,
        100,
    );
    assert_eq!(full, vec![PhysicalRect::full(100, 100)]);
}

fn assert_merged(merged: &[PhysicalRect]) {
    assert_eq!(merged.len(), 2);
    assert!(merged.contains(&PhysicalRect::new(10, 10, 45, 40)));
    assert!(merged.contains(&PhysicalRect::new(90, 90, 10, 10)));
    assert!(!merged[0].intersects(merged[1]));
}

struct DamageScene<'a> {
    ctx: &'a VulkanHostContext,
    compositor: SceneCompositor,
    size: (u32, u32),
    label: &'static str,
}

impl DamageScene<'_> {
    fn target(&self, label: &str) -> (wgpu::Texture, wgpu::TextureView) {
        let tex = render_target(self.ctx, label, self.size, wgpu::TextureFormat::Rgba8Unorm);
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        (tex, view)
    }

    fn render(
        &mut self,
        view: &wgpu::TextureView,
        frame: &SceneFrame<'_>,
        damage: Option<&[PhysicalRect]>,
    ) {
        let ctx = self.ctx;
        let comp = &mut self.compositor;
        let mut resources = SceneResources::default();
        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some(self.label),
            });
        comp.begin_frame();
        comp.encode_pass_with_damage(
            ctx,
            &mut encoder,
            view,
            wgpu::TextureFormat::Rgba8Unorm,
            frame,
            &mut resources,
            SceneLoadOp::Clear,
            damage,
        )
        .expect("encode_pass_with_damage");
        let _ = ctx.queue().submit([encoder.finish()]);
    }

    fn check_transparent_clear(
        &mut self,
        (slot_b_tex, slot_b_view): &(wgpu::Texture, wgpu::TextureView),
        (ref_tex, ref_view): &(wgpu::Texture, wgpu::TextureView),
    ) {
        let (w, h) = self.size;
        // Transparent clear_color [0, 0, 0, 0] must also clear restored regions bit-for-bit via
        // BlendState::REPLACE (never blending over stale opaque pixels!).
        let clear_transparent = [0.0, 0.0, 0.0, 0.0];
        let items_trans_1 = [solid(
            Rect::new(20.0, 20.0, 40.0, 40.0),
            [1.0, 0.0, 0.0, 1.0],
        )];
        let frame_t1 = SceneFrame::new(w, h, clear_transparent, &items_trans_1);
        self.render(slot_b_view, &frame_t1, None);
        let frame_t2 = SceneFrame::new(w, h, clear_transparent, &[]);
        self.render(
            slot_b_view,
            &frame_t2,
            Some(&[PhysicalRect::new(20, 20, 40, 40)]),
        );
        self.render(ref_view, &frame_t2, None);
        let trans_partial = readback_texture_rgba(self.ctx, slot_b_tex, w, h).expect("readback t2");
        let trans_ref = readback_texture_rgba(self.ctx, ref_tex, w, h).expect("readback ref t2");
        assert_eq!(
            trans_partial, trans_ref,
            "transparent clear_color inside partial scissor must replace pixels to exact zero"
        );
    }
}

#[test]
fn partial_scissor_compositing_matches_full_frame_across_buffer_ages_1_and_2() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let (w, h) = (160_u32, 120_u32);

    let mut scene = DamageScene {
        ctx: &ctx,
        compositor,
        size: (w, h),
        label: "partial-test-encoder",
    };
    // 2-buffer swapchain (slot_a, slot_b) + reference full-frame target.
    let (slot_a_tex, slot_a_view) = scene.target("partial-slot-a");
    let slot_b = scene.target("partial-slot-b");
    let reference = scene.target("partial-ref");

    let (_, slot_b_view) = &slot_b;
    let (ref_tex, ref_view) = &reference;
    let clear = [0.12, 0.18, 0.28, 1.0];

    // Frame 1 (slot A, buffer_age = 0 -> full render):
    // Static left window + movable window at (50, 20) + translucent overlay badge.
    let static_win = solid(Rect::new(8.0, 10.0, 32.0, 90.0), [0.85, 0.20, 0.20, 1.0]);
    let movable_f1 = solid(Rect::new(50.0, 20.0, 40.0, 30.0), [0.15, 0.75, 0.30, 1.0]);
    let overlay_f1 = solid(Rect::new(70.0, 30.0, 40.0, 40.0), [0.20, 0.40, 0.95, 0.5]);
    let items_f1 = [static_win.clone(), movable_f1, overlay_f1.clone()];
    let frame1 = SceneFrame::new(w, h, clear, &items_f1);
    scene.render(&slot_a_view, &frame1, None);
    assert_eq!(scene.compositor.stats().partial_passes_last_frame, 0);

    // Frame 2 (slot B, buffer_age = 0 -> full render):
    // Movable window moves from (50, 20, 40, 30) to (64, 24, 40, 30).
    // D2 = old (50,20,40,30) ∪ new (64,24,40,30).
    let movable_f2 = solid(Rect::new(64.0, 24.0, 40.0, 30.0), [0.15, 0.75, 0.30, 1.0]);
    let items_f2 = [static_win.clone(), movable_f2, overlay_f1.clone()];
    let frame2 = SceneFrame::new(w, h, clear, &items_f2);
    scene.render(slot_b_view, &frame2, None);

    // Frame 3 (slot A, buffer_age = 2 -> partial scissor render with D2 ∪ D3):
    // Movable window disappears (restoring background + translucent overlay!) AND a new yellow
    // quad appears at bottom-right (120, 80, 30, 25).
    // D3 = old (64,24,40,30) ∪ new (120,80,30,25).
    let yellow_f3 = solid(Rect::new(120.0, 80.0, 30.0, 25.0), [0.95, 0.85, 0.10, 1.0]);
    let items_f3 = [static_win.clone(), overlay_f1.clone(), yellow_f3.clone()];
    let frame3 = SceneFrame::new(w, h, clear, &items_f3);

    check_age_two(&mut scene, (&slot_a_tex, &slot_a_view), &reference, &frame3);
    // Frame 4 (slot A reused directly, buffer_age = 1 -> partial render with D4 only):
    // Yellow quad changes color to cyan in place at (120, 80, 30, 25).
    let cyan_f4 = solid(Rect::new(120.0, 80.0, 30.0, 25.0), [0.10, 0.90, 0.90, 1.0]);
    let items_f4 = [static_win.clone(), overlay_f1.clone(), cyan_f4];
    let frame4 = SceneFrame::new(w, h, clear, &items_f4);
    let d4 = [PhysicalRect::new(120, 80, 30, 25)];
    scene.render(&slot_a_view, &frame4, Some(&d4));
    assert_eq!(scene.compositor.stats().partial_passes_last_frame, 1);
    assert_eq!(scene.compositor.stats().scissor_rects_last_frame, 1);
    // Per-draw culling must skip static_win and overlay_f1 outside (120, 80, 30, 25), drawing only cyan_f4!
    assert_eq!(scene.compositor.stats().draws_last_frame, 1);
    scene.render(ref_view, &frame4, None);

    let partial_f4_rgba = readback_texture_rgba(scene.ctx, &slot_a_tex, w, h).expect("readback f4");
    let ref_f4_rgba = readback_texture_rgba(scene.ctx, ref_tex, w, h).expect("readback ref f4");
    assert_eq!(
        partial_f4_rgba, ref_f4_rgba,
        "age-1 partial scissor compositing must match full-frame LoadOp::Clear bit-for-bit"
    );

    // Frame 5 (empty damage slice -> 0 draws, preserves existing pixels bit-for-bit).
    scene.render(&slot_a_view, &frame4, Some(&[]));
    assert_eq!(scene.compositor.stats().partial_passes_last_frame, 1);
    assert_eq!(scene.compositor.stats().draws_last_frame, 0);
    let unchanged_rgba = readback_texture_rgba(scene.ctx, &slot_a_tex, w, h).expect("readback f5");
    assert_eq!(unchanged_rgba, ref_f4_rgba);

    scene.check_transparent_clear(&slot_b, &reference);
}

fn check_age_two(
    scene: &mut DamageScene<'_>,
    (slot_a_tex, slot_a_view): (&wgpu::Texture, &wgpu::TextureView),
    (ref_tex, ref_view): &(wgpu::Texture, wgpu::TextureView),
    frame3: &SceneFrame<'_>,
) {
    let (w, h) = scene.size;
    let d2 = [
        PhysicalRect::new(50, 20, 40, 30),
        PhysicalRect::new(64, 24, 40, 30),
    ];
    // Union of D2 and D3 (deliberately passing overlapping rects to verify sanitize merges them
    // so the 50%-alpha overlay is NEVER double-blended!).
    let render_damage_age2 = [
        d2[0],
        d2[1],
        PhysicalRect::new(64, 24, 40, 30),
        PhysicalRect::new(120, 80, 30, 25),
    ];
    scene.render(slot_a_view, frame3, Some(&render_damage_age2));
    assert_eq!(scene.compositor.stats().partial_passes_last_frame, 1);
    assert_eq!(scene.compositor.stats().scissor_rects_last_frame, 2);
    // Full-frame reference render of Frame 3:
    scene.render(ref_view, frame3, None);

    let partial_f3_rgba = readback_texture_rgba(scene.ctx, slot_a_tex, w, h).expect("readback f3");
    let ref_f3_rgba = readback_texture_rgba(scene.ctx, ref_tex, w, h).expect("readback ref f3");
    assert_eq!(
        partial_f3_rgba, ref_f3_rgba,
        "age-2 partial scissor compositing must match full-frame LoadOp::Clear bit-for-bit"
    );
}

#[test]
fn partial_scissor_compositing_matches_full_frame_under_rotate90_and_fractional_scale() {
    use crate::backdrop_blur::logical_rect_to_physical_transformed;
    use crate::direct_scanout::OutputTransform;

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let (pw, ph) = (120_u32, 180_u32);
    let scale = 1.5_f32;
    let transform = OutputTransform::Rotate90;
    let logical_size = [ph as f32 / scale, pw as f32 / scale]; // [120.0, 80.0]

    let mut scene = DamageScene {
        ctx: &ctx,
        compositor,
        size: (pw, ph),
        label: "rot90-test-encoder",
    };
    let (partial_tex, partial_view) = scene.target("rot90-partial");
    let (ref_tex, ref_view) = scene.target("rot90-ref");

    let base_quad = solid(Rect::new(4.0, 4.0, 40.0, 30.0), [0.9, 0.3, 0.1, 1.0]);
    let moved_logical_old = Rect::new(60.0, 10.0, 30.0, 24.0);
    let moved_logical_new = Rect::new(68.0, 36.0, 30.0, 24.0);

    let items_f1 = [
        base_quad.clone(),
        solid(moved_logical_old, [0.1, 0.8, 0.5, 1.0]),
    ];
    let items_f2 = [base_quad, solid(moved_logical_new, [0.2, 0.5, 0.95, 1.0])];
    let frame1 = SceneFrame {
        output_width: pw,
        output_height: ph,
        logical_size,
        output_scale: scale,
        output_transform: transform,
        color_matrix: None,
        clear_color: [0.08, 0.10, 0.14, 1.0],
        hdr_chrome: None,
        items: &items_f1,
    };
    let frame2 = SceneFrame {
        items: &items_f2,
        ..frame1
    };

    let project = |r: Rect| {
        let p = logical_rect_to_physical_transformed(r, logical_size, (pw, ph), scale, transform);
        let x0 = (p.x.floor() - 1.0).clamp(0.0, pw as f32) as u32;
        let y0 = (p.y.floor() - 1.0).clamp(0.0, ph as f32) as u32;
        let x1 = ((p.x + p.width).ceil() + 1.0).clamp(0.0, pw as f32) as u32;
        let y1 = ((p.y + p.height).ceil() + 1.0).clamp(0.0, ph as f32) as u32;
        PhysicalRect::new(x0, y0, x1 - x0, y1 - y0)
    };
    let damage = [project(moved_logical_old), project(moved_logical_new)];

    // Frame 1 full -> Frame 2 partial on Rotate90 + 1.5x scale.
    scene.render(&partial_view, &frame1, None);
    scene.render(&partial_view, &frame2, Some(&damage));
    assert_eq!(scene.compositor.stats().partial_passes_last_frame, 1);

    // Full-frame reference render of Frame 2.
    scene.render(&ref_view, &frame2, None);

    let partial_rgba = readback_texture_rgba(scene.ctx, &partial_tex, pw, ph).expect("readback");
    let ref_rgba = readback_texture_rgba(scene.ctx, &ref_tex, pw, ph).expect("readback ref");
    assert_eq!(
        partial_rgba, ref_rgba,
        "Rotate90 + 1.5x partial scissor compositing must match full-frame bit-for-bit"
    );
}
