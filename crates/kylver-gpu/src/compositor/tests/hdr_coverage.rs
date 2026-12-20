// SPDX-License-Identifier: MIT

//! Additional HDR branch coverage tests: HLG `source_max_nits` derivation, non-finite config
//! sanitization, `PremultipliedOptical` + deferred black trim, signed `set_tf_power` mirroring,
//! Display-P3 primaries, 10-bit limited range, and Stage 6b `*Srgb` + `Gamma22` targets.

use super::hdr::{create_rgba16f_texture, encode_scene_to_f16};
use super::*;
use crate::compositor::{
    ALPHA_MODE_PREMULTIPLIED_ELECTRICAL, ALPHA_MODE_PREMULTIPLIED_OPTICAL, ALPHA_MODE_STRAIGHT,
    INPUT_KIND_HLG, QuadColorUniforms, readback_texture_rgba_f32,
};
use kylver_core::hdr::{display_p3_to_bt2020_matrix, identity_mat3, rec709_to_bt2020_matrix};
use kylver_tokens::hdr::{HdrContentConfig, SdrEotfMode, SdrToHdrConfig, ToneMapOperator};

#[test]
fn hlg_uses_target_peak_times_exposure_and_uniforms_sanitize_non_finite_configs() {
    let cfg = HdrContentConfig {
        exposure_ev: 1.0, // 2.0x gain
        tone_map: ToneMapOperator::Bt2390Eetf,
        ..HdrContentConfig::default()
    };
    for peak in [203.0_f32, 400.0_f32] {
        let u = QuadColorUniforms::from_hdr_config(
            INPUT_KIND_HLG,
            &cfg,
            identity_mat3(),
            1000.0,
            peak,
            ALPHA_MODE_STRAIGHT,
        );
        assert!(
            (u.params_b[1] - peak * 2.0).abs() < 1e-3,
            "HLG peak {peak}: expected source_max_eff={}, got {}",
            peak * 2.0,
            u.params_b[1]
        );
        assert_eq!(u.params_b[2], peak);
    }

    let bad_hdr = HdrContentConfig {
        exposure_ev: f32::NAN,
        midtone_gamma: f32::INFINITY,
        rolloff_knee: f32::NEG_INFINITY,
        saturation: f32::NAN,
        black_level_offset: f32::INFINITY,
        ..HdrContentConfig::default()
    };
    let u = QuadColorUniforms::from_hdr_config(
        INPUT_KIND_HLG,
        &bad_hdr,
        identity_mat3(),
        f32::NAN,
        400.0,
        ALPHA_MODE_STRAIGHT,
    );
    assert!(
        u.params_a
            .iter()
            .chain(u.params_b.iter())
            .all(|v| v.is_finite())
    );
    assert_eq!(u.params_a[0], 1.0);
    assert_eq!(u.params_a[1], 1.0);
}

#[test]
fn optical_premul_black_trim_signed_power_display_p3_limited_10bit_and_stage6b_srgb() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

    // 1. PremultipliedOptical + deferred electrical black-floor trim (alpha = 0.5, black = 0.02).
    let opt_cfg = SdrToHdrConfig {
        sdr_white_nits: 200.0,
        eotf: SdrEotfMode::Gamma22,
        black_level_offset: 0.02,
        ..SdrToHdrConfig::default()
    };
    let opt_u = QuadColorUniforms::from_sdr_config(
        &opt_cfg,
        rec709_to_bt2020_matrix(),
        ALPHA_MODE_PREMULTIPLIED_OPTICAL,
    );
    let opt_items = [SceneItem::SolidRect {
        pose: WindowPose {
            rect: Rect::new(0.0, 0.0, 2.0, 2.0),
            ..WindowPose::default()
        },
        corner_radius_px: 0.0,
        color: [0.0, 0.0, 0.0, 0.5],
        clip_rect: None,
        color_uniforms: Some(opt_u),
    }];
    let (opt_tex, _) = encode_scene_to_f16(
        &ctx,
        &mut compositor,
        &unscaled((2, 2), [0.0; 4], &opt_items),
        &mut SceneResources::default(),
    );
    let opt_px = readback_texture_rgba_f32(&ctx, &opt_tex, 2, 2).expect("f32")[0];
    let expected_lift = (0.02_f32 / 1.02).powf(2.2) * 200.0 * 0.5;
    assert!(
        (opt_px[0] - expected_lift).abs() < 0.05,
        "PremultipliedOptical deferred black trim expected {expected_lift:.4}, got {opt_px:?}"
    );

    // 2. Signed set_tf_power mirroring is finite and matches positive power curve.
    let pwr_cfg = SdrToHdrConfig {
        sdr_white_nits: 200.0,
        eotf: SdrEotfMode::Custom { gamma: 2.5 },
        ..SdrToHdrConfig::default()
    };
    let pwr_u = QuadColorUniforms::from_sdr_config(
        &pwr_cfg,
        rec709_to_bt2020_matrix(),
        ALPHA_MODE_STRAIGHT,
    );
    let pwr_items = [SceneItem::SolidRect {
        pose: WindowPose {
            rect: Rect::new(0.0, 0.0, 2.0, 2.0),
            ..WindowPose::default()
        },
        corner_radius_px: 0.0,
        color: [-0.25, 0.5, 0.0, 1.0],
        clip_rect: None,
        color_uniforms: Some(pwr_u),
    }];
    let (pwr_tex, _) = encode_scene_to_f16(
        &ctx,
        &mut compositor,
        &unscaled((2, 2), [0.0; 4], &pwr_items),
        &mut SceneResources::default(),
    );
    let pwr_px = readback_texture_rgba_f32(&ctx, &pwr_tex, 2, 2).expect("f32")[0];
    let mirrored_709 = [-(0.25_f32.powf(2.5)), 0.5_f32.powf(2.5), 0.0];
    let expected_2020 = kylver_core::hdr::mul_mat3_vec3(rec709_to_bt2020_matrix(), mirrored_709);
    for (ch, &exp_norm) in expected_2020.iter().enumerate() {
        let exp_nits = exp_norm.max(0.0) * 200.0;
        assert!(
            (pwr_px[ch] - exp_nits).abs() < 0.1,
            "signed set_tf_power ch {ch}: expected {exp_nits:.3} nits, got {pwr_px:?}"
        );
    }
    assert!(
        pwr_px[0] < 9.0,
        "negative red must mirror through origin before gamut matrix (not clamp to 0): {pwr_px:?}"
    );

    // 3. Display-P3 pure red maps to higher BT.2020 red than Rec.709 pure red.
    let base_sdr = SdrToHdrConfig {
        sdr_white_nits: 200.0,
        eotf: SdrEotfMode::Gamma22,
        ..SdrToHdrConfig::default()
    };
    let p3_u = QuadColorUniforms::from_sdr_config(
        &base_sdr,
        display_p3_to_bt2020_matrix(),
        ALPHA_MODE_STRAIGHT,
    );
    let r709_u = QuadColorUniforms::from_sdr_config(
        &base_sdr,
        rec709_to_bt2020_matrix(),
        ALPHA_MODE_STRAIGHT,
    );
    let gamut_items = [
        SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(0.0, 0.0, 2.0, 2.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [1.0, 0.0, 0.0, 1.0],
            clip_rect: None,
            color_uniforms: Some(p3_u),
        },
        SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(2.0, 0.0, 2.0, 2.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [1.0, 0.0, 0.0, 1.0],
            clip_rect: None,
            color_uniforms: Some(r709_u),
        },
    ];
    let (gamut_tex, _) = encode_scene_to_f16(
        &ctx,
        &mut compositor,
        &unscaled((4, 2), [0.0; 4], &gamut_items),
        &mut SceneResources::default(),
    );
    let gp = readback_texture_rgba_f32(&ctx, &gamut_tex, 4, 2).expect("f32");
    assert!(
        gp[0][0] > gp[2][0] + 10.0,
        "Display-P3 red must exceed Rec.709 red in BT.2020: p3={:?}, rec709={:?}",
        gp[0],
        gp[2]
    );

    // 4. 10-bit narrow range: 64/1023 -> 0.0 (before / 0.5) and 940/1023 -> 200.0 nits.
    let lim10_u = r709_u
        .with_alpha_mode(ALPHA_MODE_PREMULTIPLIED_ELECTRICAL)
        .with_limited_range(true, true);
    let (l10_tex, l10_view) = create_rgba16f_texture(
        &ctx,
        (4, 1),
        &[
            [64.0 / 1023.0, 64.0 / 1023.0, 64.0 / 1023.0, 0.5],
            [64.0 / 1023.0, 64.0 / 1023.0, 64.0 / 1023.0, 0.5],
            [940.0 / 1023.0, 940.0 / 1023.0, 940.0 / 1023.0, 1.0],
            [940.0 / 1023.0, 940.0 / 1023.0, 940.0 / 1023.0, 1.0],
        ],
    );
    let _keep_l10 = l10_tex;
    let ext = [external(55, &l10_view)];
    let lim_items = [SceneItem::TexturedQuad {
        texture: SceneTextureKey::ExternalView(55),
        quad: SceneQuad {
            color_uniforms: Some(lim10_u),
            ..SceneQuad::new(WindowPose {
                rect: Rect::new(0.0, 0.0, 4.0, 1.0),
                ..WindowPose::default()
            })
        },
    }];
    let (lim_out, _) = encode_scene_to_f16(
        &ctx,
        &mut compositor,
        &unscaled((4, 1), [0.0; 4], &lim_items),
        &mut SceneResources {
            external_views: &ext,
            ..SceneResources::default()
        },
    );
    let lp = readback_texture_rgba_f32(&ctx, &lim_out, 4, 1).expect("f32");
    assert!(lp[0][0].abs() < 1e-3, "10-bit narrow black got {:?}", lp[0]);
    assert!(
        (lp[3][0] - 200.0).abs() < 2.0,
        "10-bit narrow white got {:?}",
        lp[3]
    );

    // 5. Stage 6b on *Srgb target with Gamma22 + PremultipliedOptical.
    let srgb_target = render_target(
        &ctx,
        "hdr-stage6b-srgb",
        (4, 4),
        wgpu::TextureFormat::Rgba8UnormSrgb,
    );
    let srgb_view = srgb_target.create_view(&wgpu::TextureViewDescriptor::default());
    let opt_srgb_items = [SceneItem::SolidRect {
        pose: WindowPose {
            rect: Rect::new(0.0, 0.0, 4.0, 4.0),
            ..WindowPose::default()
        },
        corner_radius_px: 0.0,
        color: [0.5, 0.5, 0.5, 0.5],
        clip_rect: None,
        color_uniforms: Some(
            QuadColorUniforms::from_sdr_config(
                &base_sdr,
                rec709_to_bt2020_matrix(),
                ALPHA_MODE_PREMULTIPLIED_OPTICAL,
            )
            .with_output_is_sdr(true, 200.0),
        ),
    }];
    let mut enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("stage6b-srgb-enc"),
        });
    compositor
        .encode_scene_pass(
            &ctx,
            &mut enc,
            &srgb_view,
            wgpu::TextureFormat::Rgba8UnormSrgb,
            &unscaled((4, 4), [0.0, 0.0, 0.0, 1.0], &opt_srgb_items),
            &mut SceneResources::default(),
        )
        .expect("Stage 6b *Srgb");
    let _ = ctx.queue().submit([enc.finish()]);
    let srgb_px = readback_texture_rgba(&ctx, &srgb_target, 4, 4).expect("rgba");
    // Input linear optical = 0.5^2.2 = 0.2176; / 0.5 = 0.4353; * 0.5 premul = 0.2176 -> sRGB ~128.
    assert!(
        srgb_px[0].abs_diff(128) <= 3,
        "Stage 6b *Srgb Gamma22 PremultipliedOptical expected ~128, got {:?}",
        &srgb_px[0..4]
    );
}
