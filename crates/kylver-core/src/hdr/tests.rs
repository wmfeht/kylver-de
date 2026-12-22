// SPDX-License-Identifier: MIT

//! Unit tests for `kylver-core::hdr` matcher, 6-tier resolver, color math, and reducer actions.

use super::*;
use crate::action::Action;
use crate::effect::Effect;
use crate::geometry::{Size, WindowId};
use crate::output::OutputId;
use crate::reducer::reduce;
use crate::state::CompositorState;

fn make_rule(
    id: &str,
    app_id: MatchPattern,
    title: Option<MatchPattern>,
    output_name: Option<&str>,
    output_serial: Option<&str>,
    sdr_white: f32,
) -> WindowHdrRule {
    WindowHdrRule {
        id: id.to_owned(),
        label: id.to_owned(),
        enabled: true,
        matcher: WindowHdrMatcher {
            app_id,
            title,
            output_name: output_name.map(str::to_owned),
            output_serial: output_serial.map(str::to_owned),
        },
        sdr: SdrToHdrPatch {
            sdr_white_nits: Some(sdr_white),
            ..SdrToHdrPatch::default()
        },
        hdr: HdrContentPatch::default(),
        session_gen: 0,
    }
}

#[test]
fn glob_matcher_unicode_escapes_and_non_recursive_worst_case() {
    assert!(glob_match_unicode(
        "*café*",
        "My CAFÉ App".to_lowercase().as_str()
    ));
    assert!(glob_match_unicode(r"\*unsaved\.rs", "*unsaved.rs"));
    assert!(!glob_match_unicode(r"\*unsaved.rs", "otherunsaved.rs"));
    assert!(glob_match_unicode(r"file\?.txt", "file?.txt"));
    assert!(!glob_match_unicode(r"file\?.txt", "fileA.txt"));
    assert!(glob_match_unicode(r"a\\b", r"a\b"));
    assert!(!glob_match_unicode("?", ""));
    assert!(glob_match_unicode("*", ""));
    assert!(!glob_match_unicode("a*", ""));

    // Classic exponential-backtracking killer completes instantaneously in O(N*M).
    let pattern = format!("{}b", "*a".repeat(30));
    let text = "a".repeat(80);
    assert!(!glob_match_unicode(&pattern, &text));
}

#[test]
fn six_tier_specificity_output_scope_and_serial_first_matching() {
    let rules = vec![
        make_rule(
            "t1",
            MatchPattern::Glob("*".into()),
            None,
            None,
            None,
            110.0,
        ),
        make_rule(
            "t2",
            MatchPattern::Glob("fire*".into()),
            Some(MatchPattern::Glob("*tube*".into())),
            None,
            None,
            120.0,
        ),
        make_rule(
            "t3",
            MatchPattern::Glob("*".into()),
            Some(MatchPattern::Exact("*unsaved.rs".into())),
            None,
            None,
            130.0,
        ),
        make_rule(
            "t4",
            MatchPattern::Exact("firefox".into()),
            None,
            None,
            None,
            140.0,
        ),
        make_rule(
            "t4-out",
            MatchPattern::Exact("firefox".into()),
            None,
            Some("DP-1"),
            Some("SER-A"),
            145.0,
        ),
        make_rule(
            "t5",
            MatchPattern::Exact("firefox".into()),
            Some(MatchPattern::Glob("*YouTube*".into())),
            None,
            None,
            150.0,
        ),
        make_rule(
            "t6-first",
            MatchPattern::Exact("firefox".into()),
            Some(MatchPattern::Exact("YouTube".into())),
            None,
            None,
            160.0,
        ),
        make_rule(
            "t6-last",
            MatchPattern::Exact("firefox".into()),
            Some(MatchPattern::Exact("youtube".into())),
            None,
            None,
            170.0,
        ),
    ];

    let dp1 = WindowMatchInput {
        app_id: "Firefox",
        title: "YouTube",
        output_name: "DP-1",
        output_serial: "SER-A",
    };
    let (_, winner, rank) = find_winning_rule(&rules, dp1).expect("should match t6-last");
    assert_eq!(winner.id, "t6-last");
    assert_eq!(rank.tier, 6);

    // Serial-first rule must NOT match a conflicting display serial even on same connector name.
    let swapped = WindowMatchInput {
        app_id: "firefox",
        title: "Docs",
        output_name: "DP-1",
        output_serial: "SER-B",
    };
    let (_, winner, _) = find_winning_rule(&rules, swapped).expect("should fall back to t4");
    assert_eq!(winner.id, "t4");

    // Literal `*` in Exact title matches `*unsaved.rs` without degrading to glob.
    let exact_star = WindowMatchInput {
        app_id: "",
        title: "*unsaved.rs",
        output_name: "DP-1",
        output_serial: "SER-A",
    };
    let (_, winner, rank) = find_winning_rule(&rules, exact_star).expect("should match t3");
    assert_eq!(winner.id, "t3");
    assert_eq!(rank.tier, 3);

    let not_star = WindowMatchInput {
        app_id: "",
        title: "main_unsaved.rs",
        output_name: "DP-1",
        output_serial: "SER-A",
    };
    let (_, winner, _) = find_winning_rule(&rules, not_star).expect("should fall back to t1");
    assert_eq!(winner.id, "t1");
}

#[test]
fn resolver_honors_tier3_clear_fields_tombstones_and_post_invariants() {
    let defaults = HdrDefaultsConfig::default();
    let out_cfg = OutputHdrConfig {
        name: "DP-1".into(),
        peak_luminance_nits: ClearableF32::Value(1000.0),
        max_frame_avg_luminance_nits: ClearableF32::Value(800.0),
        min_luminance_nits: ClearableF32::Value(5.0),
        output_max_nits_clamp: ClearableF32::Value(500.0),
        global_hdr_luminance_scale: 0.8,
        link_desktop_to_sdr_default: false,
        desktop_sdr_white_nits: 180.0,
        sdr_defaults: SdrToHdrPatch {
            sdr_white_nits: Some(220.0),
            contrast: Some(1.10),
            ..SdrToHdrPatch::default()
        },
        ..OutputHdrConfig::default()
    };
    let cal =
        effective_output_calibration(&defaults, Some(&out_cfg), OutputEdidCalibration::default());
    assert_eq!(cal.effective_peak_nits, 500.0);
    // MaxFALL clamped <= effective_peak_nits.
    assert!(cal.max_frame_avg_luminance_nits <= cal.effective_peak_nits);
    assert!(cal.min_luminance_nits <= cal.effective_peak_nits - 1.0);

    let rules = vec![WindowHdrRule {
        id: "r1".into(),
        label: "Game".into(),
        enabled: true,
        matcher: WindowHdrMatcher {
            app_id: MatchPattern::Exact("game".into()),
            title: None,
            output_name: None,
            output_serial: None,
        },
        sdr: SdrToHdrPatch {
            sdr_white_nits: Some(300.0),
            contrast: Some(1.4),
            itm_peak_nits: Some(250.0),
            ..SdrToHdrPatch::default()
        },
        hdr: HdrContentPatch {
            target_peak_nits: Some(ClearableF32::Value(100.0)),
            ..HdrContentPatch::default()
        },
        session_gen: 1,
    }];

    // Tier 3 tombstone on contrast reverts directly to Tier 1 (1.10), bypassing Tier 2 (1.4).
    let session = SessionHdrOverride {
        sdr: SdrToHdrPatch {
            clear_fields: vec![SdrPatchField::Contrast],
            sdr_white_nits: Some(350.0),
            ..SdrToHdrPatch::default()
        },
        hdr: HdrContentPatch::default(),
        session_gen: 5,
        ab_compare_bypass: true,
    };

    let resolved = resolve_window_hdr(
        &defaults,
        Some(&out_cfg),
        cal,
        &rules,
        WindowMatchInput {
            app_id: "game",
            title: "Main",
            output_name: "DP-1",
            output_serial: "",
        },
        Some(&session),
    );
    assert_eq!(resolved.source, HdrRuleSource::SessionOverride);
    assert_eq!(resolved.sdr.sdr_white_nits, 350.0);
    assert_eq!(resolved.sdr.contrast, 1.10);
    // itm_peak_nits >= sdr_white_nits invariant enforced.
    assert!(resolved.sdr.itm_peak_nits >= resolved.sdr.sdr_white_nits);
    assert!(resolved.effective_peak_nits >= cal.min_luminance_nits + 10.0);
    assert!(
        resolved
            .overridden_fields
            .is_sdr_overridden(SdrPatchField::SdrWhiteNits)
    );
    assert!(
        !resolved
            .overridden_fields
            .is_sdr_overridden(SdrPatchField::Contrast)
    );
    assert!(resolved.ab_compare_bypass);
    assert_eq!(resolved.effective_session_gen, Some(5));
}

#[test]
fn color_math_pq_bt2390_night_light_and_eotf_round_trip() {
    // 203 nits maps to PQ code ~594/1023 (594.045).
    let pq_203 = linear_to_pq(203.0 / PQ_MAX_NITS);
    let code_203 = pq_203 * 1023.0;
    assert!((code_203 - 594.045).abs() < 0.2, "got {code_203}");
    let back = pq_to_linear(pq_203) * PQ_MAX_NITS;
    assert!((back - 203.0).abs() < 0.05, "got {back}");

    // Unclamped PQ exceeds 1.0 above 10,000 nits.
    assert!(linear_to_pq_unclamped(1.5) > 1.0);
    assert_eq!(linear_to_pq(0.0), 0.0);

    // BT.2390 bypasses when source <= target and stays monotone when compressing 1000 -> 203.
    assert_eq!(bt2390_eetf_nits(150.0, 203.0, 203.0), 150.0);
    let mut prev = 0.0_f32;
    for step in 0..=100 {
        let l = step as f32 * 10.0;
        let mapped = bt2390_eetf_nits(l, 1000.0, 203.0);
        assert!(
            mapped >= prev - 1e-4,
            "non-monotone at {l}: {mapped} < {prev}"
        );
        assert!(mapped <= 203.5);
        prev = mapped;
    }

    // Extreme compression ratio (maxLum < 1/3, e.g. 10000 -> 10 nits) stays strictly monotone.
    let mut prev_low = 0.0_f32;
    for step in 0..=100 {
        let l = step as f32 * 100.0;
        let mapped = bt2390_eetf_nits(l, 10_000.0, 10.0);
        assert!(
            mapped >= prev_low - 1e-4,
            "overshoot at {l}: {mapped} < {prev_low}"
        );
        prev_low = mapped;
    }

    // White-normalized Night Light BT.2020 matrix keeps max row sum <= 1.0 and 6500K identity.
    assert_eq!(night_light_bt2020_matrix(6500), identity_mat3());
    let warm = night_light_bt2020_matrix(2700);
    for row in warm {
        let sum = row[0] + row[1] + row[2];
        assert!(sum <= 1.0001, "row sum exceeded 1.0: {sum}");
    }

    // Rec.709 <-> BT.2020 round-trip preserves D65 white and primary colors.
    let r709_to_2020 = rec709_to_bt2020_matrix();
    let r2020_to_709 = bt2020_to_rec709_matrix();
    let white = mul_mat3_vec3(r709_to_2020, [1.0, 1.0, 1.0]);
    assert!((white[0] - 1.0).abs() < 1e-3);
    assert!((white[1] - 1.0).abs() < 1e-3);
    assert!((white[2] - 1.0).abs() < 1e-3);
    let back_rgb = mul_mat3_vec3(r2020_to_709, mul_mat3_vec3(r709_to_2020, [0.4, 0.7, 0.2]));
    assert!((back_rgb[0] - 0.4).abs() < 1e-3);
    assert!((back_rgb[1] - 0.7).abs() < 1e-3);
    assert!((back_rgb[2] - 0.2).abs() < 1e-3);

    // Near-black round-trip across Gamma22 and SrgbPiecewise.
    for mode in [
        SdrEotfMode::SrgbPiecewise,
        SdrEotfMode::Gamma22,
        SdrEotfMode::Gamma24,
        SdrEotfMode::Custom { gamma: 2.3 },
    ] {
        for byte in [0_u8, 10, 20, 30, 128, 255] {
            let v = f32::from(byte) / 255.0;
            let rt = encode_sdr_oetf_scalar(decode_sdr_eotf_scalar(v, mode), mode);
            assert!((rt - v).abs() < 1e-4, "mode={mode:?} byte={byte} rt={rt}");
        }
    }
}

#[test]
fn reducer_hdr_actions_emit_effects_and_block_when_locked() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce(&mut state, Action::WindowAdded { id: WindowId(42) });

    let effects = reduce(&mut state, Action::ToggleHdrPopover);
    assert!(effects.contains(&Effect::ToggleHdrPopover {
        target_window: Some(WindowId(42)),
        output: OutputId::DEFAULT,
    }));

    let toggle_out = reduce(&mut state, Action::ToggleFocusedOutputHdr);
    assert!(toggle_out.contains(&Effect::ToggleOutputHdr {
        output: OutputId::DEFAULT,
    }));

    // Strict no-ops when locked.
    let _ = reduce(&mut state, Action::LockSession);
    assert!(state.is_locked());
    assert!(reduce(&mut state, Action::ToggleHdrPopover).is_empty());
    assert!(reduce(&mut state, Action::ToggleFocusedOutputHdr).is_empty());
}

#[test]
fn custom_eotf_mirrors_negative_values_and_guards_nan_gamma() {
    let mode = SdrEotfMode::Custom { gamma: 2.2 };
    let linear = decode_sdr_eotf_scalar(-0.5, mode);
    assert!(linear < 0.0, "expected negative linear value, got {linear}");
    let round_trip = encode_sdr_oetf_scalar(linear, mode);
    assert!((round_trip - (-0.5)).abs() < 1e-5, "got {round_trip}");

    let nan_mode = SdrEotfMode::Custom { gamma: f32::NAN };
    let safe_linear = decode_sdr_eotf_scalar(0.5, nan_mode);
    assert!(safe_linear.is_finite());
    assert!(encode_sdr_oetf_scalar(safe_linear, nan_mode).is_finite());
}

#[test]
fn overlay_session_override_reverts_tombstone_to_tier1_and_ors_ab_bypass() {
    let defaults = HdrDefaultsConfig::default();
    let cal = effective_output_calibration(&defaults, None, OutputEdidCalibration::default());
    let (tier1_sdr, tier1_hdr) = resolve_output_defaults(&defaults, None);

    let ancestor = ResolvedWindowHdr {
        sdr: SdrToHdrConfig {
            sdr_white_nits: 280.0,
            contrast: 1.35,
            ..tier1_sdr
        },
        hdr: tier1_hdr,
        source: HdrRuleSource::SessionOverride,
        overridden_fields: OverriddenFieldMask {
            sdr_bits: SdrPatchField::SdrWhiteNits.bit() | SdrPatchField::Contrast.bit(),
            session_sdr_bits: SdrPatchField::SdrWhiteNits.bit() | SdrPatchField::Contrast.bit(),
            ..OverriddenFieldMask::default()
        },
        ab_compare_bypass: false,
        effective_peak_nits: cal.effective_peak_nits,
        effective_session_gen: Some(2),
        ..ResolvedWindowHdr::default()
    };

    let child_session = SessionHdrOverride {
        sdr: SdrToHdrPatch {
            clear_fields: vec![SdrPatchField::Contrast],
            ..SdrToHdrPatch::default()
        },
        hdr: HdrContentPatch::default(),
        session_gen: 7,
        ab_compare_bypass: true,
    };

    let resolved_child = overlay_session_override(
        ancestor.clone(),
        &tier1_sdr,
        &tier1_hdr,
        cal,
        &child_session,
    );
    assert_eq!(resolved_child.sdr.sdr_white_nits, 280.0);
    assert_eq!(resolved_child.sdr.contrast, tier1_sdr.contrast);
    assert!(
        !resolved_child
            .overridden_fields
            .is_sdr_overridden(SdrPatchField::Contrast)
    );
    assert!(
        resolved_child
            .overridden_fields
            .is_sdr_overridden(SdrPatchField::SdrWhiteNits)
    );
    assert!(resolved_child.ab_compare_bypass);
    assert_eq!(resolved_child.effective_session_gen, Some(7));

    // Parent bypass remains active when child session does not set bypass.
    let mut bypassed_parent = ancestor;
    bypassed_parent.ab_compare_bypass = true;
    let non_bypass_child = SessionHdrOverride {
        ab_compare_bypass: false,
        ..SessionHdrOverride::default()
    };
    let merged = overlay_session_override(
        bypassed_parent,
        &tier1_sdr,
        &tier1_hdr,
        cal,
        &non_bypass_child,
    );
    assert!(merged.ab_compare_bypass);
}

#[test]
fn effective_output_calibration_guards_nan_default_sdr_white() {
    let mut defaults = HdrDefaultsConfig::default();
    defaults.sdr.sdr_white_nits = f32::NAN;
    let cal = effective_output_calibration(&defaults, None, OutputEdidCalibration::default());
    assert!(cal.desktop_sdr_white_nits.is_finite());
    assert_eq!(cal.desktop_sdr_white_nits, DEFAULT_SDR_WHITE_NITS);
}

fn assert_close(got: f32, want: f32, eps: f32) {
    assert!((got - want).abs() < eps, "got={got} want={want} eps={eps}");
}

fn assert_unit_finite(rgb: [f32; 3]) {
    assert!(rgb.iter().all(|c| c.is_finite() && (0.0..=1.0).contains(c)));
}

fn bt1886_itu_reference_norm(v: f32, lb: f32, lw: f32) -> f32 {
    let g = 2.4_f64;
    let lw_g = f64::from(lw).powf(1.0 / g);
    let lb_g = f64::from(lb).powf(1.0 / g);
    let a = (lw_g - lb_g).powf(g);
    let b = lb_g / (lw_g - lb_g);
    ((a * (f64::from(v) + b).max(0.0).powf(g)) / f64::from(lw)) as f32
}

#[test]
fn bt1886_eotf_matches_itu_reference_and_fallbacks() {
    for (lb, lw) in [(0.05_f32, 100.0_f32), (0.5, 200.0), (0.005, 100.0)] {
        for step in 0..=10 {
            let v = step as f32 * 0.1;
            assert_close(
                color::decode_bt1886_scalar(v, lb, lw),
                bt1886_itu_reference_norm(v, lb, lw),
                1e-4,
            );
        }
        assert_close(color::decode_bt1886_scalar(0.0, lb, lw) * lw, lb, 1e-4);
        assert_close(color::decode_bt1886_scalar(1.0, lb, lw), 1.0, 1e-5);
    }
    for (lb, lw) in [
        (0.0, 100.0),
        (-1.0, 100.0),
        (100.0, 100.0),
        (f32::NAN, 100.0),
        (0.1, f32::INFINITY),
    ] {
        assert_close(color::bt1886_k(lb, lw), 0.0, 1e-7);
    }
    let g24 = decode_sdr_eotf_scalar(0.5, SdrEotfMode::Gamma24);
    assert_close(color::decode_bt1886_scalar(0.5, 0.0, 100.0), g24, 1e-6);
    assert_close(color::decode_bt1886_scalar(-0.5, 0.01, 100.0), 0.0, 1e-7);
    assert_close(color::decode_bt1886_scalar(f32::NAN, 0.1, 100.0), 0.0, 1e-7);
}

#[test]
fn bt2390_black_floor_continuity_bypass_and_monotonicity() {
    let cases = [
        ((120.0, 0.0, 200.0, 0.0, 400.0), 120.0),
        ((0.0, 0.0, 1000.0, 0.0, 400.0), 0.0),
        ((0.0, 0.0, 1000.0, 0.5, 400.0), 0.5),
        ((0.0, 0.5, 1000.0, 0.1, 400.0), 0.5),
        ((f32::NAN, 0.0, 1000.0, 0.1, 400.0), 0.0),
    ];
    for ((l, s_min, s_max, t_min, t_max), want) in cases {
        let got = color::bt2390_eetf_nits_with_black(l, s_min, s_max, t_min, t_max);
        assert_close(got, want, 1e-6);
    }
    let delegated = color::bt2390_eetf_nits_with_black(350.0, 0.0, 1000.0, 0.0, 400.0);
    assert_close(bt2390_eetf_nits(350.0, 1000.0, 400.0), delegated, 1e-6);
    let just_above = color::bt2390_eetf_nits_with_black(2e-6, 0.0, 1000.0, 0.5, 400.0);
    assert_close(just_above, 0.5, 0.02);

    let sweeps = [
        (0.0_f32, 1000.0_f32, 0.1_f32, 400.0_f32),
        (0.0, 1000.0, 10.0, 400.0),
        (0.0, 400.0, 0.5, 1000.0),
        (0.2, 1000.0, 2.0, 600.0),
    ];
    for (src_min, src_max, tgt_min, tgt_max) in sweeps {
        let mut prev = -1.0_f32;
        for step in 0..=100 {
            let y = color::bt2390_eetf_nits_with_black(
                step as f32 * (src_max / 100.0),
                src_min,
                src_max,
                tgt_min,
                tgt_max,
            );
            assert!(y.is_finite() && y >= prev - 1e-4);
            prev = y;
        }
    }
}

#[test]
fn hlg_pre_oetf_inv_black_lift_anchors_lb_and_peak() {
    let displays = [
        color::HlgDisplayRange {
            min_lum_nits: 0.005,
            peak_nits: 1000.0,
        },
        color::HlgDisplayRange {
            min_lum_nits: 0.1,
            peak_nits: 400.0,
        },
        color::HlgDisplayRange {
            min_lum_nits: 1.0,
            peak_nits: 1000.0,
        },
        color::HlgDisplayRange {
            min_lum_nits: 0.5,
            peak_nits: 2000.0,
        },
    ];
    for display in displays {
        let black = color::hlg_ootf_nits_rgb([0.0; 3], display);
        let white = color::hlg_ootf_nits_rgb([1.0; 3], display);
        assert_close(black[0], display.min_lum_nits, 1e-3);
        assert_close(white[0], display.peak_nits, 1e-2);
    }
    let zero_black = color::HlgDisplayRange {
        min_lum_nits: 0.0,
        peak_nits: 1000.0,
    };
    assert_close(color::hlg_black_lift_beta(zero_black), 0.0, 1e-7);
    let out = color::hlg_ootf_nits_rgb([0.0; 3], zero_black);
    assert_close(out[0], 0.0, 1e-7);
    assert_close(color::hlg_apply_black_lift_signal(0.25, 0.0), 0.25, 1e-7);
}

#[test]
fn oklab_gamut_compression_preserves_in_gamut_and_hue() {
    let r709_to_2020 = rec709_to_bt2020_matrix();
    let r2020_to_709 = bt2020_to_rec709_matrix();
    let hue_of = |rgb: [f32; 3]| {
        let lab = color::bt2020_to_oklab(rgb);
        lab.b.atan2(lab.a).to_degrees().rem_euclid(360.0)
    };
    let in_gamut = color::GamutCompressionTarget {
        bt2020_to_dst: r2020_to_709,
        intent: color::GamutMappingIntent::Perceptual,
        unclipped_hdr_passthrough: false,
    };
    for sample in [[0.2_f32, 0.5, 0.8], [0.9, 0.1, 0.4], [0.0; 3], [1.0; 3]] {
        let out = color::compress_bt2020_to_gamut(mul_mat3_vec3(r709_to_2020, sample), in_gamut);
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
    for intent in [
        color::GamutMappingIntent::Perceptual,
        color::GamutMappingIntent::Relative,
    ] {
        let target = color::GamutCompressionTarget {
            bt2020_to_dst: r2020_to_709,
            intent,
            unclipped_hdr_passthrough: false,
        };
        for rgb in primaries {
            let dst = color::compress_bt2020_to_gamut(rgb, target);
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
    let bt2020_target = color::GamutCompressionTarget {
        bt2020_to_dst: identity_mat3(),
        intent: color::GamutMappingIntent::Relative,
        unclipped_hdr_passthrough: false,
    };
    assert_unit_finite(color::compress_bt2020_to_gamut(
        [0.7, -0.4, 0.2],
        bt2020_target,
    ));
    let low = color::compress_bt2020_to_gamut([-0.2; 3], bt2020_target);
    assert_close(low[0], 0.0, 1e-6);
    let high = color::compress_bt2020_to_gamut([1.4; 3], bt2020_target);
    assert_close(high[0], 1.0, 1e-6);

    let hdr_target = color::GamutCompressionTarget {
        bt2020_to_dst: bt2020_to_rec709_matrix(),
        intent: color::GamutMappingIntent::Relative,
        unclipped_hdr_passthrough: true,
    };
    let bright = color::compress_bt2020_to_gamut([3.0, 0.0, 0.0], hdr_target);
    assert!(bright[0] > 2.0 && bright[0] > bright[1] * 4.0);

    let bt2020_to_p3 =
        invert_mat3(display_p3_to_bt2020_matrix()).expect("Display-P3 matrix invertible");
    let p3_target = color::GamutCompressionTarget {
        bt2020_to_dst: bt2020_to_p3,
        intent: color::GamutMappingIntent::Perceptual,
        unclipped_hdr_passthrough: false,
    };
    assert_unit_finite(color::compress_bt2020_to_gamut([0.0, 1.0, 0.0], p3_target));
}
