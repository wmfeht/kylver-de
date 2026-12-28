// SPDX-License-Identifier: MIT

use super::hdr::{create_rgba16f_texture, encode_scene_to_f16, render_solid_f16_pixel, sdr_u};
use super::*;
use crate::capture_readback::{CaptureCropRect, DmabufCaptureBlitter, HdrCaptureTonemapParams};
use crate::compositor::{
    ALPHA_MODE_PREMULTIPLIED_OPTICAL, ALPHA_MODE_STRAIGHT, COLOR_FLAG_GAMUT_INTENT_RELATIVE,
    INPUT_KIND_EXT_LINEAR, INPUT_KIND_HLG, INPUT_KIND_PQ, QuadColorUniforms,
    readback_texture_rgba_f32,
};
use crate::format_table::{DRM_FORMAT_ABGR8888, fourcc_to_client_format};
use crate::wgpu;
use kylver_core::hdr::{
    Bt2390Range, GamutCompressionTarget, GamutMappingIntent, HlgDisplayRange, LuminanceRange,
    PQ_MAX_NITS, bt2020_to_oklab, bt2020_to_rec709_matrix, bt2390_eetf_nits_with_black,
    compress_bt2020_to_gamut, decode_bt1886_scalar, decode_sdr_eotf_scalar, hlg_black_lift_beta,
    hlg_ootf_nits_rgb, identity_mat3, linear_to_pq, mul_mat3_vec3, rec709_to_bt2020_matrix,
};

const BT2020_LUMA: [f32; 3] = [0.2627, 0.6780, 0.0593];
use kylver_tokens::hdr::{
    DEFAULT_SDR_WHITE_NITS, HdrContentConfig, SdrEotfMode, SdrToHdrConfig, ToneMapOperator,
};
use std::sync::atomic::{AtomicU64, Ordering};

fn render_tex_f16_pixel(
    ctx: &VulkanHostContext,
    compositor: &mut SceneCompositor,
    pixel: [f32; 4],
    uniforms: QuadColorUniforms,
) -> [f32; 4] {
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

fn decode_srgb_rgb(enc: [f32; 3]) -> [f32; 3] {
    [
        decode_sdr_eotf_scalar(enc[0], SdrEotfMode::SrgbPiecewise),
        decode_sdr_eotf_scalar(enc[1], SdrEotfMode::SrgbPiecewise),
        decode_sdr_eotf_scalar(enc[2], SdrEotfMode::SrgbPiecewise),
    ]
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

    let neg_src = [2.0_f32, -0.3, 0.2, 1.0];
    let neg_hdr_u = hdr_pass_u(INPUT_KIND_EXT_LINEAR).with_ext_linear_primary_max_nits(1000.0);
    let neg_px = render_tex_f16_pixel(&ctx, &mut compositor, neg_src, neg_hdr_u);
    let want_neg = compress_bt2020_to_gamut(
        [neg_src[0], neg_src[1], neg_src[2]],
        GamutCompressionTarget {
            bt2020_to_dst: identity_mat3(),
            intent: GamutMappingIntent::Perceptual,
            unclipped_hdr_passthrough: true,
        },
    );
    assert!(neg_px[1] >= 0.0, "neg_px={neg_px:?}");
    for c in 0..3 {
        assert!(
            neg_px[c].is_finite() && (neg_px[c] - want_neg[c] * 1000.0).abs() < 2.0,
            "ch={c} neg_px={neg_px:?} want={}",
            want_neg[c] * 1000.0
        );
    }
}

fn apply_b5_sat_and_compress_rec709(rgb: [f32; 3], sat: f32) -> [f32; 3] {
    let y = rgb[0] * BT2020_LUMA[0] + rgb[1] * BT2020_LUMA[1] + rgb[2] * BT2020_LUMA[2];
    let sat_2020 = [
        (y + (rgb[0] - y) * sat).max(0.0),
        (y + (rgb[1] - y) * sat).max(0.0),
        (y + (rgb[2] - y) * sat).max(0.0),
    ];
    compress_bt2020_to_gamut(
        sat_2020,
        GamutCompressionTarget {
            bt2020_to_dst: bt2020_to_rec709_matrix(),
            intent: GamutMappingIntent::Perceptual,
            unclipped_hdr_passthrough: false,
        },
    )
}

#[test]
fn path_b_step_b5_sdr_saturation_compresses_negative_bt2020_before_clip() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let sat = 0.8_f32;
    let src = [0.85_f32, -0.25, 0.15];
    let cfg = HdrContentConfig {
        tone_map: ToneMapOperator::HardClip,
        saturation: sat,
        ..HdrContentConfig::default()
    };
    let u = QuadColorUniforms::from_hdr_config(
        INPUT_KIND_EXT_LINEAR,
        &cfg,
        identity_mat3(),
        DEFAULT_SDR_WHITE_NITS,
        DEFAULT_SDR_WHITE_NITS,
        ALPHA_MODE_STRAIGHT,
    )
    .with_ext_linear_primary_max_nits(DEFAULT_SDR_WHITE_NITS)
    .with_output_is_sdr(true, DEFAULT_SDR_WHITE_NITS);

    let gpu_enc = render_tex_f16_pixel(&ctx, &mut compositor, [src[0], src[1], src[2], 1.0], u);
    let gpu_lin709 = decode_srgb_rgb([gpu_enc[0], gpu_enc[1], gpu_enc[2]]);
    let compressed = compress_bt2020_to_gamut(
        src,
        GamutCompressionTarget {
            bt2020_to_dst: identity_mat3(),
            intent: GamutMappingIntent::Perceptual,
            unclipped_hdr_passthrough: false,
        },
    );
    let cpu_lin709 = apply_b5_sat_and_compress_rec709(compressed, sat);
    let clipped_709 = apply_b5_sat_and_compress_rec709(src, sat);
    for c in 0..3 {
        assert!(
            (gpu_lin709[c] - cpu_lin709[c]).abs() < 0.02,
            "ch={c} gpu={gpu_lin709:?} cpu={cpu_lin709:?}"
        );
    }
    let max_delta = (0..3)
        .map(|c| (gpu_lin709[c] - clipped_709[c]).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        max_delta > 0.03,
        "expected Oklab compression to differ from hard clip: gpu={gpu_lin709:?} clipped={clipped_709:?}"
    );
    assert_hue_preserved(src, gpu_lin709, 2.0);
}

#[test]
fn bt1886_optically_premultiplied_deferred_black_trim_round_trips() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let range = LuminanceRange {
        min_nits: 0.5,
        max_nits: 100.0,
    };
    let black_off = 0.02_f32;
    let cfg = SdrToHdrConfig {
        sdr_white_nits: DEFAULT_SDR_WHITE_NITS,
        eotf: SdrEotfMode::Bt1886 {
            min_lum: range.min_nits,
            max_lum: range.max_nits,
        },
        black_level_offset: black_off,
        ..SdrToHdrConfig::default()
    };
    let u = QuadColorUniforms::from_sdr_config(
        &cfg,
        rec709_to_bt2020_matrix(),
        ALPHA_MODE_PREMULTIPLIED_OPTICAL,
    );

    for e_in in [0.0_f32, 0.25, 0.5, 0.85, 1.0] {
        let px = render_solid_f16_pixel(&ctx, &mut compositor, [e_in, e_in, e_in, 1.0], u);
        let trimmed = ((e_in + black_off) / (1.0 + black_off)).clamp(0.0, 1.0);
        let want = decode_bt1886_scalar(trimmed, range) * DEFAULT_SDR_WHITE_NITS;
        assert!(
            (px[0] - want).abs() < 0.15,
            "e_in={e_in} got={px:?} want={want}"
        );
    }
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
            let gpu_lin709 = decode_srgb_rgb([gpu_enc[0], gpu_enc[1], gpu_enc[2]]);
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
    let lin = decode_srgb_rgb([
        f32::from(rgba[0]) / 255.0,
        f32::from(rgba[1]) / 255.0,
        f32::from(rgba[2]) / 255.0,
    ]);
    assert_hue_preserved([1.0, 0.0, 0.0], lin, 1.5);
}
