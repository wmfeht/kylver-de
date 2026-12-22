// SPDX-License-Identifier: MIT

//! Unit tests for `kylver-tokens::hdr` schema, serde, patches, presets, and sanitization.

use super::*;

#[test]
fn clearable_f32_toml_variants_round_trip() {
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Holder {
        auto_val: ClearableF32,
        int_val: ClearableF32,
        float_val: ClearableF32,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "deserialize_present_clearable_f32"
        )]
        present_auto: Option<ClearableF32>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "deserialize_present_clearable_f32"
        )]
        absent: Option<ClearableF32>,
    }

    let raw = r#"
        auto_val = "auto"
        int_val = 1000
        float_val = 650.5
        present_auto = "auto"
    "#;
    let parsed: Holder = toml::from_str(raw).expect("TOML should parse");
    assert_eq!(parsed.auto_val, ClearableF32::Auto);
    assert_eq!(parsed.int_val, ClearableF32::Value(1000.0));
    assert_eq!(parsed.float_val, ClearableF32::Value(650.5));
    assert_eq!(parsed.present_auto, Some(ClearableF32::Auto));
    assert_eq!(parsed.absent, None);

    let serialized = toml::to_string(&parsed).expect("TOML should serialize");
    assert!(serialized.contains("auto_val = \"auto\""));
    assert!(!serialized.contains("absent"));
}

#[test]
fn clearable_f32_toml_nan_and_inf_pass_through_to_sanitizer() {
    let raw = r#"
        [capture]
        sdr_tonemap_white_nits = nan

        [[outputs]]
        name = "DP-1"
        peak_luminance_nits = inf
        global_hdr_luminance_scale = -inf
        desktop_sdr_white_nits = 900.0
    "#;
    let mut cfg: HdrConfigFile = toml::from_str(raw).expect("TOML nan/inf should pass through");
    assert!(matches!(
        cfg.capture.sdr_tonemap_white_nits,
        ClearableF32::Value(v) if v.is_nan()
    ));
    assert!(matches!(
        cfg.outputs[0].peak_luminance_nits,
        ClearableF32::Value(v) if v.is_infinite() && v.is_sign_positive()
    ));

    let warnings = sanitize_config_file(&mut cfg);
    assert!(!warnings.is_empty());
    assert_eq!(cfg.capture.sdr_tonemap_white_nits, ClearableF32::Auto);
    assert_eq!(cfg.outputs[0].peak_luminance_nits, ClearableF32::Auto);
    assert_eq!(cfg.outputs[0].global_hdr_luminance_scale, 1.0);
    assert_eq!(
        cfg.outputs[0].desktop_sdr_white_nits,
        MAX_DESKTOP_SDR_WHITE_NITS
    );
}

#[test]
fn global_hdr_luminance_scale_clamped_strictly_to_quarter_through_one() {
    let mut out = OutputHdrConfig {
        name: "DP-1".to_owned(),
        global_hdr_luminance_scale: 0.05,
        ..OutputHdrConfig::default()
    };
    let mut warnings = Vec::new();
    sanitize_output_config(&mut out, "outputs[DP-1]", &mut warnings);
    assert_eq!(out.global_hdr_luminance_scale, 0.25);

    out.global_hdr_luminance_scale = 1.5;
    sanitize_output_config(&mut out, "outputs[DP-1]", &mut warnings);
    assert_eq!(out.global_hdr_luminance_scale, 1.0);
    assert_eq!(warnings.len(), 2);

    let bad_patch = OutputHdrPatch {
        global_hdr_luminance_scale: Some(1.2),
        ..OutputHdrPatch::default()
    };
    assert!(validate_output_patch(&bad_patch).is_err());

    let nan_patch = OutputHdrPatch {
        global_hdr_luminance_scale: Some(f32::NAN),
        ..OutputHdrPatch::default()
    };
    assert!(validate_output_patch(&nan_patch).is_err());
}

#[test]
fn patch_clear_fields_tombstones_and_strip_on_save() {
    let mut session = SdrToHdrPatch::default();
    let clear = SdrToHdrPatch {
        clear_fields: vec![SdrPatchField::SdrWhiteNits, SdrPatchField::Contrast],
        ..SdrToHdrPatch::default()
    };
    session.merge_preserving_clears(&clear);
    assert_eq!(
        session.clear_fields,
        vec![SdrPatchField::SdrWhiteNits, SdrPatchField::Contrast]
    );

    // Re-setting sdr_white_nits clears its tombstone while keeping contrast tombstoned.
    let reset_white = SdrToHdrPatch {
        sdr_white_nits: Some(260.0),
        ..SdrToHdrPatch::default()
    };
    session.merge_preserving_clears(&reset_white);
    assert_eq!(session.sdr_white_nits, Some(260.0));
    assert_eq!(session.clear_fields, vec![SdrPatchField::Contrast]);

    // Saving merges onto persisted rule and strips all tombstones.
    let mut saved = SdrToHdrPatch {
        sdr_white_nits: Some(180.0),
        contrast: Some(1.25),
        saturation: Some(1.1),
        clear_fields: Vec::new(),
        ..SdrToHdrPatch::default()
    };
    saved.merge_stripping_clears(&session);
    assert_eq!(saved.sdr_white_nits, Some(260.0));
    assert_eq!(saved.contrast, None);
    assert_eq!(saved.saturation, Some(1.1));
    assert!(saved.clear_fields.is_empty());
}

#[test]
fn output_hdr_patch_clear_fields_resets_concrete_fields() {
    let mut output = OutputHdrConfig {
        name: "DP-1".to_owned(),
        peak_luminance_nits: ClearableF32::Value(1400.0),
        global_hdr_luminance_scale: 0.6,
        force_hdr_capable: true,
        sdr_defaults: SdrToHdrPatch {
            sdr_white_nits: Some(250.0),
            contrast: Some(1.2),
            ..SdrToHdrPatch::default()
        },
        ..OutputHdrConfig::default()
    };

    let patch = OutputHdrPatch {
        clear_fields: vec![
            OutputPatchField::PeakLuminanceNits,
            OutputPatchField::GlobalHdrLuminanceScale,
            OutputPatchField::ForceHdrCapable,
        ],
        sdr_defaults: Some(SdrToHdrPatch {
            clear_fields: vec![SdrPatchField::Contrast],
            ..SdrToHdrPatch::default()
        }),
        ..OutputHdrPatch::default()
    };
    patch.apply_to(&mut output);
    assert_eq!(output.peak_luminance_nits, ClearableF32::Auto);
    assert_eq!(output.global_hdr_luminance_scale, 1.0);
    assert!(!output.force_hdr_capable);
    assert_eq!(output.sdr_defaults.sdr_white_nits, Some(250.0));
    assert_eq!(output.sdr_defaults.contrast, None);
    assert!(output.sdr_defaults.clear_fields.is_empty());
}

#[test]
fn hdr_toml_design_doc_example_parses_cleanly() {
    let raw = r#"
[capture]
screenshot_mode = "both"
recording_color_mode = "sdr"
sdr_tonemap_white_nits = "auto"
bypass_sdr_to_hdr_on_window_capture = true

[defaults.sdr]
sdr_white_nits = 203.0
eotf = { kind = "gamma22" }
black_level_offset = 0.0
contrast = 1.0
saturation = 1.0
gamut_mapping = "accurate-rec709"
gamut_expansion = 0.5
inverse_tone_map = "off"
itm_peak_nits = 400.0
itm_knee = 0.75
itm_strength = 0.6

[defaults.hdr]
exposure_ev = 0.0
target_peak_nits = "auto"
tone_map = "bt2390-eetf"
rolloff_knee = 0.75
midtone_gamma = 1.0
black_level_offset = 0.0
saturation = 1.0
source_max_nits_override = "auto"
color_override = "auto"

[[outputs]]
name = "DP-1"
serial = "CN0X92K4"
peak_luminance_nits = 1000.0
max_frame_avg_luminance_nits = 260.0
min_luminance_nits = 0.0001
hdr_metadata_mode = "auto-edid"
output_bpc = "auto"
global_hdr_luminance_scale = 1.0
output_max_nits_clamp = "auto"
desktop_sdr_white_nits = 203.0
link_desktop_to_sdr_default = true
force_hdr_capable = false

[[window_rules]]
id = "win:firefox-youtube"
label = "Firefox — YouTube SDR Highlight Boost"
enabled = true
[window_rules.matcher]
app_id = { mode = "exact", value = "firefox" }
title = { mode = "glob", value = "*YouTube*" }
[window_rules.sdr]
sdr_white_nits = 240.0
inverse_tone_map = "highlight-rollout"
itm_peak_nits = 480.0
itm_knee = 0.78
"#;

    let mut cfg: HdrConfigFile = toml::from_str(raw).expect("example hdr.toml should parse");
    let warnings = sanitize_config_file(&mut cfg);
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
    assert_eq!(cfg.outputs.len(), 1);
    assert_eq!(cfg.window_rules.len(), 1);
    assert_eq!(cfg.window_rules[0].matcher.specificity_tier(), 5);
    assert_eq!(cfg.window_rules[0].session_gen, 0);
}

#[test]
fn builtin_presets_cover_all_five_slugs_and_pass_validation() {
    let presets = builtin_hdr_presets();
    let slugs: Vec<&str> = presets.iter().map(|p| p.slug.as_str()).collect();
    assert_eq!(
        slugs,
        vec!["default", "reference", "vivid", "cinema", "night"]
    );
    for preset in presets {
        validate_sdr_patch(&preset.sdr).expect("preset sdr patch must be valid");
        validate_hdr_patch(&preset.hdr).expect("preset hdr patch must be valid");
    }
    assert!(hdr_preset_by_slug("CINEMA").is_some());
    assert!(hdr_preset_by_slug("unknown").is_none());
}

#[test]
fn strict_validators_reject_invalid_rules_and_non_finite_or_out_of_range_patches() {
    let valid_rule = WindowHdrRule {
        id: "app:demo".to_owned(),
        label: "Demo".to_owned(),
        enabled: true,
        matcher: WindowHdrMatcher {
            app_id: MatchPattern::Exact("demo".to_owned()),
            title: None,
            output_name: None,
            output_serial: None,
        },
        sdr: SdrToHdrPatch::default(),
        hdr: HdrContentPatch::default(),
        session_gen: 0,
    };
    assert!(validate_window_rule(&valid_rule).is_ok());

    let mut empty_id = valid_rule.clone();
    empty_id.id = "   ".to_owned();
    assert!(validate_window_rule(&empty_id).is_err());

    let mut empty_matcher = valid_rule;
    empty_matcher.matcher.app_id = MatchPattern::Glob(" ".to_owned());
    empty_matcher.matcher.title = Some(MatchPattern::Exact(String::new()));
    assert!(validate_window_rule(&empty_matcher).is_err());

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 10.0, 2000.0] {
        let sdr = SdrToHdrPatch {
            sdr_white_nits: Some(bad),
            ..SdrToHdrPatch::default()
        };
        assert!(validate_sdr_patch(&sdr).is_err(), "sdr white={bad}");
    }
    let bad_gamma = SdrToHdrPatch {
        eotf: Some(SdrEotfMode::Custom { gamma: 3.5 }),
        ..SdrToHdrPatch::default()
    };
    assert!(validate_sdr_patch(&bad_gamma).is_err());

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -3.0, 3.0] {
        let hdr = HdrContentPatch {
            exposure_ev: Some(bad),
            ..HdrContentPatch::default()
        };
        assert!(validate_hdr_patch(&hdr).is_err(), "exposure={bad}");
    }
    let bad_peak = HdrContentPatch {
        target_peak_nits: Some(ClearableF32::Value(50.0)),
        ..HdrContentPatch::default()
    };
    assert!(validate_hdr_patch(&bad_peak).is_err());

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 40.0, 800.0] {
        let cap = CaptureHdrPatch {
            sdr_tonemap_white_nits: Some(ClearableF32::Value(bad)),
            ..CaptureHdrPatch::default()
        };
        assert!(validate_capture_patch(&cap).is_err(), "capture={bad}");
    }
    assert!(
        validate_capture_patch(&CaptureHdrPatch {
            sdr_tonemap_white_nits: Some(ClearableF32::Auto),
            ..CaptureHdrPatch::default()
        })
        .is_ok()
    );
}

#[test]
fn bt1886_eotf_serde_validate_and_sanitize() {
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Wrapper {
        eotf: SdrEotfMode,
    }

    let raw = r#"eotf = { kind = "bt1886", min_lum = 0.05, max_lum = 120.0 }"#;
    let parsed: Wrapper = toml::from_str(raw).expect("bt1886 should parse");
    let valid = SdrEotfMode::Bt1886 {
        min_lum: 0.05,
        max_lum: 120.0,
    };
    assert_eq!(parsed.eotf, valid);
    assert!(
        toml::to_string(&parsed)
            .expect("ser")
            .contains(r#"kind = "bt1886""#)
    );
    assert!(
        validate_sdr_patch(&SdrToHdrPatch {
            eotf: Some(valid),
            ..Default::default()
        })
        .is_ok()
    );

    for (min_lum, max_lum) in [
        (-0.1, 100.0),
        (100.0, 100.0),
        (0.0, 1e-4),
        (f32::NAN, 100.0),
    ] {
        assert!(
            validate_sdr_patch(&SdrToHdrPatch {
                eotf: Some(SdrEotfMode::Bt1886 { min_lum, max_lum }),
                ..Default::default()
            })
            .is_err()
        );
    }

    let mut cfg = SdrToHdrConfig {
        eotf: SdrEotfMode::Bt1886 {
            min_lum: -0.5,
            max_lum: 200.0,
        },
        ..Default::default()
    };
    let mut w = Vec::new();
    sanitize_sdr_config(&mut cfg, "defaults.sdr", &mut w);
    assert_eq!(
        (cfg.eotf, w.len()),
        (
            SdrEotfMode::Bt1886 {
                min_lum: 0.0,
                max_lum: 200.0
            },
            1
        )
    );
}

#[test]
fn bt1886_invalid_luminance_falls_back_to_gamma24() {
    let cases = [
        (5.0, 5.0),
        (5.0, 5.000_05),
        (f32::NAN, 100.0),
        (0.0, f32::INFINITY),
        (100.0, 5.0),
    ];
    for (min_lum, max_lum) in cases {
        let mut bad = SdrToHdrConfig {
            eotf: SdrEotfMode::Bt1886 { min_lum, max_lum },
            ..Default::default()
        };
        let mut warnings = Vec::new();
        sanitize_sdr_config(&mut bad, "defaults.sdr", &mut warnings);
        assert_eq!(bad.eotf, SdrEotfMode::Gamma24);
        assert!(!warnings.is_empty());
    }
}

#[test]
fn bt1886_min_lum_above_display_max_clamps_to_max_display_min_nits() {
    let mut cfg = SdrToHdrConfig {
        eotf: SdrEotfMode::Bt1886 {
            min_lum: 100.0,
            max_lum: 200.0,
        },
        ..Default::default()
    };
    let mut warnings = Vec::new();
    sanitize_sdr_config(&mut cfg, "defaults.sdr", &mut warnings);
    assert_eq!(
        cfg.eotf,
        SdrEotfMode::Bt1886 {
            min_lum: MAX_DISPLAY_MIN_NITS,
            max_lum: 200.0,
        }
    );
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].field, "defaults.sdr.eotf.min_lum");

    let mut fallback = SdrToHdrConfig {
        eotf: SdrEotfMode::Bt1886 {
            min_lum: 100.0,
            max_lum: MAX_DISPLAY_MIN_NITS,
        },
        ..Default::default()
    };
    let mut fallback_warnings = Vec::new();
    sanitize_sdr_config(&mut fallback, "defaults.sdr", &mut fallback_warnings);
    assert_eq!(fallback.eotf, SdrEotfMode::Gamma24);
    assert_eq!(fallback_warnings.len(), 2);
}

#[test]
fn output_calibration_defaults_and_sanitize() {
    let absent: OutputHdrConfig = toml::from_str(r#"name = "DP-1""#).expect("minimal output");
    assert_eq!(
        absent,
        OutputHdrConfig {
            name: "DP-1".to_owned(),
            ..Default::default()
        }
    );

    let mut cfg: HdrConfigFile = toml::from_str(
        r#"[[outputs]]
name = "DP-1"
serial = "ABC123"
calibration_enabled = true
calibration_profile = "  profiles/hdr.cube  "
calibration_sdr_profile = "   "
calibration_ccss = "OLED_QD.ccss"
calibration_tetrahedral = true
calibration_peak_nits = nan
calibration_min_nits = -0.2
calibration_avg_de2000 = 0.62
calibration_max_de2000 = 150.0
calibration_updated_at = "2026-12-22T15:00:00Z""#,
    )
    .expect("calibration TOML should parse");
    assert!(!sanitize_config_file(&mut cfg).is_empty());
    let expected = OutputHdrConfig {
        name: "DP-1".to_owned(),
        serial: "ABC123".to_owned(),
        calibration_enabled: true,
        calibration_profile: Some("profiles/hdr.cube".to_owned()),
        calibration_ccss: Some("OLED_QD.ccss".to_owned()),
        calibration_tetrahedral: true,
        calibration_min_nits: ClearableF32::Value(0.0),
        calibration_avg_de2000: ClearableF32::Value(0.62),
        calibration_max_de2000: ClearableF32::Value(MAX_CALIBRATION_DE2000),
        calibration_updated_at: Some("2026-12-22T15:00:00Z".to_owned()),
        ..Default::default()
    };
    assert_eq!(cfg.outputs[0], expected);
}

#[test]
fn output_calibration_patch_applies_and_validates() {
    let mut target = OutputHdrConfig {
        calibration_enabled: true,
        calibration_profile: Some("profiles/hdr.cube".to_owned()),
        calibration_ccss: Some("OLED.ccss".to_owned()),
        calibration_max_de2000: ClearableF32::Value(2.0),
        ..Default::default()
    };
    let patch = OutputHdrPatch {
        calibration_enabled: Some(false),
        calibration_sdr_profile: Some("profiles/sdr.cube".to_owned()),
        calibration_peak_nits: Some(ClearableF32::Value(987.4)),
        clear_fields: vec![
            OutputPatchField::CalibrationProfile,
            OutputPatchField::CalibrationCcss,
            OutputPatchField::CalibrationMaxDe2000,
        ],
        ..Default::default()
    };
    validate_output_patch(&patch).expect("valid patch");
    patch.apply_to(&mut target);
    let patched = (
        target.calibration_profile.as_deref(),
        target.calibration_sdr_profile.as_deref(),
        target.calibration_max_de2000,
    );
    assert_eq!(
        patched,
        (None, Some("profiles/sdr.cube"), ClearableF32::Auto)
    );
    assert!(
        validate_output_patch(&OutputHdrPatch {
            calibration_profile: Some("  ".to_owned()),
            ..Default::default()
        })
        .is_err()
    );
    assert!(
        validate_output_patch(&OutputHdrPatch {
            calibration_avg_de2000: Some(ClearableF32::Value(-1.0)),
            ..Default::default()
        })
        .is_err()
    );
}
