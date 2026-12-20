// SPDX-License-Identifier: MIT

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
    bt2390_eetf_nits, identity_mat3, linear_to_pq, night_light_bt2020_matrix, pq_to_linear,
    rec709_to_bt2020_matrix,
};
use kylver_tokens::hdr::{HdrContentConfig, SdrEotfMode, SdrToHdrConfig, ToneMapOperator};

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

    // 1. White-pinned SDR contrast (0.5x and 2.0x) keeps 0->0, 0.18->0.18, and 1->1 invariant.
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
        let p_elec = 0.18_f32.powf(1.0 / 2.2);
        let items = [
            SceneItem::SolidRect {
                pose: WindowPose {
                    rect: Rect::new(0.0, 0.0, 2.0, 2.0),
                    ..WindowPose::default()
                },
                corner_radius_px: 0.0,
                color: [0.0, 0.0, 0.0, 1.0],
                clip_rect: None,
                color_uniforms: Some(u),
            },
            SceneItem::SolidRect {
                pose: WindowPose {
                    rect: Rect::new(2.0, 0.0, 2.0, 2.0),
                    ..WindowPose::default()
                },
                corner_radius_px: 0.0,
                color: [p_elec, p_elec, p_elec, 1.0],
                clip_rect: None,
                color_uniforms: Some(u),
            },
            SceneItem::SolidRect {
                pose: WindowPose {
                    rect: Rect::new(4.0, 0.0, 2.0, 2.0),
                    ..WindowPose::default()
                },
                corner_radius_px: 0.0,
                color: [1.0, 1.0, 1.0, 1.0],
                clip_rect: None,
                color_uniforms: Some(u),
            },
        ];
        let (out, _) = encode_scene_to_f16(
            &ctx,
            &mut compositor,
            &unscaled((6, 2), [0.0; 4], &items),
            &mut SceneResources::default(),
        );
        let px = readback_texture_rgba_f32(&ctx, &out, 6, 2).expect("f32");
        assert_eq!(px[0][0], 0.0, "contrast {contrast} must pin black to 0.0");
        assert!(
            (px[2][0] - 0.18 * 203.0).abs() < 0.5,
            "contrast {contrast} must pin pivot 0.18 to {:.2} nits, got {:?}",
            0.18 * 203.0,
            px[2]
        );
        assert!(
            (px[4][0] - 203.0).abs() < 1.0,
            "contrast {contrast} must pin white to 203 nits, got {:?}",
            px[4]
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

    // 4. SplineRolloff & BT.2390 GPU rolloff + identity bypass when source_max_eff <= target_peak.
    assert_eq!(bt2390_eetf_nits(500.0, 1000.0, 1000.0), 500.0);
    let bt_cfg = HdrContentConfig {
        tone_map: ToneMapOperator::Bt2390Eetf,
        ..HdrContentConfig::default()
    };
    let bt_roll_u = QuadColorUniforms::from_hdr_config(
        INPUT_KIND_PQ,
        &bt_cfg,
        identity_mat3(),
        4000.0,
        1000.0,
        ALPHA_MODE_STRAIGHT,
    );
    assert_eq!(bt_roll_u.tone_map_mode, HDR_TONE_MAP_BT2390_EETF);
    let bt_bypass_u = QuadColorUniforms::from_hdr_config(
        INPUT_KIND_PQ,
        &bt_cfg,
        identity_mat3(),
        1000.0,
        1000.0,
        ALPHA_MODE_STRAIGHT,
    );
    let pq_4000 = linear_to_pq(4000.0 / 10_000.0);
    let pq_500 = linear_to_pq(500.0 / 10_000.0);
    let bt_items = [
        SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(0.0, 0.0, 2.0, 2.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [pq_4000, pq_4000, pq_4000, 1.0],
            clip_rect: None,
            color_uniforms: Some(bt_roll_u),
        },
        SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(2.0, 0.0, 2.0, 2.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [pq_500, pq_500, pq_500, 1.0],
            clip_rect: None,
            color_uniforms: Some(bt_bypass_u),
        },
    ];
    let (bt_out, _) = encode_scene_to_f16(
        &ctx,
        &mut compositor,
        &unscaled((4, 2), [0.0; 4], &bt_items),
        &mut SceneResources::default(),
    );
    let bt_px = readback_texture_rgba_f32(&ctx, &bt_out, 4, 2).expect("f32");
    assert!(
        bt_px[0][0] > 700.0 && bt_px[0][0] <= 1001.0,
        "BT.2390 GPU rolloff 4000->1000 got {:?}",
        bt_px[0]
    );
    assert!(
        (bt_px[2][0] - 500.0).abs() < 2.0,
        "BT.2390 GPU bypass 500 nits got {:?}",
        bt_px[2]
    );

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
            global_hdr_luminance_scale: 0.5,
            night_light_matrix: nl,
            effective_peak_nits: 10_000.0,
            ..HdrOutputEncodeParams::default()
        },
        None,
    );
    let nl_px = readback_texture_rgba_f32(&ctx, &nl_tex, 16, 16).expect("f32");
    assert!(
        (nl_px[0][0] - 50.0).abs() < 0.5 && (nl_px[0][1] - 12.5).abs() < 0.5,
        "HdrLinearBt2020 must ignore dimmer/Night Light: {:?}",
        nl_px[0]
    );

    // 1b. Night Light + 0.5x dimmer actually warm and attenuate HdrPqScanout and SdrSrgb.
    let (_gray_tex, gray_view) =
        create_rgba16f_texture(&ctx, (4, 4), &[[1000.0_f32, 1000.0, 1000.0, 1.0]; 16]);
    let pq_dim_nl = run_hdr_output(
        &ctx,
        &mut pass,
        &gray_view,
        wgpu::TextureFormat::Rgb10a2Unorm,
        &HdrOutputEncodeParams {
            encoding: OutputTargetEncoding::HdrPqScanout,
            output_size: (4, 4),
            global_hdr_luminance_scale: 0.5,
            night_light_matrix: nl,
            effective_peak_nits: 1000.0,
            dither_scale: 0.0,
            ..HdrOutputEncodeParams::default()
        },
        None,
    );
    let pd = readback_texture_rgb10a2(&ctx, &pq_dim_nl, 4, 4).expect("pq10")[0];
    let pd_r_nits = pq_to_linear(f32::from(pd[0]) / 1023.0) * 10_000.0;
    assert!(
        (pd_r_nits - 500.0).abs() < 20.0 && pd[0] > pd[1] && pd[1] > pd[2],
        "HdrPqScanout dimmer 0.5 + Night Light expected ~500 nits R>G>B, got {pd:?} ({pd_r_nits:.1} nits)"
    );
    let sdr_dim_nl = run_hdr_output(
        &ctx,
        &mut pass,
        &gray_view,
        wgpu::TextureFormat::Rgba8Unorm,
        &HdrOutputEncodeParams {
            encoding: OutputTargetEncoding::SdrSrgb,
            output_size: (4, 4),
            global_hdr_luminance_scale: 0.5,
            night_light_matrix: nl,
            capture_sdr_white_nits: 203.0,
            source_max_nits: 1000.0,
            ..HdrOutputEncodeParams::default()
        },
        None,
    );
    let sd = readback_texture_rgba(&ctx, &sdr_dim_nl, 4, 4).expect("rgba");
    assert!(
        sd[0] > sd[1] && sd[1] > sd[2],
        "SdrSrgb Night Light must warm neutral white R>G>B, got {:?}",
        &sd[0..4]
    );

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
}
