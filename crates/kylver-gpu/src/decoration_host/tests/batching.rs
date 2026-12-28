// SPDX-License-Identifier: MIT

use crate::wgpu;
use kylver_core::WindowId;
use rune::render::{Instance, KIND_EFFECT, NO_CLIP};
use rune::{Env, FontSmoothing, Runtime};

use super::{
    DecorationRenderHost, DecorationSurfaceId, LABEL_H, LABEL_W, LabelTestState,
    count_bright_pixels, label_test_view, rect_instance,
};
use crate::device::VulkanHostContext;
use crate::gradient_ring::GradientRingDraw;
use crate::plasma_border::{BorderFxKind, PlasmaBorderDraw};
use crate::{BorderOverlayEffects, WindowFullFrameDraw};

fn make_solid_gradient_ring(rect: [f32; 4], rgba: [f32; 4]) -> GradientRingDraw {
    let mut stops = [(0.0_f32, [0.0_f32; 4]); kylver_core::MAX_DECORATION_GRADIENT_STOPS];
    stops[0] = (0.0, rgba);
    stops[1] = (1.0, rgba);
    GradientRingDraw {
        rect,
        radii: [0.0; 4],
        widths: [4.0; 4],
        is_conic: false,
        angle_rad: 0.0,
        stop_count: 2,
        stops,
    }
}

fn effect_instance(rect: [f32; 4], mark: u32) -> Instance {
    Instance {
        rect,
        radii: [0.0; 4],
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
    }
}

fn read_internal_deco_rgba(
    ctx: &VulkanHostContext,
    host: &DecorationRenderHost,
    id: DecorationSurfaceId,
) -> Vec<u8> {
    let crate::decoration_host::SurfaceKey::Window(key) =
        crate::decoration_host::SurfaceKey::from(id)
    else {
        panic!("expected window key");
    };
    let surf = host.window_surfaces.get(&key).expect("window surface");
    let crate::decoration_host::DecorationBackingTarget::InternalTexture { _texture, .. } =
        &surf.target
    else {
        panic!("expected internal texture");
    };
    crate::readback_texture_rgba(ctx, _texture, surf.target_width, surf.target_height)
        .expect("readback")
}

fn submit_batched_encoder(ctx: &VulkanHostContext, host: &mut DecorationRenderHost) {
    let enc = host.take_batch_encoder().expect("shared encoder returned");
    ctx.queue().submit(std::iter::once(enc.finish()));
    let _ = ctx.device().poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: None,
    });
}

fn start_batched_host() -> (VulkanHostContext, DecorationRenderHost) {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host =
        DecorationRenderHost::new_internal_texture(&ctx).expect("internal texture deco host");
    host.begin_frame();
    let enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("test-deco-batch"),
        });
    host.install_batch_encoder(enc);
    (ctx, host)
}

#[test]
fn decoration_host_batches_multiple_internal_textures_and_gradients_into_one_encoder() {
    let (ctx, mut host) = start_batched_host();
    let effect_inst = vec![effect_instance([4.0, 4.0, 56.0, 56.0], 0)];

    let m_red = host
        .render_window_nine_slice(
            &ctx,
            WindowId(10),
            1,
            0xA001,
            64,
            64,
            &effect_inst,
            &[make_solid_gradient_ring(
                [4.0, 4.0, 56.0, 56.0],
                [1.0, 0.0, 0.0, 1.0],
            )],
        )
        .expect("encode red gradient ring");
    let m_blue = host
        .render_window_nine_slice(
            &ctx,
            WindowId(11),
            1,
            0xA002,
            64,
            64,
            &effect_inst,
            &[make_solid_gradient_ring(
                [4.0, 4.0, 56.0, 56.0],
                [0.0, 0.0, 1.0, 1.0],
            )],
        )
        .expect("encode blue gradient ring");

    submit_batched_encoder(&ctx, &mut host);

    assert!(m_red.rendered && m_blue.rendered);
    assert_eq!(host.render_count(), 2);
    let px_red = read_internal_deco_rgba(&ctx, &host, m_red.surface_id);
    let px_blue = read_internal_deco_rgba(&ctx, &host, m_blue.surface_id);
    let idx = (6 * 64 + 32) * 4;
    assert!(px_red[idx] > 200 && px_red[idx + 2] < 30);
    assert!(px_blue[idx + 2] > 200 && px_blue[idx] < 30);
}

#[test]
fn decoration_host_batches_different_viewports_and_rects_into_one_encoder() {
    let (ctx, mut host) = start_batched_host();
    let small_rect = vec![rect_instance(
        [8.0, 8.0, 48.0, 48.0],
        0.0,
        [1.0, 0.0, 0.0, 1.0],
        [0.0; 4],
    )];
    let wide_rect = vec![rect_instance(
        [16.0, 16.0, 96.0, 64.0],
        0.0,
        [0.0, 1.0, 0.0, 1.0],
        [0.0; 4],
    )];

    let m_small = host
        .render_window_nine_slice(&ctx, WindowId(20), 0, 0xB001, 64, 64, &small_rect, &[])
        .expect("encode 64x64 rect");
    let m_wide = host
        .render_window_nine_slice(&ctx, WindowId(21), 0, 0xB002, 128, 96, &wide_rect, &[])
        .expect("encode 128x96 rect");

    submit_batched_encoder(&ctx, &mut host);

    let px_small = read_internal_deco_rgba(&ctx, &host, m_small.surface_id);
    let px_wide = read_internal_deco_rgba(&ctx, &host, m_wide.surface_id);
    let small_mid = ((32 * m_small.target_width + 32) * 4) as usize;
    let wide_mid = ((48 * m_wide.target_width + 96) * 4) as usize;
    assert!(px_small[small_mid] > 200 && px_small[small_mid + 1] < 30);
    assert!(px_wide[wide_mid + 1] > 200 && px_wide[wide_mid] < 30);
}

fn indexed_rgb(i: u64) -> [f32; 4] {
    let mut color = [0.0, 0.0, 0.0, 1.0];
    color[(i % 3) as usize] = 1.0;
    color
}

fn assert_dominant_channel(px: &[u8], idx: usize, pass: u64) {
    let expected = (pass % 3) as usize;
    assert!(
        px[idx + expected] > 200,
        "pass {pass} channel {expected} expected >200, got {:?}",
        &px[idx..idx + 4]
    );
    for ch in (0..3).filter(|&c| c != expected) {
        assert!(
            px[idx + ch] < 30,
            "pass {pass} non-target channel {ch} expected <30, got {:?}",
            &px[idx..idx + 4]
        );
    }
}

#[test]
fn decoration_host_batches_more_than_16_gradient_rings_forcing_slab_reallocation() {
    let (ctx, mut host) = start_batched_host();
    let effect_inst = vec![effect_instance([4.0, 4.0, 56.0, 56.0], 0)];

    let mut outputs = Vec::new();
    for i in 0..20_u64 {
        let meta = host
            .render_window_nine_slice(
                &ctx,
                WindowId(100 + i),
                1,
                0xC000 + i,
                64,
                64,
                &effect_inst,
                &[make_solid_gradient_ring(
                    [4.0, 4.0, 56.0, 56.0],
                    indexed_rgb(i),
                )],
            )
            .expect("encode gradient ring");
        outputs.push((i, meta.surface_id));
    }

    submit_batched_encoder(&ctx, &mut host);

    assert_eq!(host.render_count(), 20);
    let idx = (6 * 64 + 32) * 4;
    for sample in [0_usize, 15, 16, 19] {
        let (i, id) = outputs[sample];
        let px = read_internal_deco_rgba(&ctx, &host, id);
        assert_dominant_channel(&px, idx, i);
    }
}

fn sample_plasma_draw(kind: BorderFxKind, color: [f32; 4], seed: u32) -> PlasmaBorderDraw {
    PlasmaBorderDraw {
        kind,
        rect: [4.0, 4.0, 120.0, 88.0],
        radii: [8.0; 4],
        color,
        thickness: 4.0,
        opacity: 1.0,
        intensity: 1.0,
        time: 0.5,
        seed,
        is_light: false,
    }
}

fn encode_plasma_pass(
    host: &mut DecorationRenderHost,
    ctx: &VulkanHostContext,
    win_and_key: (WindowId, u64),
    inst_and_draw: (&[Instance], &PlasmaBorderDraw),
) -> crate::DecorationDrawOutput {
    let (window_id, cache_key) = win_and_key;
    let (instances, plasma) = inst_and_draw;
    host.render_window_full_frame_with_effects(
        ctx,
        WindowFullFrameDraw {
            window_id,
            pass_tag: 1,
            cache_key,
            size: (128, 96),
            instances,
            effects: BorderOverlayEffects {
                gradients: &[],
                plasma: std::slice::from_ref(plasma),
            },
        },
    )
    .expect("encode plasma pass")
}

fn sum_rb_channels(px: &[u8]) -> (u64, u64) {
    px.as_chunks::<4>()
        .0
        .iter()
        .fold((0_u64, 0_u64), |(r, b), p| {
            (r + u64::from(p[0]), b + u64::from(p[2]))
        })
}

#[test]
fn decoration_host_batches_multiple_plasma_border_passes_into_one_encoder() {
    let (ctx, mut host) = start_batched_host();
    let effect_inst = vec![effect_instance(
        [4.0, 4.0, 120.0, 88.0],
        kylver_core::PLASMA_EFFECT_MARK_BASE,
    )];
    let p1 = sample_plasma_draw(BorderFxKind::PlasmaLightning, [0.2, 0.6, 1.0, 1.0], 1);
    let p2 = sample_plasma_draw(BorderFxKind::Fire, [1.0, 0.4, 0.1, 1.0], 2);

    let m1 = encode_plasma_pass(&mut host, &ctx, (WindowId(30), 0xD001), (&effect_inst, &p1));
    let m2 = encode_plasma_pass(&mut host, &ctx, (WindowId(31), 0xD002), (&effect_inst, &p2));
    submit_batched_encoder(&ctx, &mut host);

    assert!(m1.rendered && m2.rendered);
    assert_eq!(host.render_count(), 2);
    let px1 = read_internal_deco_rgba(&ctx, &host, m1.surface_id);
    let px2 = read_internal_deco_rgba(&ctx, &host, m2.surface_id);
    assert_eq!(px1.len(), (m1.target_width * m1.target_height * 4) as usize);
    assert_eq!(px2.len(), (m2.target_width * m2.target_height * 4) as usize);
    if ctx.device().limits().max_storage_buffers_per_shader_stage >= 2 {
        assert!(px1.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
        assert!(px2.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
        let (r1, b1) = sum_rb_channels(&px1);
        let (r2, b2) = sum_rb_channels(&px2);
        assert!(
            b1 > r1,
            "pass 1 plasma should stay blue-dominant: r={r1} b={b1}"
        );
        assert!(
            r2 > b2,
            "pass 2 fire should stay red-dominant: r={r2} b={b2}"
        );
    }
}

fn build_test_label_runtime() -> Runtime<LabelTestState> {
    let mut rt = Runtime::new(
        LabelTestState {
            text: "KYLVER BATCH".to_owned(),
        },
        label_test_view,
        (LABEL_W as f32, LABEL_H as f32),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    let _ = rt.frame(0.0);
    assert!(rt.text.atlas.rasterized() > 0);
    rt
}

fn install_fresh_batch_encoder(ctx: &VulkanHostContext, host: &mut DecorationRenderHost) {
    host.begin_frame();
    let enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("test-deco-batch-retry"),
        });
    host.install_batch_encoder(enc);
}

#[test]
fn decoration_host_discard_unsubmitted_batch_recovers_glyph_atlas_and_plasma_uniforms() {
    let (ctx, mut host) = start_batched_host();
    let rt = build_test_label_runtime();
    let effect_inst = vec![effect_instance(
        [4.0, 4.0, 120.0, 88.0],
        kylver_core::PLASMA_EFFECT_MARK_BASE,
    )];
    let plasma = sample_plasma_draw(BorderFxKind::PlasmaLightning, [0.2, 0.6, 1.0, 1.0], 7);

    // 1. Encode both a text label (glyph atlas upload) and a plasma border (FxRenderer globals)
    //    into a batched encoder, then drop the encoder WITHOUT submitting it.
    let _ = host
        .render_window_label(
            &ctx,
            WindowId(50),
            0xE001,
            LABEL_W,
            LABEL_H,
            &rt.instances,
            &rt.text.atlas,
        )
        .expect("encode unsubmitted label");
    let _ = encode_plasma_pass(
        &mut host,
        &ctx,
        (WindowId(51), 0xE002),
        (&effect_inst, &plasma),
    );
    drop(host.take_batch_encoder().expect("unsubmitted encoder"));

    // 2. Recover from the dropped batch and re-encode the exact same label + plasma passes.
    host.discard_unsubmitted_batch();
    install_fresh_batch_encoder(&ctx, &mut host);

    let label_meta = host
        .render_window_label(
            &ctx,
            WindowId(50),
            0xE001,
            LABEL_W,
            LABEL_H,
            &rt.instances,
            &rt.text.atlas,
        )
        .expect("re-encode label after recovery");
    let plasma_meta = encode_plasma_pass(
        &mut host,
        &ctx,
        (WindowId(51), 0xE002),
        (&effect_inst, &plasma),
    );
    submit_batched_encoder(&ctx, &mut host);

    assert!(label_meta.rendered && plasma_meta.rendered);
    let label_px = read_internal_deco_rgba(&ctx, &host, label_meta.surface_id);
    let lit = count_bright_pixels(&label_px, label_meta.target_width, LABEL_W, LABEL_H);
    assert!(
        lit > 30,
        "glyph atlas must re-upload after unsubmitted batch recovery, got {lit} bright px"
    );
    if ctx.device().limits().max_storage_buffers_per_shader_stage >= 2 {
        let plasma_px = read_internal_deco_rgba(&ctx, &host, plasma_meta.surface_id);
        let (r, b) = sum_rb_channels(&plasma_px);
        assert!(
            b > r && b > 0,
            "plasma globals must re-upload after unsubmitted batch recovery: r={r} b={b}"
        );
    }
}
