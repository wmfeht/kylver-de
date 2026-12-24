// SPDX-License-Identifier: MIT

use super::*;

fn assert_close(got: f32, want: f32, eps: f32) {
    assert!((got - want).abs() < eps, "got={got} want={want} eps={eps}");
}

fn assert_unit_finite(rgb: [f32; 3]) {
    assert!(rgb.iter().all(|c| c.is_finite() && (0.0..=1.0).contains(c)));
}

fn lum_range(min_nits: f32, max_nits: f32) -> LuminanceRange {
    LuminanceRange { min_nits, max_nits }
}

fn bt2390_range(src: (f32, f32), tgt: (f32, f32)) -> Bt2390Range {
    Bt2390Range {
        source: lum_range(src.0, src.1),
        target: lum_range(tgt.0, tgt.1),
    }
}

fn bt1886_itu_reference_norm(v: f32, range: LuminanceRange) -> f32 {
    let g = 2.4_f64;
    let lw_g = f64::from(range.max_nits).powf(1.0 / g);
    let lb_g = f64::from(range.min_nits).powf(1.0 / g);
    let a = (lw_g - lb_g).powf(g);
    let b = lb_g / (lw_g - lb_g);
    ((a * (f64::from(v) + b).max(0.0).powf(g)) / f64::from(range.max_nits)) as f32
}

#[test]
fn bt1886_eotf_matches_itu_reference_and_fallbacks() {
    for range in [
        lum_range(0.05, 100.0),
        lum_range(0.5, 200.0),
        lum_range(0.005, 100.0),
    ] {
        for step in 0..=10 {
            let v = step as f32 * 0.1;
            assert_close(
                decode_bt1886_scalar(v, range),
                bt1886_itu_reference_norm(v, range),
                1e-4,
            );
        }
        assert_close(
            decode_bt1886_scalar(0.0, range) * range.max_nits,
            range.min_nits,
            1e-4,
        );
        assert_close(decode_bt1886_scalar(1.0, range), 1.0, 1e-5);
    }
    for range in [
        lum_range(0.0, 100.0),
        lum_range(-1.0, 100.0),
        lum_range(100.0, 100.0),
        lum_range(f32::NAN, 100.0),
        lum_range(0.1, f32::INFINITY),
    ] {
        assert_close(bt1886_k(range), 0.0, 1e-7);
    }
    let g24 = decode_sdr_eotf_scalar(0.5, SdrEotfMode::Gamma24);
    assert_close(decode_bt1886_scalar(0.5, lum_range(0.0, 100.0)), g24, 1e-6);
    assert_close(
        decode_bt1886_scalar(-0.5, lum_range(0.01, 100.0)),
        0.0,
        1e-7,
    );
    assert_close(
        decode_bt1886_scalar(f32::NAN, lum_range(0.1, 100.0)),
        0.0,
        1e-7,
    );
}

#[test]
fn bt2390_black_floor_continuity_bypass_and_monotonicity() {
    let cases = [
        (120.0, bt2390_range((0.0, 200.0), (0.0, 400.0)), 120.0),
        (0.0, bt2390_range((0.0, 1000.0), (0.0, 400.0)), 0.0),
        (0.0, bt2390_range((0.0, 1000.0), (0.5, 400.0)), 0.5),
        (0.0, bt2390_range((0.5, 1000.0), (0.1, 400.0)), 0.5),
        (f32::NAN, bt2390_range((0.0, 1000.0), (0.1, 400.0)), 0.0),
    ];
    for (l, range, want) in cases {
        assert_close(bt2390_eetf_nits_with_black(l, range), want, 1e-5);
    }
    let zero_floor = bt2390_range((0.0, 1000.0), (0.0, 400.0));
    assert_close(
        bt2390_eetf_nits(350.0, 1000.0, 400.0),
        bt2390_eetf_nits_with_black(350.0, zero_floor),
        1e-6,
    );
    let lifted = bt2390_range((0.0, 1000.0), (0.5, 400.0));
    assert_close(bt2390_eetf_nits_with_black(2e-6, lifted), 0.5, 0.02);

    let sweeps = [
        bt2390_range((0.0, 1000.0), (0.1, 400.0)),
        bt2390_range((0.0, 1000.0), (10.0, 400.0)),
        bt2390_range((0.0, 400.0), (0.5, 1000.0)),
        bt2390_range((0.2, 1000.0), (2.0, 600.0)),
    ];
    for range in sweeps {
        let mut prev = -1.0_f32;
        for l in [0.0, 5e-7, 1e-6, 2e-6, 1e-5, 1e-4, 1e-2, 0.1, 1.0] {
            let y = bt2390_eetf_nits_with_black(l, range);
            assert!(y.is_finite() && y >= prev - 1e-5);
            prev = y;
        }
        for step in 1..=100 {
            let l = step as f32 * (range.source.max_nits / 100.0);
            let y = bt2390_eetf_nits_with_black(l, range);
            assert!(y.is_finite() && y >= prev - 1e-4);
            prev = y;
        }
    }
    let capped = bt2390_range((0.0, 1000.0), (10.0, 400.0));
    assert_close(
        bt2390_eetf_nits_with_black(0.0, capped),
        bt2390_eetf_nits_with_black(2e-6, capped),
        1e-2,
    );
}

#[test]
fn hlg_pre_oetf_inv_black_lift_anchors_lb_and_peak() {
    let displays = [
        HlgDisplayRange {
            min_lum_nits: 0.005,
            peak_nits: 1000.0,
        },
        HlgDisplayRange {
            min_lum_nits: 0.1,
            peak_nits: 400.0,
        },
        HlgDisplayRange {
            min_lum_nits: 1.0,
            peak_nits: 1000.0,
        },
        HlgDisplayRange {
            min_lum_nits: 0.5,
            peak_nits: 2000.0,
        },
    ];
    for display in displays {
        let black = hlg_ootf_nits_rgb([0.0; 3], display);
        let white = hlg_ootf_nits_rgb([1.0; 3], display);
        assert_close(black[0], display.min_lum_nits, 1e-3);
        assert_close(white[0], display.peak_nits, 1e-2);
    }
    let zero_black = HlgDisplayRange {
        min_lum_nits: 0.0,
        peak_nits: 1000.0,
    };
    assert_close(hlg_black_lift_beta(zero_black), 0.0, 1e-7);
    assert_close(hlg_ootf_nits_rgb([0.0; 3], zero_black)[0], 0.0, 1e-7);
    assert_close(hlg_apply_black_lift_signal(0.25, 0.0), 0.25, 1e-7);
}

#[test]
fn oklab_gamut_compression_preserves_in_gamut_and_hue() {
    let r709_to_2020 = rec709_to_bt2020_matrix();
    let r2020_to_709 = bt2020_to_rec709_matrix();
    let hue_of = |rgb: [f32; 3]| {
        let lab = bt2020_to_oklab(rgb);
        lab.b.atan2(lab.a).to_degrees().rem_euclid(360.0)
    };
    let in_gamut = GamutCompressionTarget {
        bt2020_to_dst: r2020_to_709,
        intent: GamutMappingIntent::Perceptual,
        unclipped_hdr_passthrough: false,
    };
    for sample in [[0.2_f32, 0.5, 0.8], [0.9, 0.1, 0.4], [0.0; 3], [1.0; 3]] {
        let out = compress_bt2020_to_gamut(mul_mat3_vec3(r709_to_2020, sample), in_gamut);
        for c in 0..3 {
            assert_close(out[c], sample[c], 1e-4);
        }
    }
    let primaries = [
        [1.0_f32, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 1.0, 1.0],
        [1.0, 0.0, 1.0],
        [1.0, 1.0, 0.0],
    ];
    for intent in [GamutMappingIntent::Perceptual, GamutMappingIntent::Relative] {
        let target = GamutCompressionTarget {
            bt2020_to_dst: r2020_to_709,
            intent,
            unclipped_hdr_passthrough: false,
        };
        for rgb in primaries {
            let dst = compress_bt2020_to_gamut(rgb, target);
            assert_unit_finite(dst);
            let diff = (hue_of(rgb) - hue_of(mul_mat3_vec3(r709_to_2020, dst)))
                .abs()
                .rem_euclid(360.0);
            assert_close(diff.min(360.0 - diff), 0.0, 0.5);
        }
    }
}

#[test]
fn oklab_handles_negative_lms_achromatic_passthrough_and_p3() {
    let bt2020_target = GamutCompressionTarget {
        bt2020_to_dst: identity_mat3(),
        intent: GamutMappingIntent::Relative,
        unclipped_hdr_passthrough: false,
    };
    assert_unit_finite(compress_bt2020_to_gamut([0.7, -0.4, 0.2], bt2020_target));
    let low = compress_bt2020_to_gamut([-0.2; 3], bt2020_target);
    assert_close(low[0], 0.0, 1e-6);
    let high = compress_bt2020_to_gamut([1.4; 3], bt2020_target);
    assert_close(high[0], 1.0, 1e-6);

    let hdr_target = GamutCompressionTarget {
        bt2020_to_dst: bt2020_to_rec709_matrix(),
        intent: GamutMappingIntent::Relative,
        unclipped_hdr_passthrough: true,
    };
    let bright = compress_bt2020_to_gamut([3.0, 0.0, 0.0], hdr_target);
    assert!(bright[0] > 2.0 && bright[0] > bright[1] * 4.0);

    let bt2020_to_p3 =
        invert_mat3(display_p3_to_bt2020_matrix()).expect("Display-P3 matrix invertible");
    let p3_target = GamutCompressionTarget {
        bt2020_to_dst: bt2020_to_p3,
        intent: GamutMappingIntent::Perceptual,
        unclipped_hdr_passthrough: false,
    };
    assert_unit_finite(compress_bt2020_to_gamut([0.0, 1.0, 0.0], p3_target));
}
