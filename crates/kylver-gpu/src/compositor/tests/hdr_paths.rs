// SPDX-License-Identifier: MIT

//! Headless `llvmpipe` tests covering Path A/B edge cases (limited range, contrast pivot,
//! BT.2390, SplineRolloff, HLG `Y_s == 0`, Step B4 `select` guard, scRGB sanitization,
//! white-normalized Night Light, XR30 R/B swap, mirror letterbox, and partial-damage TPDF).

use super::hdr::{
    create_rgba16f_texture, encode_scene_to_f16, render_solid_f16_pixel, run_hdr_output, sdr_u,
};
use super::*;
use crate::OutputTransform;
use crate::capture_readback::{CaptureCropRect, DmabufCaptureBlitter, HdrCaptureTonemapParams};
use crate::compositor::hdr_uniforms::COLOR_FLAG_GAMUT_INTENT_RELATIVE;
use crate::compositor::{
    ALPHA_MODE_PREMULTIPLIED_ELECTRICAL, ALPHA_MODE_STRAIGHT, HDR_TONE_MAP_BT2390_EETF,
    HDR_TONE_MAP_PASSTHROUGH, HdrOutputEncodeParams, HdrOutputEncodePass, INPUT_KIND_EXT_LINEAR,
    INPUT_KIND_HLG, INPUT_KIND_PQ, OutputTargetEncoding, PhysicalRect, QuadColorUniforms,
    readback_texture_rgb10a2, readback_texture_rgba_f32,
};
use crate::format_table::{DRM_FORMAT_ABGR8888, fourcc_to_client_format};
use kylver_core::hdr::{
    Bt2390Range, GamutCompressionTarget, GamutMappingIntent, HlgDisplayRange, LuminanceRange,
    PQ_MAX_NITS, bt2020_to_oklab, bt2020_to_rec709_matrix, bt2390_eetf_nits,
    bt2390_eetf_nits_with_black, compress_bt2020_to_gamut, hlg_black_lift_beta, hlg_ootf_nits_rgb,
    identity_mat3, linear_to_pq, mul_mat3_vec3, night_light_bt2020_matrix, pq_to_linear,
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

fn render_tex_f16_pixel(
    ctx: &VulkanHostContext,
    compositor: &mut SceneCompositor,
    pixel: [f32; 4],
    uniforms: QuadColorUniforms,
) -> [f32; 4] {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_TEX_ID: AtomicU64 = AtomicU64::new(100);
    let tex_id = NEXT_TEX_ID.fetch_add(1, Ordering::Relaxed);
    let (_src_tex, src_view) = create_rgba16f_texture(ctx, (2, 2), &[pixel; 4]);
    let ext = [external(tex_id, &src_view)];
    let items = [SceneItem::TexturedQuad {
        texture: SceneTextureKey::ExternalView(tex_id),
        quad: SceneQuad {
            color_uniforms: Some(uniforms),
            ..SceneQuad::new(WindowPose {
                rect: Rect::new(0.0, 0.0, 2.0, 2.0),
                ..WindowPose::default()
            })
        },
    }];
    let (out, _) = encode_scene_to_f16(
        ctx,
        compositor,
        &unscaled((2, 2), [0.0; 4], &items),
        &mut SceneResources {
            external_views: &ext,
            ..SceneResources::default()
        },
    );
    readback_texture_rgba_f32(ctx, &out, 2, 2).expect("f32")[0]
}

fn assert_hue_preserved(src_2020: [f32; 3], dst_lin709: [f32; 3], max_deg: f32) {
    let hue = |rgb: [f32; 3]| {
        let lab = bt2020_to_oklab(rgb);
        lab.b.atan2(lab.a).to_degrees().rem_euclid(360.0)
    };
    let diff = (hue(src_2020) - hue(mul_mat3_vec3(rec709_to_bt2020_matrix(), dst_lin709)))
        .abs()
        .rem_euclid(360.0);
    let err = diff.min(360.0 - diff);
    assert!(err < max_deg, "hue drift {err} deg (max {max_deg})");
}

fn hdr_pass_u(input_kind: u32) -> QuadColorUniforms {
    let cfg = HdrContentConfig {
        tone_map: ToneMapOperator::Passthrough,
        ..HdrContentConfig::default()
    };
    QuadColorUniforms::from_hdr_config(
        input_kind,
        &cfg,
        identity_mat3(),
        1000.0,
        1000.0,
        ALPHA_MODE_STRAIGHT,
    )
}

#[test]
fn bt2390_black_floor_monotonicity_and_capped_zero_continuity() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let cfg = HdrContentConfig {
        tone_map: ToneMapOperator::Bt2390Eetf,
        ..HdrContentConfig::default()
    };
    for tgt_min in [0.5_f32, 10.0_f32] {
        let u = QuadColorUniforms::from_hdr_config(
            INPUT_KIND_PQ,
            &cfg,
            identity_mat3(),
            1000.0,
            400.0,
            ALPHA_MODE_STRAIGHT,
        )
        .with_black_floor(0.0, tgt_min);
        let range = Bt2390Range {
            source: LuminanceRange {
                min_nits: 0.0,
                max_nits: 1000.0,
            },
            target: LuminanceRange {
                min_nits: tgt_min,
                max_nits: 400.0,
            },
        };
        let want_zero = bt2390_eetf_nits_with_black(0.0, range);
        let mut prev = -1.0_f32;
        for nits in [0.0_f32, 2e-6, 0.01, 0.5, 5.0, 50.0, 250.0, 1000.0] {
            let pq = linear_to_pq(nits / PQ_MAX_NITS);
            let px = render_solid_f16_pixel(&ctx, &mut compositor, [pq, pq, pq, 1.0], u);
            assert!(
                px[0].is_finite() && px[0] >= prev - 0.05,
                "tgt_min={tgt_min} nits={nits} px={px:?} prev={prev}"
            );
            if nits <= 2e-6 {
                assert!(
                    (px[0] - want_zero).abs() < 0.05,
                    "tgt_min={tgt_min} nits={nits} got={} want={want_zero}",
                    px[0]
                );
            }
            prev = px[0];
        }
    }
}

#[test]
fn hlg_pre_oetf_inv_black_lift_anchors_lb_without_double_lift() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let cfg = HdrContentConfig {
        tone_map: ToneMapOperator::Bt2390Eetf,
        ..HdrContentConfig::default()
    };
    let display = HlgDisplayRange {
        min_lum_nits: 0.5,
        peak_nits: 400.0,
    };
    let u = QuadColorUniforms::from_hdr_config(
        INPUT_KIND_HLG,
        &cfg,
        identity_mat3(),
        400.0,
        display.peak_nits,
        ALPHA_MODE_STRAIGHT,
    )
    .with_black_floor(0.0, display.min_lum_nits)
    .with_hlg_display_black(display.min_lum_nits);
    assert!((u.black_params[2] - hlg_black_lift_beta(display)).abs() < 1e-6);

    let black = render_solid_f16_pixel(&ctx, &mut compositor, [0.0, 0.0, 0.0, 1.0], u);
    assert!(
        (black[0] - display.min_lum_nits).abs() < 0.02,
        "HLG black={black:?} want={}",
        display.min_lum_nits
    );
    let mid = render_solid_f16_pixel(&ctx, &mut compositor, [0.5, 0.5, 0.5, 1.0], u);
    let want_mid = hlg_ootf_nits_rgb([0.5; 3], display)[0];
    assert!(
        (mid[0] - want_mid).abs() < 0.5,
        "HLG mid={mid:?} want={want_mid}"
    );
    let white = render_solid_f16_pixel(&ctx, &mut compositor, [1.0, 1.0, 1.0, 1.0], u);
    assert!(
        (white[0] - display.peak_nits).abs() < 1.0,
        "HLG white={white:?} want={}",
        display.peak_nits
    );
}

#[test]
fn negative_scrgb_and_unclipped_hdr_channels_preserve_without_nan() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let [r0, r1, r2] = QuadColorUniforms::mat3_to_rows(rec709_to_bt2020_matrix());
    let mut scrgb_u = hdr_pass_u(INPUT_KIND_EXT_LINEAR);
    scrgb_u.primaries_row0 = r0;
    scrgb_u.primaries_row1 = r1;
    scrgb_u.primaries_row2 = r2;
    let scrgb_src = [-0.2_f32, 0.8, 0.1, 1.0];
    let want_bt2020 = mul_mat3_vec3(
        rec709_to_bt2020_matrix(),
        [
            scrgb_src[0] * 80.0,
            scrgb_src[1] * 80.0,
            scrgb_src[2] * 80.0,
        ],
    );
    let scrgb_px = render_tex_f16_pixel(&ctx, &mut compositor, scrgb_src, scrgb_u);
    assert!(scrgb_px[0].is_finite() && (scrgb_px[1] - want_bt2020[1]).abs() < 1.0);
    assert!(scrgb_px[0] > 0.0 && scrgb_px[0] < want_bt2020[0] + 1.0);

    let neg_hdr_u = hdr_pass_u(INPUT_KIND_EXT_LINEAR).with_ext_linear_primary_max_nits(1000.0);
    let neg_px = render_tex_f16_pixel(&ctx, &mut compositor, [2.0, -0.3, 0.2, 1.0], neg_hdr_u);
    assert!(
        neg_px.iter().all(|c| c.is_finite()) && neg_px[0] > 1200.0,
        "neg_px={neg_px:?}"
    );
}

#[test]
fn stage_6b_oklab_gamut_compression_preserves_hue_and_intent() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let r2020_to_709 = bt2020_to_rec709_matrix();
    let [r0, r1, r2] = QuadColorUniforms::mat3_to_rows(identity_mat3());
    for (relative, flag) in [(false, 0), (true, COLOR_FLAG_GAMUT_INTENT_RELATIVE)] {
        let mut u = sdr_u(SdrEotfMode::SrgbPiecewise)
            .with_output_is_sdr(true, DEFAULT_SDR_WHITE_NITS)
            .with_relative_gamut_intent(relative);
        assert_eq!(u.color_flags & COLOR_FLAG_GAMUT_INTENT_RELATIVE, flag);
        u.primaries_row0 = r0;
        u.primaries_row1 = r1;
        u.primaries_row2 = r2;
        u.sdr_eotf_mode = 3;
        u.params_a[1] = 1.0;

        for src in [[1.0_f32, 0.0, 0.0], [0.0, 0.0, 1.0]] {
            let gpu_enc =
                render_solid_f16_pixel(&ctx, &mut compositor, [src[0], src[1], src[2], 1.0], u);
            let gpu_lin709 = [
                kylver_core::hdr::decode_sdr_eotf_scalar(gpu_enc[0], SdrEotfMode::SrgbPiecewise),
                kylver_core::hdr::decode_sdr_eotf_scalar(gpu_enc[1], SdrEotfMode::SrgbPiecewise),
                kylver_core::hdr::decode_sdr_eotf_scalar(gpu_enc[2], SdrEotfMode::SrgbPiecewise),
            ];
            let cpu_lin709 = compress_bt2020_to_gamut(
                src,
                GamutCompressionTarget {
                    bt2020_to_dst: r2020_to_709,
                    intent: if relative {
                        GamutMappingIntent::Relative
                    } else {
                        GamutMappingIntent::Perceptual
                    },
                    unclipped_hdr_passthrough: false,
                },
            );
            for c in 0..3 {
                assert!(
                    (gpu_lin709[c] - cpu_lin709[c]).abs() < 0.02,
                    "relative={relative} src={src:?} gpu={gpu_lin709:?} cpu={cpu_lin709:?}"
                );
            }
            assert_hue_preserved(src, gpu_lin709, 1.0);
        }
    }
}

#[test]
fn capture_blit_wgsl_uses_oklab_bt2020_to_rec709_without_nan() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let (src_tex, _src_view) =
        create_rgba16f_texture(&ctx, (4, 4), &[[203.0_f32, 0.0, 0.0, 1.0]; 16]);
    let dst_tex = render_target(
        &ctx,
        "capture-blit-oklab",
        (4, 4),
        wgpu::TextureFormat::Rgba8Unorm,
    );
    let dst_fmt = fourcc_to_client_format(DRM_FORMAT_ABGR8888).expect("ABGR8888 format");
    let tonemap = HdrCaptureTonemapParams::from_eotf(
        DEFAULT_SDR_WHITE_NITS,
        DEFAULT_SDR_WHITE_NITS,
        SdrEotfMode::SrgbPiecewise,
    );
    let mut blitter = DmabufCaptureBlitter::default();
    let mut enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("capture-blit-oklab-enc"),
        });
    let _ = blitter
        .encode_blit_to_texture(
            &ctx,
            &mut enc,
            &src_tex,
            wgpu::TextureFormat::Rgba16Float,
            (4, 4),
            CaptureCropRect::new(0, 0, 4, 4),
            &dst_tex,
            dst_fmt,
            Some(tonemap),
        )
        .expect("encode capture blit");
    let _ = ctx.queue().submit([enc.finish()]);
    let rgba = readback_texture_rgba(&ctx, &dst_tex, 4, 4).expect("readback rgba");
    let lin = [
        kylver_core::hdr::decode_sdr_eotf_scalar(
            f32::from(rgba[0]) / 255.0,
            SdrEotfMode::SrgbPiecewise,
        ),
        kylver_core::hdr::decode_sdr_eotf_scalar(
            f32::from(rgba[1]) / 255.0,
            SdrEotfMode::SrgbPiecewise,
        ),
        kylver_core::hdr::decode_sdr_eotf_scalar(
            f32::from(rgba[2]) / 255.0,
            SdrEotfMode::SrgbPiecewise,
        ),
    ];
    assert_hue_preserved([1.0, 0.0, 0.0], lin, 1.5);
}
