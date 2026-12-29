// SPDX-License-Identifier: MIT

use crate::*;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

#[test]
fn semantic_tokens_toml_round_trip() {
    let original = tokyo_night();
    let serialized =
        toml::to_string_pretty(&original).expect("SemanticTokens must serialize to TOML");
    let parsed: SemanticTokens =
        toml::from_str(&serialized).expect("SemanticTokens must deserialize from TOML");
    assert_eq!(parsed, original);
}

#[test]
fn sparse_toml_merge_over_preset_and_layered_paths() {
    let dir = TempDir::new().expect("temp dir");
    let system_path = dir.path().join("system.toml");
    let user_path = dir.path().join("user.toml");

    fs::write(
        &system_path,
        r##"
preset = "tokyo-night"
roundness = 120

[space]
bar_height = 34.0

[typography]
sans = "IBM Plex Sans"
"##,
    )
    .expect("write system theme");

    fs::write(
        &user_path,
        r##"
[surface]
accent = "#ff55aa"

[border]
accent = "#ff55aa"

[motion]
animations_enabled = false
"##,
    )
    .expect("write user theme");

    let snap = load_merged_from_paths(Some(&system_path), Some(&user_path));
    assert_eq!(snap.active_preset, "tokyo-night");
    assert_eq!(snap.revision, 1);

    let expected_tokyo = tokyo_night();
    // Inherited from tokyo-night system preset:
    assert_eq!(snap.tokens.surface.base, expected_tokyo.surface.base);
    assert_eq!(snap.tokens.text.strong, expected_tokyo.text.strong);
    assert_system_overrides(&snap);
    // Overridden by user layer:
    let pink = Rgba::from_hex("#ff55aa").expect("valid pink hex");
    assert_eq!(snap.tokens.surface.accent, pink);
    assert_eq!(snap.tokens.border.accent, pink);
    assert!(!snap.tokens.motion.animations_enabled);
}

#[test]
fn malformed_toml_falls_back_gracefully() {
    let dir = TempDir::new().expect("temp dir");
    let system_path = dir.path().join("system.toml");
    let user_path = dir.path().join("user.toml");

    fs::write(&system_path, "preset = \"nord\"\n").expect("write valid system theme");
    fs::write(
        &user_path,
        "this is = [not valid toml\n[surface]\nbase = \"not-a-color\"",
    )
    .expect("write malformed user theme");

    // Malformed user file falls back cleanly to valid system layer (nord).
    let snap = load_merged_from_paths(Some(&system_path), Some(&user_path));
    assert_eq!(snap.active_preset, "nord");
    assert_eq!(snap.tokens, nord());

    // Malformed system + missing user falls back cleanly to built-in default preset (`kylver`).
    fs::write(&system_path, "[[[broken").expect("write malformed system theme");
    let fallback =
        load_merged_from_paths(Some(&system_path), Some(&dir.path().join("missing.toml")));
    assert_eq!(fallback.active_preset, DEFAULT_PRESET_NAME);
    assert_eq!(fallback.tokens, SemanticTokens::default());

    // Strict parser still surfaces InvalidToml for callers that want diagnostics.
    assert!(matches!(
        ThemeOverride::from_toml_str("[surface]\nbase = \"not-hex\""),
        Err(TokenError::InvalidToml(_))
    ));
}

#[test]
fn roundness_parsing_and_clamping_handle_multipliers_and_percentages() {
    let cases = [
        ("roundness = 0.0", 0.0_f32),
        ("roundness = 0.75", 0.75),
        ("roundness = 1.0", 1.0),
        ("roundness = 2.0", 2.0),
        ("roundness = 3.5", 2.0),
        ("roundness = -0.5", 0.0),
        ("roundness = nan", 1.0),
        ("roundness = inf", 1.0),
        ("roundness = -inf", 1.0),
        ("roundness = 1e300", 2.0),
        ("roundness = -1e300", 0.0),
        ("roundness = 0", 0.0),
        ("roundness = 1", 1.0),
        ("roundness = 2", 2.0),
        ("roundness = 60", 0.6),
        ("roundness = 100", 1.0),
        ("roundness = 150", 1.5),
        ("roundness = 200", 2.0),
        ("roundness = 450", 2.0),
        ("roundness = -40", 0.0),
    ];

    for (raw, expected) in cases {
        let ov = ThemeOverride::from_toml_str(raw).expect("roundness TOML must parse");
        let mut tokens = SemanticTokens::dark_default();
        ov.apply_to(&mut tokens);
        assert!(
            (tokens.roundness - expected).abs() < 1e-6,
            "for `{raw}` expected {expected}, got {}",
            tokens.roundness
        );
    }
}

#[test]
fn theme_store_atomic_reload_bumps_revision() {
    let dir = TempDir::new().expect("temp dir");
    let user_path = dir.path().join("theme.toml");
    fs::write(
        &user_path,
        "preset = \"catppuccin-mocha\"\nroundness = 80\n",
    )
    .expect("write initial theme");

    let store = ThemeStore::load_from_paths(None, Some(user_path.clone()));
    let first = store.snapshot();
    assert_eq!(first.revision, 1);
    assert_eq!(first.active_preset, "catppuccin-mocha");
    assert!((first.tokens.roundness - 0.8).abs() < 1e-6);

    fs::write(
        &user_path,
        "preset = \"gruvbox-dark\"\nroundness = 1.5\n[surface]\naccent = \"#fabd2f\"\n",
    )
    .expect("write updated theme");

    let second = store.reload();
    assert_eq!(second.revision, 2);
    assert_eq!(second.active_preset, "gruvbox-dark");
    assert_reloaded_style(&second);

    // Existing snapshot handle remains immutable after atomic swap.
    assert_eq!(first.revision, 1);
    assert_eq!(first.active_preset, "catppuccin-mocha");

    // In-memory override also bumps revision atomically.
    let third = store.apply_override(&ThemeOverride {
        roundness: Some(0.0),
        ..ThemeOverride::default()
    });
    assert_eq!(third.revision, 3);
    assert_eq!(third.tokens.roundness, 0.0);
    assert_eq!(store.revision(), 3);

    // Replacing with a custom (non-bundled) theme name preserves the active_preset invariant.
    let mut custom = SemanticTokens::dark_default();
    custom.name = "custom-studio".to_owned();
    let fourth = store.replace(custom);
    assert_eq!(fourth.revision, 4);
    assert_eq!(fourth.tokens.name, "custom-studio");
    assert_eq!(fourth.active_preset, DEFAULT_PRESET_NAME);

    // Replacing with a recognized bundled preset updates active_preset to its canonical slug.
    let fifth = store.replace(tokyo_night());
    assert_eq!(fifth.revision, 5);
    assert_eq!(fifth.active_preset, "tokyo-night");
}

#[test]
fn canonical_default_toml_matches_kylver_default() {
    let default_toml_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/themes/default.toml");
    let ov = ThemeOverride::from_toml_file(&default_toml_path)
        .expect("data/themes/default.toml must parse cleanly");
    let mut tokens = SemanticTokens::default();
    let preset = ov.apply_to(&mut tokens);
    assert_eq!(preset.as_deref(), Some(DEFAULT_PRESET_NAME));
    assert_eq!(tokens, SemanticTokens::default());
    assert_eq!(
        tokens.motion.workspace_slide_gap,
        DEFAULT_WORKSPACE_SLIDE_GAP
    );
}

fn assert_system_overrides(snap: &ThemeSnapshot) {
    // Inherited from system override:
    assert!((snap.tokens.roundness - 1.2).abs() < 1e-6);
    assert_eq!(snap.tokens.space.bar_height, 34.0);
    assert_eq!(snap.tokens.typography.sans, "IBM Plex Sans");
}

fn assert_reloaded_style(second: &ThemeSnapshot) {
    assert!((second.tokens.roundness - 1.5).abs() < 1e-6);
    assert_eq!(
        second.tokens.surface.accent,
        Rgba::from_hex("#fabd2f").expect("valid hex")
    );
}

#[test]
fn theme_layer_salvages_valid_fields_when_one_field_is_invalid() {
    let dir = tempfile::tempdir().expect("tempdir");
    let user_path = dir.path().join("theme.toml");
    fs::write(
        &user_path,
        r#"
preset = "nord"
wallpaper_fit = "tiled"
roundness = 1.4

[space]
bar_height = 42.0
"#,
    )
    .expect("write theme.toml");

    let (snap, warnings) = load_merged_from_layer_paths_with_warnings(&ThemeLayerPaths {
        system_paths: &[],
        user_path: Some(&user_path),
        themes_dirs: &[],
        wallpaper_state_path: None,
        wallpaper_dirs: &[],
    });
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].path, user_path);
    assert_eq!(snap.active_preset, "nord");
    assert!((snap.tokens.roundness - 1.4).abs() < 1e-6);
    assert_eq!(snap.tokens.space.bar_height, 42.0);
    assert_eq!(snap.tokens.wallpaper_fit, WallpaperFit::Cover);

    let store = ThemeStore::load_from_paths(None, Some(user_path));
    assert_eq!(store.load_warnings().len(), 1);
}
