// SPDX-License-Identifier: MIT

use crate::*;
use tempfile::TempDir;

#[test]
fn parametric_roundness_and_concentric_math_clamp_cleanly() {
    let mut tokens = SemanticTokens::dark_default();
    assert_eq!(tokens.scaled_radius(6.0), 6.0);
    assert_eq!(tokens.concentric_inner_radius(8.0, 3.0), 5.0);
    assert_eq!(tokens.concentric_inner_radius(4.0, 8.0), 0.0);

    tokens.roundness = 0.0;
    assert_eq!(tokens.scaled_radius(8.0), 0.0);

    tokens.roundness = 2.0;
    assert_eq!(tokens.scaled_radius(6.0), 12.0);
    assert_eq!(tokens.concentric_inner_radius(6.0, 4.0), 8.0);

    tokens.roundness = 5.0;
    assert_eq!(tokens.scaled_radius(6.0), 12.0);

    tokens.roundness = -2.0;
    assert_eq!(tokens.scaled_radius(6.0), 0.0);
}

#[test]
fn motion_workspace_slide_gap_defaults_backwards_compat_and_clamps() {
    // Default value matches DEFAULT_WORKSPACE_SLIDE_GAP (24.0).
    let default_motion = MotionTokens::dark_default();
    assert_eq!(
        default_motion.workspace_slide_gap,
        DEFAULT_WORKSPACE_SLIDE_GAP
    );
    assert_eq!(DEFAULT_WORKSPACE_SLIDE_GAP, 24.0);
    assert_eq!(MAX_WORKSPACE_SLIDE_GAP, 256.0);

    // Existing MotionTokens TOML omitting workspace_slide_gap deserializes cleanly with default.
    let legacy_motion: MotionTokens = toml::from_str(
        r#"
spring_stiffness = 380.0
spring_damping = 30.0
animations_enabled = true
"#,
    )
    .expect("legacy MotionTokens TOML without workspace_slide_gap must parse");
    assert_eq!(
        legacy_motion.workspace_slide_gap,
        DEFAULT_WORKSPACE_SLIDE_GAP
    );

    // Existing sparse ThemeOverride TOML omitting workspace_slide_gap preserves default.
    let legacy_ov = ThemeOverride::from_toml_str(
        r#"
[motion]
animations_enabled = false
"#,
    )
    .expect("legacy ThemeOverride TOML must parse");
    let mut tokens = SemanticTokens::dark_default();
    legacy_ov.apply_to(&mut tokens);
    assert!(!tokens.motion.animations_enabled);
    assert_eq!(
        tokens.motion.workspace_slide_gap,
        DEFAULT_WORKSPACE_SLIDE_GAP
    );

    check_slide_gap_normalization();

    check_slide_gap_overrides();
}

#[test]
fn space_window_gaps_defaults_backwards_compat_clamping_and_persistence() {
    let defaults = SpaceTokens::dark_default();
    assert_eq!(defaults.inner_gap, DEFAULT_WINDOW_INNER_GAP);
    assert_eq!(defaults.outer_gap, DEFAULT_WINDOW_OUTER_GAP);
    assert_default_gap_pixels(&defaults);
    assert_eq!(MAX_WINDOW_GAP, 64.0);

    // Legacy SpaceTokens TOML omitting inner_gap/outer_gap deserializes cleanly with defaults.
    let legacy_space: SpaceTokens = toml::from_str("xs = 4.0\nbar_height = 32.0\n")
        .expect("legacy SpaceTokens TOML without gaps must parse");
    assert_eq!(legacy_space.inner_gap, DEFAULT_WINDOW_INNER_GAP);
    assert_eq!(legacy_space.outer_gap, DEFAULT_WINDOW_OUTER_GAP);
    assert_eq!(legacy_space.bar_height, 32.0);

    // Legacy sparse ThemeOverride omitting inner_gap/outer_gap preserves defaults.
    let legacy_ov = ThemeOverride::from_toml_str("[space]\nbar_height = 34.0\n")
        .expect("legacy ThemeOverride TOML must parse");
    let mut tokens = SemanticTokens::dark_default();
    legacy_ov.apply_to(&mut tokens);
    assert_eq!(tokens.space.bar_height, 34.0);
    assert_eq!(tokens.space.inner_gap_px(), 10);
    assert_eq!(tokens.space.outer_gap_px(), 12);

    // Both integer and floating-point TOML values parse cleanly.
    let int_ov = ThemeOverride::from_toml_str("[space]\ninner_gap = 0\nouter_gap = 20\n")
        .expect("integer TOML gaps must parse");
    int_ov.apply_to(&mut tokens);
    assert_eq!(tokens.space.inner_gap_px(), 0);
    assert_eq!(tokens.space.outer_gap_px(), 20);

    let float_ov = ThemeOverride::from_toml_str("[space]\ninner_gap = 6.0\nouter_gap = 16.0\n")
        .expect("float TOML gaps must parse");
    float_ov.apply_to(&mut tokens);
    assert_eq!(tokens.space.inner_gap_px(), 6);
    assert_eq!(tokens.space.outer_gap_px(), 16);

    check_window_gap_normalization();

    check_gap_persistence_and_reset();
}

fn check_slide_gap_normalization() {
    // Direct MotionTokens::normalized clamping for boundary and invalid values.
    let cases = [
        (-5.0_f32, 0.0_f32),
        (0.0, 0.0),
        (48.0, 48.0),
        (MAX_WORKSPACE_SLIDE_GAP, MAX_WORKSPACE_SLIDE_GAP),
        (500.0, MAX_WORKSPACE_SLIDE_GAP),
        (f32::NAN, DEFAULT_WORKSPACE_SLIDE_GAP),
        (f32::INFINITY, DEFAULT_WORKSPACE_SLIDE_GAP),
        (f32::NEG_INFINITY, DEFAULT_WORKSPACE_SLIDE_GAP),
    ];
    for (input, expected) in cases {
        let mut motion = MotionTokens::dark_default();
        motion.workspace_slide_gap = input;
        let normalized = motion.normalized();
        assert_eq!(
            normalized.workspace_slide_gap, expected,
            "for workspace_slide_gap={input}, expected {expected}"
        );
    }
}

fn check_slide_gap_overrides() {
    // Sparse ThemeOverride applies and clamps workspace_slide_gap cleanly.
    let custom_ov = ThemeOverride::from_toml_str("[motion]\nworkspace_slide_gap = 64.0\n")
        .expect("custom gap override");
    let mut custom_tokens = SemanticTokens::dark_default();
    custom_ov.apply_to(&mut custom_tokens);
    assert_eq!(custom_tokens.motion.workspace_slide_gap, 64.0);

    let clamped_ov = ThemeOverride::from_toml_str("[motion]\nworkspace_slide_gap = 500.0\n")
        .expect("clamped gap override");
    clamped_ov.apply_to(&mut custom_tokens);
    assert_eq!(
        custom_tokens.motion.workspace_slide_gap,
        MAX_WORKSPACE_SLIDE_GAP
    );

    let neg_ov = ThemeOverride::from_toml_str("[motion]\nworkspace_slide_gap = -5.0\n")
        .expect("negative gap override");
    neg_ov.apply_to(&mut custom_tokens);
    assert_eq!(custom_tokens.motion.workspace_slide_gap, 0.0);
}

fn assert_default_gap_pixels(defaults: &SpaceTokens) {
    assert_eq!(defaults.inner_gap_px(), 10);
    assert_eq!(defaults.outer_gap_px(), 12);
}

fn check_window_gap_normalization() {
    // Clamping, rounding, and non-finite fallback.
    let cases = [
        (-5.0_f32, 0.0_f32, 0_i32),
        (0.0, 0.0, 0),
        (14.6, 15.0, 15),
        (MAX_WINDOW_GAP, MAX_WINDOW_GAP, 64),
        (120.0, MAX_WINDOW_GAP, 64),
        (f32::NAN, DEFAULT_WINDOW_INNER_GAP, 10),
        (f32::INFINITY, DEFAULT_WINDOW_INNER_GAP, 10),
        (f32::NEG_INFINITY, DEFAULT_WINDOW_INNER_GAP, 10),
    ];
    for (input, expected_f32, expected_px) in cases {
        let mut space = SpaceTokens::dark_default();
        space.inner_gap = input;
        let norm = space.normalized();
        assert_eq!(norm.inner_gap, expected_f32);
        assert_eq!(space.inner_gap_px(), expected_px);
    }
}

fn check_gap_persistence_and_reset() {
    // Atomic persistence round-trip and reset back to defaults.
    let dir = TempDir::new().expect("tempdir");
    let user_path = dir.path().join("theme.toml");
    let store = ThemeStore::load_from_paths(None, Some(user_path.clone()));
    store
        .persist_user_override(&ThemeOverride {
            space: Some(SpaceOverride {
                inner_gap: Some(0.0),
                outer_gap: Some(18.0),
                ..SpaceOverride::default()
            }),
            ..ThemeOverride::default()
        })
        .expect("persist space gaps");

    let reloaded = ThemeStore::load_from_paths(None, Some(user_path));
    let snap = reloaded.snapshot();
    assert_eq!(snap.tokens.space.inner_gap_px(), 0);
    assert_eq!(snap.tokens.space.outer_gap_px(), 18);

    reloaded.reset_user_overrides().expect("reset overrides");
    let reset_snap = reloaded.reload();
    assert_eq!(reset_snap.tokens.space.inner_gap_px(), 10);
    assert_eq!(reset_snap.tokens.space.outer_gap_px(), 12);
}
