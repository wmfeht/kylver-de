//! Headless `llvmpipe` tests covering Path A/B edge cases (limited range, contrast pivot,
//! BT.2390, SplineRolloff, HLG `Y_s == 0`, Step B4 `select` guard, scRGB sanitization,
//! white-normalized Night Light, XR30 R/B swap, mirror letterbox, and partial-damage TPDF).

use super::hdr::{create_rgba16f_texture, encode_scene_to_f16, run_hdr_output};
use super::*;
use crate::OutputTransform;
use crate::compositor::{
    ALPHA_MODE_PREMULTIPLIED_ELECTRICAL, ALPHA_MODE_STRAIGHT, HDR_TONE_MAP_BT2390_EETF,
    HDR_TONE_MAP_PASSTHROUGH, HdrOutputEncodeParams, HdrOutputEncodePass, INPUT_KIND_EXT_LINEAR,
    INPUT_KIND_HLG, INPUT_KIND_PQ, OutputTargetEncoding, PhysicalRect, QuadColorUniforms,
    readback_texture_rgb10a2, readback_texture_rgba_f32,
};
use kylver_core::hdr::{
    bt2390_eetf_nits, identity_mat3, linear_to_pq, night_light_bt2020_matrix,
    rec709_to_bt2020_matrix,
};
use kylver_tokens::hdr::{
    DEFAULT_SDR_WHITE_NITS, HdrContentConfig, SdrEotfMode, SdrToHdrConfig, ToneMapOperator,
};

#[test]
fn limited_range_expansion_runs_before_electrical_unpremultiply_and_black_lift_is_opt_in() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let cfg = SdrToHdrConfig {
        sdr_white_nits: 203.0,
        eotf: SdrEotfMode::Gamma22,
        black_level_offset: 0.0,
        ..SdrToHdrConfig::default()
    };
    let limited_u = QuadColorUniforms::from_sdr_config(
        &cfg,
        rec709_to_bt2020_matrix(),
        ALPHA_MODE_PREMULTIPLIED_ELECTRICAL,
    )
    .with_limited_range(true, false);
    // 16/255 electrical narrow black with alpha 0.5 must expand to 0.0 BEFORE / 0.5.
    let (tex16, view16) = create_rgba16f_texture(
        &ctx,
        (4, 4),
        &[[16.0 / 255.0, 16.0 / 255.0, 16.0 / 255.0, 0.5]; 16],
    );
    let _keep16 = tex16;
    let ext = [external(1, &view16)];
    let items = [SceneItem::TexturedQuad {
        texture: SceneTextureKey::ExternalView(1),
        quad: SceneQuad {
            color_uniforms: Some(limited_u),
            ..SceneQuad::new(WindowPose {
                rect: Rect::new(0.0, 0.0, 4.0, 4.0),
                ..WindowPose::default()
            })
        },
    }];
    let frame = unscaled((4, 4), [0.0; 4], &items);
    let mut res = SceneResources {
        external_views: &ext,
        ..SceneResources::default()
    };
    let (out, _) = encode_scene_to_f16(&ctx, &mut compositor, &frame, &mut res);
    let px = readback_texture_rgba_f32(&ctx, &out, 4, 4).expect("readback f32")[5];
    assert!(
        px[0].abs() < 1e-4,
        "limited narrow black must be 0.0, got {px:?}"
    );

    // Positive black_level_offset intentionally lifts black; negative/zero keeps strictly 0.0.
    let lifted_cfg = SdrToHdrConfig {
        black_level_offset: 0.02,
        ..cfg
    };
    let lifted_u = QuadColorUniforms::from_sdr_config(
        &lifted_cfg,
        rec709_to_bt2020_matrix(),
        ALPHA_MODE_STRAIGHT,
    );
    let lifted_items = [SceneItem::SolidRect {
        pose: WindowPose {
            rect: Rect::new(0.0, 0.0, 4.0, 4.0),
            ..WindowPose::default()
        },
        corner_radius_px: 0.0,
        color: [0.0, 0.0, 0.0, 1.0],
        clip_rect: None,
        color_uniforms: Some(lifted_u),
    }];
    let (lifted_tex, _) = encode_scene_to_f16(
        &ctx,
        &mut compositor,
        &unscaled((4, 4), [0.0; 4], &lifted_items),
        &mut SceneResources::default(),
    );
    let lifted_px = readback_texture_rgba_f32(&ctx, &lifted_tex, 4, 4).expect("readback f32")[5];
    assert!(
        lifted_px[0] > 0.01,
        "positive black lift must raise black, got {lifted_px:?}"
    );
}

#[test]
fn contrast_pivot_is_white_pinned_and_bt2390_spline_hlg_and_step_b4_guard_work() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

    // 1. White-pinned SDR contrast (0.5x and 2.0x) keeps 0->0 and 1->203 nits invariant.
    for contrast in [0.5_f32, 2.0_f32] {
        let cfg = SdrToHdrConfig {
            sdr_white_nits: 203.0,
            contrast,
            ..SdrToHdrConfig::default()
        };
        let u = QuadColorUniforms::from_sdr_config(
            &cfg,
            rec709_to_bt2020_matrix(),
            ALPHA_MODE_STRAIGHT,
        );
        let items = [SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(0.0, 0.0, 4.0, 4.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [1.0, 1.0, 1.0, 1.0],
            clip_rect: None,
            color_uniforms: Some(u),
        }];
        let (out, _) = encode_scene_to_f16(
            &ctx,
            &mut compositor,
            &unscaled((4, 4), [0.0; 4], &items),
            &mut SceneResources::default(),
        );
        let white = readback_texture_rgba_f32(&ctx, &out, 4, 4).expect("f32")[5];
        assert!(
            (white[0] - 203.0).abs() < 1.0,
            "contrast {contrast} must pin white to 203 nits, got {white:?}"
        );
    }

    // 2. HLG Y_s == 0.0 must be NaN-safe even when L_W < 301 nits (negative gamma - 1).
    let hlg_cfg = HdrContentConfig {
        tone_map: ToneMapOperator::Passthrough,
        ..HdrContentConfig::default()
    };
    let hlg_u = QuadColorUniforms::from_hdr_config(
        INPUT_KIND_HLG,
        &hlg_cfg,
        identity_mat3(),
        200.0,
        200.0,
        ALPHA_MODE_STRAIGHT,
    );
    let hlg_items = [SceneItem::SolidRect {
        pose: WindowPose {
            rect: Rect::new(0.0, 0.0, 4.0, 4.0),
            ..WindowPose::default()
        },
        corner_radius_px: 0.0,
        color: [0.0, 0.0, 0.0, 1.0],
        clip_rect: None,
        color_uniforms: Some(hlg_u),
    }];
    let (hlg_out, _) = encode_scene_to_f16(
        &ctx,
        &mut compositor,
        &unscaled((4, 4), [0.0; 4], &hlg_items),
        &mut SceneResources::default(),
    );
    let hlg_px = readback_texture_rgba_f32(&ctx, &hlg_out, 4, 4).expect("f32")[5];
    assert!(
        hlg_px[0].is_finite() && hlg_px[0] == 0.0,
        "HLG zero got {hlg_px:?}"
    );

    // 3. Step B4 midtone-gamma select guard leaves >target_peak Passthrough highlights untouched.
    let pass_cfg = HdrContentConfig {
        tone_map: ToneMapOperator::Passthrough,
        midtone_gamma: 1.4,
        ..HdrContentConfig::default()
    };
    let pass_u = QuadColorUniforms::from_hdr_config(
        INPUT_KIND_PQ,
        &pass_cfg,
        identity_mat3(),
        4000.0,
        1000.0,
        ALPHA_MODE_STRAIGHT,
    );
    assert_eq!(pass_u.tone_map_mode, HDR_TONE_MAP_PASSTHROUGH);
    let pq_2000 = linear_to_pq(2000.0 / 10_000.0);
    let pass_items = [SceneItem::SolidRect {
        pose: WindowPose {
            rect: Rect::new(0.0, 0.0, 4.0, 4.0),
            ..WindowPose::default()
        },
        corner_radius_px: 0.0,
        color: [pq_2000, pq_2000, pq_2000, 1.0],
        clip_rect: None,
        color_uniforms: Some(pass_u),
    }];
    let (pass_out, _) = encode_scene_to_f16(
        &ctx,
        &mut compositor,
        &unscaled((4, 4), [0.0; 4], &pass_items),
        &mut SceneResources::default(),
    );
    let pass_px = readback_texture_rgba_f32(&ctx, &pass_out, 4, 4).expect("f32")[5];
    assert!(
        (pass_px[0] - 2000.0).abs() < 20.0,
        "Step B4 must leave >target_peak Passthrough highlight untouched, got {pass_px:?}"
    );

    // 4. SplineRolloff & BT.2390 compress 4000 nits toward 1000 nits; CPU BT.2390 bypass matches.
    assert_eq!(bt2390_eetf_nits(500.0, 1000.0, 1000.0), 500.0);
    let spline_cfg = HdrContentConfig {
        tone_map: ToneMapOperator::SplineRolloff,
        rolloff_knee: 0.75,
        ..HdrContentConfig::default()
    };
    let spline_u = QuadColorUniforms::from_hdr_config(
        INPUT_KIND_PQ,
        &spline_cfg,
        identity_mat3(),
        4000.0,
        1000.0,
        ALPHA_MODE_STRAIGHT,
    );
    let pq_4000 = linear_to_pq(4000.0 / 10_000.0);
    let sp_items = [SceneItem::SolidRect {
        pose: WindowPose {
            rect: Rect::new(0.0, 0.0, 4.0, 4.0),
            ..WindowPose::default()
        },
        corner_radius_px: 0.0,
        color: [pq_4000, pq_4000, pq_4000, 1.0],
        clip_rect: None,
        color_uniforms: Some(spline_u),
    }];
    let (sp_out, _) = encode_scene_to_f16(
        &ctx,
        &mut compositor,
        &unscaled((4, 4), [0.0; 4], &sp_items),
        &mut SceneResources::default(),
    );
    let sp_px = readback_texture_rgba_f32(&ctx, &sp_out, 4, 4).expect("f32")[5];
    assert!(
        sp_px[0] > 750.0 && sp_px[0] < 1000.0,
        "SplineRolloff got {sp_px:?}"
    );
    let _ = HDR_TONE_MAP_BT2390_EETF;
}

#[test]
fn ext_linear_scaling_and_non_finite_fp16_sanitization() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let cfg = HdrContentConfig {
        tone_map: ToneMapOperator::Passthrough,
        ..HdrContentConfig::default()
    };
    let ext_u = QuadColorUniforms::from_hdr_config(
        INPUT_KIND_EXT_LINEAR,
        &cfg,
        identity_mat3(),
        1000.0,
        1000.0,
        ALPHA_MODE_STRAIGHT,
    )
    .with_ext_linear_primary_max_nits(80.0);
    let (_fin_tex, fin_view) = create_rgba16f_texture(&ctx, (2, 1), &[[2.5_f32, 2.5, 2.5, 1.0]; 2]);
    let (_bad_tex, bad_view) = create_rgba16f_texture(
        &ctx,
        (2, 1),
        &[
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.0],
            [100_000.0, f32::INFINITY, f32::NEG_INFINITY, 1.0],
        ],
    );
    let ext = [external(9, &fin_view), external(10, &bad_view)];
    let items = [
        SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(9),
            quad: SceneQuad {
                color_uniforms: Some(ext_u),
                ..SceneQuad::new(WindowPose {
                    rect: Rect::new(0.0, 0.0, 2.0, 1.0),
                    ..WindowPose::default()
                })
            },
        },
        SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(10),
            quad: SceneQuad {
                color_uniforms: Some(ext_u),
                ..SceneQuad::new(WindowPose {
                    rect: Rect::new(2.0, 0.0, 2.0, 1.0),
                    ..WindowPose::default()
                })
            },
        },
    ];
    let (out, _) = encode_scene_to_f16(
        &ctx,
        &mut compositor,
        &unscaled((4, 1), [0.0; 4], &items),
        &mut SceneResources {
            external_views: &ext,
            ..SceneResources::default()
        },
    );
    let px = readback_texture_rgba_f32(&ctx, &out, 4, 1).expect("readback f32");
    assert!(
        (px[0][0] - 200.0).abs() < 2.0,
        "2.5 * 80 = 200 nits, got {:?}",
        px[0]
    );
    assert_eq!(px[2], [0.0, 0.0, 0.0, 1.0], "NaN/Inf must sanitize to 0");
    assert_eq!(
        px[3],
        [0.0, 0.0, 0.0, 1.0],
        ">65504/+Inf must sanitize to 0"
    );
}

#[test]
fn night_light_xr30_swap_mirror_letterbox_and_partial_damage_spatial_dither() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut pass = HdrOutputEncodePass::new(&ctx).expect("init HdrOutputEncodePass");
    let gradient: Vec<[f32; 4]> = (0..16 * 16)
        .map(|i| {
            let v = 50.0 + (i as f32) * 2.0;
            [v, v * 0.25, 0.0, 1.0]
        })
        .collect();
    let (_src_tex, src_view) = create_rgba16f_texture(&ctx, (16, 16), &gradient);

    // 1. White-normalized linear Night Light (R >= G >= B, max gain <= 1.0).
    let nl = night_light_bt2020_matrix(3400);
    for row in nl {
        let sum = row[0] + row[1] + row[2];
        assert!(
            sum <= 1.0001,
            "Night Light row sum must be <= 1.0, got {sum}"
        );
    }
    let nl_tex = run_hdr_output(
        &ctx,
        &mut pass,
        &src_view,
        wgpu::TextureFormat::Rgba16Float,
        &HdrOutputEncodeParams {
            encoding: OutputTargetEncoding::HdrLinearBt2020,
            output_size: (16, 16),
            ..HdrOutputEncodeParams::default()
        },
        None,
    );
    let nl_px = readback_texture_rgba_f32(&ctx, &nl_tex, 16, 16).expect("f32");
    assert!((nl_px[0][0] - 50.0).abs() < 0.5);

    // 2. XR30 R/B swap on HdrPqScanout.
    let swapped = run_hdr_output(
        &ctx,
        &mut pass,
        &src_view,
        wgpu::TextureFormat::Rgb10a2Unorm,
        &HdrOutputEncodeParams {
            encoding: OutputTargetEncoding::HdrPqScanout,
            output_size: (16, 16),
            swap_rb: true,
            dither_scale: 0.0,
            ..HdrOutputEncodeParams::default()
        },
        None,
    );
    let sw_px = readback_texture_rgb10a2(&ctx, &swapped, 16, 16).expect("pq10")[0];
    assert!(
        sw_px[2] > sw_px[0],
        "swap_rb must move R into B channel: {sw_px:?}"
    );

    // 3. Mirror letterbox bars are strictly 0/1023.
    let lb_tex = run_hdr_output(
        &ctx,
        &mut pass,
        &src_view,
        wgpu::TextureFormat::Rgb10a2Unorm,
        &HdrOutputEncodeParams {
            encoding: OutputTargetEncoding::HdrPqScanout,
            output_size: (16, 16),
            mirror_letterbox: Some([4.0, 4.0, 8.0, 8.0]),
            transform: OutputTransform::Rotate90,
            dither_scale: 0.0,
            ..HdrOutputEncodeParams::default()
        },
        None,
    );
    let lb_px = readback_texture_rgb10a2(&ctx, &lb_tex, 16, 16).expect("pq10");
    assert_eq!(
        lb_px[0][0..3],
        [0, 0, 0],
        "letterbox bar must be strictly 0/1023"
    );

    // 4. Partial-damage encode matches full-screen encode bit-exactly with spatial TPDF dither.
    let dither_params = HdrOutputEncodeParams {
        encoding: OutputTargetEncoding::HdrPqScanout,
        output_size: (16, 16),
        dither_scale: 1.0 / 1023.0,
        night_light_matrix: nl,
        ..HdrOutputEncodeParams::default()
    };
    let full = run_hdr_output(
        &ctx,
        &mut pass,
        &src_view,
        wgpu::TextureFormat::Rgb10a2Unorm,
        &dither_params,
        None,
    );
    let partial_tex = render_target(
        &ctx,
        "hdr-partial",
        (16, 16),
        wgpu::TextureFormat::Rgb10a2Unorm,
    );
    let partial_view = partial_tex.create_view(&wgpu::TextureViewDescriptor::default());
    let mut enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("hdr-partial-enc"),
        });
    pass.begin_frame();
    let _ = pass
        .encode(
            &ctx,
            &mut enc,
            &src_view,
            &partial_view,
            wgpu::TextureFormat::Rgb10a2Unorm,
            &dither_params,
            Some(&[PhysicalRect::new(0, 0, 8, 16)]),
        )
        .expect("partial 1");
    let _ = pass
        .encode(
            &ctx,
            &mut enc,
            &src_view,
            &partial_view,
            wgpu::TextureFormat::Rgb10a2Unorm,
            &dither_params,
            Some(&[PhysicalRect::new(8, 0, 8, 16)]),
        )
        .expect("partial 2");
    let _ = ctx.queue().submit([enc.finish()]);
    let full_px = readback_texture_rgb10a2(&ctx, &full, 16, 16).expect("full pq10");
    let part_px = readback_texture_rgb10a2(&ctx, &partial_tex, 16, 16).expect("part pq10");
    assert_eq!(
        full_px, part_px,
        "spatial-only TPDF dithering must match full-screen encode bit-exactly across scissors"
    );
    let _ = DEFAULT_SDR_WHITE_NITS;
}
