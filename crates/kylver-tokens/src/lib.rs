//! Dark-first semantic token schema (`surface.*`, `border.*`, `text.*`, `space.*`,
//! `typography.*`, `motion.*`, `transparency.*`, `effects.*`), `0–200%` parametric roundness with
//! concentric inner-radius math, curated theme presets, and atomic layered TOML theme loading
//! shared across compositor chrome, `kylver-kit`, `kylverctl`, and the shell.

pub mod ansi;
pub mod color;
pub mod error;
pub mod input;
pub mod loader;
pub mod paths;
pub mod presets;
pub mod tokens;
pub mod tone;
pub mod wallpaper;

pub use ansi::AnsiPalette;
pub use color::{LIGHT_LUMINANCE_THRESHOLD, Rgba};
pub use error::TokenError;
pub use input::{
    AccelProfile, ClickMethod, CursorConfig, CursorConfigOverride, DEFAULT_ACCEL_SPEED,
    DEFAULT_CURSOR_SIZE, DEFAULT_OVERVIEW_SWIPE_FINGERS, DEFAULT_REPEAT_DELAY_MS,
    DEFAULT_REPEAT_RATE, DEFAULT_SCROLL_FACTOR, DEFAULT_WORKSPACE_SWIPE_FINGERS,
    DeviceOverrideConfig, GesturesConfig, GesturesConfigOverride, InputConfig, InputConfigOverride,
    InputConfigSnapshot, InputConfigStore, KeyboardConfig, KeyboardConfigOverride, MAX_ACCEL_SPEED,
    MAX_CURSOR_SIZE, MAX_REPEAT_DELAY_MS, MAX_REPEAT_RATE, MAX_SCROLL_FACTOR, MIN_ACCEL_SPEED,
    MIN_CURSOR_SIZE, MIN_REPEAT_DELAY_MS, MIN_REPEAT_RATE, MIN_SCROLL_FACTOR, PointerConfig,
    PointerConfigOverride, SYSTEM_INPUT_PATH, ScrollMethod, TapButtonMap, TouchpadConfig,
    TouchpadConfigOverride, device_pattern_matches, user_input_path, user_input_path_with_env,
};
pub use loader::{
    AnsiOverride, BorderOverride, MotionOverride, SYSTEM_THEME_PATH, SYSTEM_THEMES_DIR,
    SpaceOverride, SurfaceEffectsOverride, SurfaceOverride, TextOverride, ThemeCatalogInfo,
    ThemeOverride, ThemeSnapshot, ThemeStore, TransparencyOverride, TypeOverride,
    available_theme_catalog_in_dirs, available_theme_names_in_dirs, default_themes_dirs,
    discover_themes_in_dirs, load_merged_from_paths, load_merged_from_paths_with_dirs,
    load_merged_from_paths_with_state, normalize_theme_slug, resolve_theme_default,
    resolve_theme_in_dirs, themes_dirs_for_paths, user_theme_path, user_themes_dir,
};
pub use paths::{
    DEFAULT_XDG_CONFIG_DIRS, DEFAULT_XDG_DATA_DIRS, SYNC_DIR_ENV_VAR, SYSTEM_DATA_SUBDIR,
    SYSTEM_SYNC_DIR, XdgEnv, default_sync_dirs, default_sync_dirs_with_env, kylver_data_dirs,
    kylver_data_file_candidates, kylver_layered_asset_dirs, user_sync_dir,
};
pub use presets::{
    BUNDLED_PRESET_NAMES, DEFAULT_PRESET_NAME, bundled_preset_names, bundled_presets,
    catppuccin_mocha, gruvbox_dark, kylver, kylver_dark, kylver_light, nord, preset_by_name,
    tokyo_night,
};
pub use tokens::{
    BorderTokens, DEFAULT_DECORATION_ID, DEFAULT_WINDOW_INNER_GAP, DEFAULT_WINDOW_OUTER_GAP,
    DEFAULT_WORKSPACE_SLIDE_GAP, MAX_ROUNDNESS, MAX_WINDOW_GAP, MAX_WORKSPACE_SLIDE_GAP,
    MIN_ROUNDNESS, MotionTokens, SemanticTokens, SpaceTokens, SurfaceEffectsTokens, SurfaceTokens,
    TextTokens, TransparencyTokens, TypeTokens, clamp_roundness,
};
pub use tone::{Oklab, ThemeTone, oklab_to_srgb, srgb_to_oklab};
pub use wallpaper::{
    SUPPORTED_WALLPAPER_EXTENSIONS, SYSTEM_WALLPAPERS_DIR, ThemeWallpaperSelection, WallpaperEntry,
    WallpaperFit, WallpaperState, default_wallpaper_dirs, discover_wallpapers_in_dirs,
    format_wallpaper_label, is_supported_wallpaper_path, pictures_wallpapers_dir,
    user_wallpaper_state_path, user_wallpapers_dir,
};

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use tempfile::TempDir;

    use super::*;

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
    fn hex_parsing_supports_3_6_and_8_digits_and_rejects_invalid() {
        let short = Rgba::from_hex("#f0a").expect("3-digit hex must parse");
        assert_eq!(short, Rgba::from_rgb8(0xff, 0x00, 0xaa));
        assert_eq!(short.to_hex_rgb(), "#ff00aa");
        assert_eq!(short.to_hex_rgba(), "#ff00aaff");

        let rgb = Rgba::from_hex("  #5E9cFf \n").expect("6-digit hex must parse");
        assert_eq!(rgb, Rgba::from_rgb8(94, 156, 255));
        assert_eq!(rgb.to_hex_rgb(), "#5e9cff");

        let rgba = Rgba::from_hex("#14171ef8").expect("8-digit hex must parse");
        assert_eq!(rgba, Rgba::from_rgba8(20, 23, 30, 248));
        assert_eq!(rgba.to_hex_rgba(), "#14171ef8");
        assert_eq!(rgba.to_string(), "#14171ef8");
        assert_eq!(rgb.to_string(), "#5e9cff");

        for invalid in [
            "",
            "#",
            "5e9cff",
            "#12",
            "#1234",
            "#12345",
            "#1234567",
            "#123456789",
            "#gggggg",
            "#12345z",
            "#+a+b+c",
            "#+1+2+3+4",
            "#🔥12345",
        ] {
            let err = Rgba::from_hex(invalid).expect_err("malformed hex must fail");
            assert_eq!(err, TokenError::InvalidHexColor(invalid.to_owned()));
        }
    }

    #[test]
    fn blend_interpolates_and_clamps_alpha() {
        let black = Rgba::from_rgb8(0, 0, 0);
        let white = Rgba::from_rgb8(255, 255, 255);

        assert_eq!(black.blend(white, 0.0), black);
        assert_eq!(black.blend(white, 1.0), white);
        assert_eq!(black.blend(white, -1.0), black);
        assert_eq!(black.blend(white, 2.5), white);
        assert_eq!(black.blend(white, f32::NAN), black);

        let mid = black.blend(white, 0.5);
        assert!((mid.r - 0.5).abs() < 1e-6);
        assert!((mid.g - 0.5).abs() < 1e-6);
        assert!((mid.b - 0.5).abs() < 1e-6);
        assert!((mid.a - 1.0).abs() < 1e-6);
    }

    #[test]
    fn luminance_is_light_and_contrast_ratio_follow_wcag() {
        let black = Rgba::from_rgb8(0, 0, 0);
        let white = Rgba::from_rgb8(255, 255, 255);

        assert!(black.luminance().abs() < 1e-6);
        assert!((white.luminance() - 1.0).abs() < 1e-6);
        assert!(!black.is_light());
        assert!(white.is_light());

        let max_contrast = black.contrast_ratio(white);
        assert!((max_contrast - 21.0).abs() < 1e-4);
        assert!((white.contrast_ratio(black) - max_contrast).abs() < 1e-6);
        assert!((black.contrast_ratio(black) - 1.0).abs() < 1e-6);

        let dark_bg = SemanticTokens::dark_default().surface.base;
        let strong_fg = SemanticTokens::dark_default().text.strong;
        assert!(!dark_bg.is_light());
        assert!(strong_fg.is_light());
        assert!(dark_bg.contrast_ratio(strong_fg) >= 12.0);
    }

    #[test]
    fn bundled_presets_lookup_polarity_and_readability() {
        let presets = bundled_presets();
        assert_eq!(presets.len(), 7);
        assert_eq!(presets.len(), bundled_preset_names().len());

        for name in bundled_preset_names() {
            let preset = preset_by_name(name).expect("named preset must resolve");
            assert_eq!(preset.name, *name);
            assert_eq!(preset.is_light, preset.surface.base.is_light());
            assert!(
                preset.surface.base.contrast_ratio(preset.text.strong) >= 7.0,
                "preset `{name}` text.strong must meet WCAG AAA"
            );
            assert!(
                preset.surface.base.contrast_ratio(preset.text.base) >= 4.5,
                "preset `{name}` text.base must meet WCAG AA"
            );
            assert!(
                preset.surface.base.contrast_ratio(preset.text.muted) >= 3.5,
                "preset `{name}` text.muted must remain legible"
            );
        }

        assert_eq!(
            preset_by_name("  Tokyo_Night ").map(|t| t.name),
            Some("tokyo-night".to_owned())
        );
        assert!(preset_by_name("does-not-exist").is_none());
        assert_eq!(preset_by_name("kylver"), Some(SemanticTokens::default()));
        assert!(!preset_by_name("kylver").expect("default preset").is_light);
        assert!(
            preset_by_name("kylver-light")
                .expect("light preset")
                .is_light
        );
        assert!(!preset_by_name("kylver-dark").expect("dark preset").is_light);

        // Verify `kylver` (Arctic Dusk) preserves Everforest Dark Medium's luminance ramp
        // and low-glare high-legibility contrast across surfaces, text, and maritime accent.
        let k = kylver();
        assert!(
            (k.surface.bar.luminance() - 0.0221).abs() < 0.002,
            "bar luminance should match Everforest bg_dim"
        );
        assert!(
            (k.surface.base.luminance() - 0.0342).abs() < 0.002,
            "base luminance should match Everforest bg0"
        );
        assert!(
            (k.surface.raised.luminance() - 0.0470).abs() < 0.002,
            "raised luminance should match Everforest bg1"
        );
        assert!(
            (k.surface.elevated.luminance() - 0.0616).abs() < 0.002,
            "elevated luminance should match Everforest bg2"
        );
        assert!(
            (k.text.base.luminance() - 0.5714).abs() < 0.01,
            "text.base luminance should match Everforest fg"
        );
        assert!(k.surface.base.contrast_ratio(k.text.base) >= 7.0);
        assert!(k.surface.base.contrast_ratio(k.text.muted) >= 4.5);
        assert!(k.surface.base.contrast_ratio(k.surface.accent) >= 4.5);
        assert!(k.surface.base.b > k.surface.base.r && k.surface.base.b > k.surface.base.g);
    }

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
        // Inherited from system override:
        assert!((snap.tokens.roundness - 1.2).abs() < 1e-6);
        assert_eq!(snap.tokens.space.bar_height, 34.0);
        assert_eq!(snap.tokens.typography.sans, "IBM Plex Sans");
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
        assert!((second.tokens.roundness - 1.5).abs() < 1e-6);
        assert_eq!(
            second.tokens.surface.accent,
            Rgba::from_hex("#fabd2f").expect("valid hex")
        );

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

    #[test]
    fn space_window_gaps_defaults_backwards_compat_clamping_and_persistence() {
        let defaults = SpaceTokens::dark_default();
        assert_eq!(defaults.inner_gap, DEFAULT_WINDOW_INNER_GAP);
        assert_eq!(defaults.outer_gap, DEFAULT_WINDOW_OUTER_GAP);
        assert_eq!(defaults.inner_gap_px(), 10);
        assert_eq!(defaults.outer_gap_px(), 12);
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

    #[test]
    fn named_custom_themes_and_persistence_roundtrip() {
        let dir = TempDir::new().expect("tempdir");
        let themes_dir = dir.path().join("themes");
        fs::create_dir_all(&themes_dir).expect("mkdir themes");
        let user_path = dir.path().join("theme.toml");

        fs::write(
            themes_dir.join("everforest.toml"),
            r##"
name = "everforest"
decoration = "everforest"
[surface]
base = "#2d353b"
accent = "#7fbbb3"
[effects]
shadow_blur = 16.0
shadow_spread = -1.0
shadow_offset_y = 5.0
glow_blur = 0.0
"##,
        )
        .expect("write everforest.toml");

        fs::write(&user_path, "preset = \"everforest\"\n").expect("write theme.toml");

        let store = ThemeStore::load_from_paths(None, Some(user_path.clone()));
        assert!(store.available_themes().contains(&"everforest".to_owned()));
        let snap = store.snapshot();
        assert_eq!(snap.active_preset, "everforest");
        assert_eq!(snap.tokens.name, "everforest");
        assert_eq!(snap.tokens.decoration, "everforest");
        assert_eq!(snap.tokens.surface.base.to_hex_rgb(), "#2d353b");
        assert_eq!(snap.tokens.surface.accent.to_hex_rgb(), "#7fbbb3");

        // Persisting roundness & decoration survives reload.
        store
            .persist_user_roundness(1.5)
            .expect("persist roundness");
        store
            .persist_user_decoration("kylver.neon")
            .expect("persist decoration");
        let reloaded = store.reload();
        assert_eq!(reloaded.active_preset, "everforest");
        assert!((reloaded.tokens.roundness - 1.5).abs() < 1e-6);
        assert_eq!(reloaded.tokens.decoration, "kylver.neon");

        // Switching preset clears stale top-level decoration override while preserving roundness.
        store
            .persist_user_preset("tokyo-night")
            .expect("persist preset");
        let switched = store.reload();
        assert_eq!(switched.active_preset, "tokyo-night");
        assert_eq!(switched.tokens.decoration, DEFAULT_DECORATION_ID);
        assert!((switched.tokens.roundness - 1.5).abs() < 1e-6);
    }

    #[test]
    fn wallpaper_discovery_and_per_theme_persistence_work_cleanly() {
        let dir = TempDir::new().expect("tempdir");
        let themes_dir = dir.path().join("themes");
        let wp_dir = dir.path().join("wallpapers");
        let ef_wp_dir = wp_dir.join("everforest");
        let nord_wp_dir = wp_dir.join("nord");
        fs::create_dir_all(&themes_dir).expect("mkdir themes");
        fs::create_dir_all(&ef_wp_dir).expect("mkdir ef wp");
        fs::create_dir_all(&nord_wp_dir).expect("mkdir nord wp");

        let ef_img = ef_wp_dir.join("01-misty_pines.png");
        let global_img = wp_dir.join("alpine-lake.webp");
        let nord_img = nord_wp_dir.join("fjord.jpg");
        fs::write(&ef_img, b"fake").expect("write ef img");
        fs::write(&global_img, b"fake").expect("write global img");
        fs::write(&nord_img, b"fake").expect("write nord img");
        fs::write(wp_dir.join("readme.txt"), b"ignore").expect("write txt");

        // Active theme `everforest` lists theme-specific wallpapers first, then global; excludes `nord`.
        let ef_list =
            discover_wallpapers_in_dirs(std::slice::from_ref(&wp_dir), Some("everforest"), false);
        assert_eq!(ef_list.len(), 2);
        assert_eq!(ef_list[0].theme_slug, "everforest");
        assert_eq!(ef_list[0].label, "Misty Pines");
        assert_eq!(ef_list[1].theme_slug, "");
        assert_eq!(ef_list[1].label, "Alpine Lake");

        // With `include_all_themes = true`, other theme subdirectories are included too.
        let all_list =
            discover_wallpapers_in_dirs(std::slice::from_ref(&wp_dir), Some("everforest"), true);
        assert_eq!(all_list.len(), 3);
        assert_eq!(all_list[2].theme_slug, "nord");

        // Per-theme remembered wallpaper switches automatically when changing themes.
        fs::write(
            themes_dir.join("everforest.toml"),
            "name = \"everforest\"\n",
        )
        .expect("write everforest.toml");
        let user_path = dir.path().join("theme.toml");
        fs::write(&user_path, "preset = \"everforest\"\n").expect("write theme.toml");

        let store = ThemeStore::load_from_paths(None, Some(user_path));
        store
            .persist_user_wallpaper("everforest", Some(&ef_img.to_string_lossy()), None)
            .expect("persist ef wp");
        store
            .persist_user_wallpaper(
                "nord",
                Some(&nord_img.to_string_lossy()),
                Some(WallpaperFit::Contain),
            )
            .expect("persist nord wp");

        let ef_snap = store.reload();
        assert_eq!(
            ef_snap.tokens.wallpaper.as_deref(),
            Some(ef_img.to_string_lossy().as_ref())
        );
        assert_eq!(ef_snap.tokens.wallpaper_fit, WallpaperFit::Cover);

        store.persist_user_preset("nord").expect("switch to nord");
        let nord_snap = store.reload();
        assert_eq!(
            nord_snap.tokens.wallpaper.as_deref(),
            Some(nord_img.to_string_lossy().as_ref())
        );
        assert_eq!(nord_snap.tokens.wallpaper_fit, WallpaperFit::Contain);

        store
            .persist_user_preset("everforest")
            .expect("switch back to everforest");
        let back_snap = store.reload();
        assert_eq!(
            back_snap.tokens.wallpaper.as_deref(),
            Some(ef_img.to_string_lossy().as_ref())
        );
    }

    #[test]
    fn surface_effects_tokens_backwards_compat_and_explicit_toggles() {
        // Legacy [effects] table without explicit toggle/border flags deserializes cleanly.
        let legacy: SurfaceEffectsTokens = toml::from_str(
            r#"
shadow_blur = 16.0
shadow_spread = -1.0
shadow_offset_y = 5.0
glow_blur = 14.0
glow_spread = 2.0
"#,
        )
        .expect("legacy SurfaceEffectsTokens must parse");
        assert_eq!(legacy.shadow_blur, 16.0);
        assert_eq!(legacy.glow_blur, 14.0);
        assert_eq!(legacy.glow_enabled, None);
        assert!(!legacy.bar_glow);
        assert_eq!(legacy.shadow_enabled, None);
        assert!(!legacy.bar_shadow);
        assert!(legacy.panel_border);
        assert!(legacy.bar_border);
        assert!(!legacy.bar_decoration_effects);
        assert!(!legacy.shell_inherit_decorations);

        // Explicit flags deserialize and round-trip cleanly.
        let explicit: SurfaceEffectsTokens = toml::from_str(
            r#"
shadow_blur = 20.0
shadow_spread = 0.0
shadow_offset_y = 6.0
glow_blur = 18.0
glow_spread = 0.0
glow_enabled = false
bar_glow = true
shadow_enabled = true
bar_shadow = true
panel_border = false
bar_border = false
bar_decoration_effects = true
shell_inherit_decorations = true
"#,
        )
        .expect("explicit SurfaceEffectsTokens must parse");
        assert_eq!(explicit.glow_enabled, Some(false));
        assert!(explicit.bar_glow);
        assert_eq!(explicit.shadow_enabled, Some(true));
        assert!(explicit.bar_shadow);
        assert!(!explicit.panel_border);
        assert!(!explicit.bar_border);
        assert!(explicit.bar_decoration_effects);
        assert!(explicit.shell_inherit_decorations);

        let serialized = toml::to_string_pretty(&explicit).expect("serialize explicit effects");
        let reparsed: SurfaceEffectsTokens =
            toml::from_str(&serialized).expect("reparse explicit effects");
        assert_eq!(reparsed, explicit);

        // Sparse ThemeOverride applies explicit toggles without erasing blur values.
        let ov = ThemeOverride::from_toml_str(
            r#"
[effects]
glow_enabled = false
bar_glow = true
shadow_enabled = false
bar_shadow = true
panel_border = false
bar_border = false
bar_decoration_effects = true
shell_inherit_decorations = true
"#,
        )
        .expect("sparse effects override must parse");
        let mut tokens = SemanticTokens::dark_default();
        ov.apply_to(&mut tokens);
        assert_eq!(tokens.effects.glow_enabled, Some(false));
        assert_eq!(tokens.effects.glow_blur, 18.0);
        assert!(tokens.effects.bar_glow);
        assert_eq!(tokens.effects.shadow_enabled, Some(false));
        assert_eq!(tokens.effects.shadow_blur, 20.0);
        assert!(tokens.effects.bar_shadow);
        assert!(!tokens.effects.panel_border);
        assert!(!tokens.effects.bar_border);
        assert!(tokens.effects.bar_decoration_effects);
        assert!(tokens.effects.shell_inherit_decorations);
    }

    #[test]
    fn theme_store_persist_user_override_merges_atomically_and_preserves_unrelated_keys() {
        let dir = TempDir::new().expect("tempdir");
        let user_path = dir.path().join("theme.toml");

        fs::write(
            &user_path,
            r#"
preset = "tokyo-night"
custom_user_note = "keep-me"

[typography]
extra_key = 42

[custom_section]
foo = "bar"
"#,
        )
        .expect("write seed theme.toml");

        let store = ThemeStore::load_from_paths(None, Some(user_path.clone()));
        store
            .persist_user_override(&ThemeOverride {
                roundness: Some(3.5),
                base_radius: Some(6.0),
                wallpaper: Some("/tmp/kylver-test-wp.png".to_owned()),
                wallpaper_fit: Some(WallpaperFit::Contain),
                typography: Some(TypeOverride {
                    sans: Some("IBM Plex Sans".to_owned()),
                    mono: Some("JetBrainsMono Nerd Font".to_owned()),
                    base_size: Some(14.0),
                }),
                transparency: Some(TransparencyOverride {
                    surface_opacity: Some(0.85),
                    raised_opacity: Some(0.90),
                    frosted_glass: Some(false),
                    backdrop_blur: Some(12.0),
                    unfocused_multiplier: Some(1.25),
                }),
                effects: Some(SurfaceEffectsOverride {
                    glow_blur: Some(28.0),
                    glow_enabled: Some(false),
                    bar_glow: Some(true),
                    shadow_enabled: Some(true),
                    bar_shadow: Some(true),
                    panel_border: Some(false),
                    bar_border: Some(false),
                    bar_decoration_effects: Some(true),
                    shell_inherit_decorations: Some(true),
                    ..SurfaceEffectsOverride::default()
                }),
                motion: Some(MotionOverride {
                    animations_enabled: Some(false),
                    workspace_slide_gap: Some(48.0),
                    ..MotionOverride::default()
                }),
                ..ThemeOverride::default()
            })
            .expect("persist_user_override must succeed");

        // Unrelated user keys and sections must survive intact.
        let raw = fs::read_to_string(&user_path).expect("read updated theme.toml");
        let table: toml::Table = toml::from_str(&raw).expect("parse updated theme.toml");
        assert_eq!(
            table.get("custom_user_note").and_then(toml::Value::as_str),
            Some("keep-me")
        );
        assert_eq!(
            table
                .get("custom_section")
                .and_then(toml::Value::as_table)
                .and_then(|t| t.get("foo"))
                .and_then(toml::Value::as_str),
            Some("bar")
        );
        assert_eq!(
            table
                .get("typography")
                .and_then(toml::Value::as_table)
                .and_then(|t| t.get("extra_key"))
                .and_then(toml::Value::as_integer),
            Some(42)
        );

        let snap = store.reload();
        assert_eq!(snap.active_preset, "tokyo-night");
        assert!((snap.tokens.roundness - MAX_ROUNDNESS).abs() < 1e-6);
        assert_eq!(snap.tokens.base_radius, 6.0);
        assert_eq!(
            snap.tokens.wallpaper.as_deref(),
            Some("/tmp/kylver-test-wp.png")
        );
        assert_eq!(snap.tokens.wallpaper_fit, WallpaperFit::Contain);
        assert_eq!(snap.tokens.typography.sans, "IBM Plex Sans");
        assert_eq!(snap.tokens.typography.base_size, 14.0);
        assert!((snap.tokens.transparency.surface_opacity - 0.85).abs() < 1e-6);
        assert!((snap.tokens.transparency.raised_opacity - 0.90).abs() < 1e-6);
        assert!(!snap.tokens.transparency.frosted_glass);
        assert_eq!(snap.tokens.transparency.backdrop_blur, 12.0);
        assert!((snap.tokens.transparency.unfocused_multiplier - 1.25).abs() < 1e-6);
        assert_eq!(snap.tokens.effects.glow_blur, 28.0);
        assert_eq!(snap.tokens.effects.glow_enabled, Some(false));
        assert!(snap.tokens.effects.bar_glow);
        assert_eq!(snap.tokens.effects.shadow_enabled, Some(true));
        assert!(snap.tokens.effects.bar_shadow);
        assert!(!snap.tokens.effects.panel_border);
        assert!(!snap.tokens.effects.bar_border);
        assert!(snap.tokens.effects.bar_decoration_effects);
        assert!(snap.tokens.effects.shell_inherit_decorations);
        assert!(!snap.tokens.motion.animations_enabled);
        assert_eq!(snap.tokens.motion.workspace_slide_gap, 48.0);

        // Clearing wallpaper via Some("") removes the key cleanly.
        store
            .persist_user_override(&ThemeOverride {
                wallpaper: Some(String::new()),
                ..ThemeOverride::default()
            })
            .expect("clear wallpaper");
        let raw_after_clear = fs::read_to_string(&user_path).expect("read cleared theme.toml");
        let table_after_clear: toml::Table =
            toml::from_str(&raw_after_clear).expect("parse cleared theme.toml");
        assert!(!table_after_clear.contains_key("wallpaper"));
        let reloaded_clear = store.reload();
        assert_eq!(reloaded_clear.tokens.wallpaper, None);

        // Store with user_path = None is a clean no-op.
        let headless = ThemeStore::load_from_paths(None, None);
        headless
            .persist_user_override(&ThemeOverride {
                roundness: Some(0.5),
                ..ThemeOverride::default()
            })
            .expect("no-op when user_path is None");
    }

    #[test]
    fn theme_store_reset_user_overrides_preserves_preset_and_strips_overrides() {
        let dir = TempDir::new().expect("tempdir");
        let user_path = dir.path().join("theme.toml");

        fs::write(
            &user_path,
            r##"
preset = "nord"
roundness = 160

[surface]
accent = "#ff55aa"

[effects]
glow_enabled = false
panel_border = false
"##,
        )
        .expect("write overridden theme.toml");

        let store = ThemeStore::load_from_paths(None, Some(user_path.clone()));
        let before = store.snapshot();
        assert_eq!(before.active_preset, "nord");
        assert!((before.tokens.roundness - 1.6).abs() < 1e-6);
        assert_eq!(before.tokens.effects.glow_enabled, Some(false));

        store
            .reset_user_overrides()
            .expect("reset_user_overrides must succeed");

        let raw = fs::read_to_string(&user_path).expect("read reset theme.toml");
        let table: toml::Table = toml::from_str(&raw).expect("parse reset theme.toml");
        assert_eq!(table.len(), 1);
        assert_eq!(
            table.get("preset").and_then(toml::Value::as_str),
            Some("nord")
        );

        let after = store.reload();
        assert_eq!(after.active_preset, "nord");
        assert_eq!(after.tokens, nord());

        // When no preset key exists in theme.toml, falls back to active_preset from snapshot.
        fs::write(&user_path, "roundness = 50\n").expect("write preset-less overrides");
        let fallback_store = ThemeStore::load_from_paths(None, Some(user_path.clone()));
        fallback_store
            .reset_user_overrides()
            .expect("reset without preset key");
        let raw_default = fs::read_to_string(&user_path).expect("read default reset");
        let table_default: toml::Table = toml::from_str(&raw_default).expect("parse default reset");
        assert_eq!(
            table_default.get("preset").and_then(toml::Value::as_str),
            Some(DEFAULT_PRESET_NAME)
        );

        // No-op when user_path is None.
        let headless = ThemeStore::load_from_paths(None, None);
        headless
            .reset_user_overrides()
            .expect("no-op when user_path is None");
    }

    #[test]
    fn theme_store_available_theme_catalog_lists_builtins_and_custom_themes() {
        let dir = TempDir::new().expect("tempdir");
        let themes_dir = dir.path().join("themes");
        fs::create_dir_all(&themes_dir).expect("mkdir themes");
        let user_path = dir.path().join("theme.toml");

        let everforest_path = themes_dir.join("everforest.toml");
        fs::write(
            &everforest_path,
            r##"
name = "everforest"
[surface]
base = "#2d353b"
accent = "#7fbbb3"
"##,
        )
        .expect("write everforest.toml");

        let custom_nord_path = themes_dir.join("nord.toml");
        fs::write(
            &custom_nord_path,
            r##"
preset = "nord"
[surface]
accent = "#bf616a"
"##,
        )
        .expect("write custom nord.toml");

        // Malformed custom file should be skipped gracefully.
        fs::write(themes_dir.join("broken.toml"), "[[[invalid toml")
            .expect("write malformed theme");

        let store = ThemeStore::load_from_paths(None, Some(user_path));
        let catalog = store.available_theme_catalog();

        // 6 bundled presets + 1 valid custom theme (`everforest`).
        assert_eq!(catalog.len(), BUNDLED_PRESET_NAMES.len() + 1);
        assert!(!catalog.iter().any(|entry| entry.slug == "broken"));

        let dark = catalog
            .iter()
            .find(|entry| entry.slug == "kylver-dark")
            .expect("kylver-dark must be present");
        assert!(!dark.is_custom);
        assert_eq!(dark.path, None);
        assert!(!dark.tokens.is_light);

        let light = catalog
            .iter()
            .find(|entry| entry.slug == "kylver-light")
            .expect("kylver-light must be present");
        assert!(!light.is_custom);
        assert_eq!(light.path, None);
        assert!(light.tokens.is_light);

        let ef = catalog
            .iter()
            .find(|entry| entry.slug == "everforest")
            .expect("everforest must be present");
        assert!(ef.is_custom);
        assert_eq!(ef.path.as_deref(), Some(everforest_path.as_path()));
        assert_eq!(ef.tokens.surface.base.to_hex_rgb(), "#2d353b");
        assert_eq!(ef.tokens.surface.accent.to_hex_rgb(), "#7fbbb3");

        let custom_nord = catalog
            .iter()
            .find(|entry| entry.slug == "nord")
            .expect("custom nord must be present");
        assert!(custom_nord.is_custom);
        assert_eq!(
            custom_nord.path.as_deref(),
            Some(custom_nord_path.as_path())
        );
        assert_eq!(custom_nord.tokens.surface.accent.to_hex_rgb(), "#bf616a");
    }

    #[test]
    fn persist_user_roundness_roundtrips_all_values_including_1_and_2_percent_and_rejects_non_finite()
     {
        let dir = TempDir::new().expect("tempdir");
        let user_path = dir.path().join("theme.toml");
        fs::write(&user_path, "preset = \"kylver-dark\"\n").expect("write seed theme.toml");

        let store = ThemeStore::load_from_paths(None, Some(user_path.clone()));

        let cases = [
            (0.0_f32, 0.0_f32, "roundness = 0.0"),
            (-0.0_f32, 0.0_f32, "roundness = 0.0"),
            (0.01_f32, 0.01_f32, "roundness = 0.01"),
            (0.02_f32, 0.02_f32, "roundness = 0.02"),
            (0.5_f32, 0.5_f32, "roundness = 0.5"),
            (1.0_f32, 1.0_f32, "roundness = 1.0"),
            (1.5_f32, 1.5_f32, "roundness = 1.5"),
            (1.6_f32, 1.6_f32, "roundness = 1.6"),
            (2.0_f32, 2.0_f32, "roundness = 2.0"),
            (-0.5_f32, 0.0_f32, "roundness = 0.0"),
            (3.5_f32, 2.0_f32, "roundness = 2.0"),
        ];

        for (input, expected, expected_toml_line) in cases {
            store
                .persist_user_roundness(input)
                .expect("finite roundness must persist");
            let raw = fs::read_to_string(&user_path).expect("read theme.toml");
            assert!(
                raw.lines().any(|line| line == expected_toml_line),
                "expected line {expected_toml_line:?} for input={input}, got {raw:?}"
            );
            let table: toml::Table = toml::from_str(&raw).expect("parse theme.toml");
            assert!(
                matches!(table.get("roundness"), Some(toml::Value::Float(_))),
                "roundness for input={input} must be serialized as TOML float, got {raw:?}"
            );

            let reloaded = store.reload();
            assert!(
                (reloaded.tokens.roundness - expected).abs() < 1e-6,
                "for roundness input={input}, expected {expected}, got {}",
                reloaded.tokens.roundness
            );
        }

        // Seed a known finite value and confirm non-finite inputs are rejected without
        // modifying theme.toml.
        store
            .persist_user_roundness(0.02)
            .expect("seed 2% roundness");
        let before_raw = fs::read_to_string(&user_path).expect("read seeded theme.toml");

        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let err = store
                .persist_user_roundness(invalid)
                .expect_err("non-finite roundness must be rejected");
            assert!(
                matches!(err, TokenError::InvalidValue(_)),
                "expected TokenError::InvalidValue for {invalid}, got {err:?}"
            );
        }
        let after_raw = fs::read_to_string(&user_path).expect("read theme.toml after rejection");
        assert_eq!(after_raw, before_raw);
        assert!((store.reload().tokens.roundness - 0.02).abs() < 1e-6);

        // Headless store (user_path = None) still validates finiteness.
        let headless = ThemeStore::load_from_paths(None, None);
        headless
            .persist_user_roundness(0.01)
            .expect("finite no-op when user_path is None");
        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(matches!(
                headless.persist_user_roundness(invalid),
                Err(TokenError::InvalidValue(_))
            ));
        }
    }

    #[test]
    fn persist_user_base_size_clamps_finite_values_and_rejects_non_finite() {
        let dir = TempDir::new().expect("tempdir");
        let user_path = dir.path().join("theme.toml");
        fs::write(&user_path, "preset = \"kylver-dark\"\n").expect("write seed theme.toml");

        let store = ThemeStore::load_from_paths(None, Some(user_path.clone()));

        for (input, expected) in [
            (4.0_f32, 8.0_f32),
            (8.0_f32, 8.0_f32),
            (14.5_f32, 14.5_f32),
            (28.0_f32, 28.0_f32),
            (42.0_f32, 28.0_f32),
        ] {
            store
                .persist_user_base_size(input)
                .expect("finite base_size must persist");
            let reloaded = store.reload();
            assert!(
                (reloaded.tokens.typography.base_size - expected).abs() < 1e-6,
                "for base_size input={input}, expected {expected}, got {}",
                reloaded.tokens.typography.base_size
            );
        }

        // Seed a valid base_size and confirm NaN / ±Inf are rejected cleanly without
        // writing `nan` or `inf` into theme.toml.
        store
            .persist_user_base_size(15.0)
            .expect("seed valid base_size");
        let before_raw = fs::read_to_string(&user_path).expect("read seeded theme.toml");

        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let err = store
                .persist_user_base_size(invalid)
                .expect_err("non-finite base_size must be rejected");
            assert!(
                matches!(err, TokenError::InvalidValue(_)),
                "expected TokenError::InvalidValue for {invalid}, got {err:?}"
            );
        }
        let after_raw = fs::read_to_string(&user_path).expect("read theme.toml after rejection");
        assert_eq!(after_raw, before_raw);
        assert!(!after_raw.contains("nan"));
        assert!(!after_raw.contains("inf"));
        assert!((store.reload().tokens.typography.base_size - 15.0).abs() < 1e-6);

        // Headless store (user_path = None) still validates finiteness.
        let headless = ThemeStore::load_from_paths(None, None);
        headless
            .persist_user_base_size(14.0)
            .expect("finite no-op when user_path is None");
        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(matches!(
                headless.persist_user_base_size(invalid),
                Err(TokenError::InvalidValue(_))
            ));
        }
    }

    #[test]
    fn sparse_toml_round_trip_with_and_without_ansi_and_external() {
        // 1. Minimal TOML without [ansi] or [external] deserializes cleanly and derives valid ANSI.
        let minimal_toml = r##"
name = "minimal-slate"
is_light = false

[surface]
base = "#1e222a"
accent = "#61afef"

[text]
strong = "#e5e9f0"
base = "#cbd5e1"
muted = "#94a3b8"
"##;
        let minimal: SemanticTokens =
            toml::from_str(minimal_toml).expect("minimal SemanticTokens without [ansi]/[external]");
        assert!(
            minimal.ansi.is_none(),
            "omitted [ansi] must deserialize as None"
        );
        assert!(
            minimal.external.is_empty(),
            "omitted [external] must deserialize as empty"
        );

        let serialized_minimal =
            toml::to_string_pretty(&minimal).expect("serialize minimal without ansi/external");
        assert!(
            !serialized_minimal.contains("[ansi]"),
            "None ansi should be skipped on serialize"
        );
        assert!(
            !serialized_minimal.contains("[external"),
            "empty external map should be skipped on serialize"
        );
        let derived = minimal.resolved_ansi();
        for idx in [1, 2, 3, 4, 5, 6, 9, 10, 11, 12, 13, 14] {
            assert!(
                minimal.surface.base.contrast_ratio(derived.as_array()[idx]) >= 3.0,
                "derived ANSI {idx} must meet >= 3.0:1"
            );
        }

        // 2. Sparse ThemeOverride with partial [ansi] and [external] merges cleanly over preset.
        let ov = ThemeOverride::from_toml_str(
            r##"
preset = "tokyo-night"

[ansi]
red = "#ff3355"
bright_green = "#aaff77"

[external.neovim]
colorscheme = "tokyonight-moon"

[external.helix]
theme = "tokyonight"
"##,
        )
        .expect("sparse override with partial ansi and external");

        let mut tokens = SemanticTokens::default();
        let resolved_slug = ov.apply_to(&mut tokens);
        assert_eq!(resolved_slug.as_deref(), Some("tokyo-night"));

        let base_tokyo = tokyo_night();
        let expected_ansi = base_tokyo.resolved_ansi();
        let actual_ansi = tokens.resolved_ansi();
        assert_eq!(
            actual_ansi.red,
            Rgba::from_hex("#ff3355").expect("valid red hex")
        );
        assert_eq!(
            actual_ansi.bright_green,
            Rgba::from_hex("#aaff77").expect("valid bright_green hex")
        );
        // Untouched ANSI slots remain from tokyo-night.
        assert_eq!(actual_ansi.blue, expected_ansi.blue);
        assert_eq!(actual_ansi.cyan, expected_ansi.cyan);
        assert_eq!(actual_ansi.bright_white, expected_ansi.bright_white);

        // External hints merged sparsely per target: neovim colorscheme updated while background
        // and zed/vscode hints survive, plus new helix target added.
        assert_eq!(
            tokens
                .external
                .get("neovim")
                .and_then(|m| m.get("colorscheme"))
                .map(String::as_str),
            Some("tokyonight-moon")
        );
        assert_eq!(
            tokens
                .external
                .get("neovim")
                .and_then(|m| m.get("background"))
                .map(String::as_str),
            Some("dark")
        );
        assert_eq!(
            tokens
                .external
                .get("zed")
                .and_then(|m| m.get("theme"))
                .map(String::as_str),
            Some("Tokyo Night")
        );
        assert_eq!(
            tokens
                .external
                .get("helix")
                .and_then(|m| m.get("theme"))
                .map(String::as_str),
            Some("tokyonight")
        );

        // Full SemanticTokens with explicit [ansi] and [external] round-trips identically.
        let serialized_full =
            toml::to_string_pretty(&tokens).expect("serialize full tokens with ansi/external");
        assert!(serialized_full.contains("[ansi]"));
        assert!(serialized_full.contains("[external.neovim]"));
        let reparsed_full: SemanticTokens =
            toml::from_str(&serialized_full).expect("reparse full tokens");
        assert_eq!(reparsed_full, tokens);

        // 3. Clearing an external key via empty string removes only that key.
        let clear_ov = ThemeOverride::from_toml_str(
            r#"
[external.helix]
theme = ""
"#,
        )
        .expect("clear override");
        clear_ov.apply_to(&mut tokens);
        assert!(!tokens.external.contains_key("helix"));
        assert!(tokens.external.contains_key("zed"));

        // 4. persist_user_override writes [ansi] and [external] cleanly and reloads identically.
        let dir = TempDir::new().expect("tempdir");
        let user_path = dir.path().join("theme.toml");
        fs::write(&user_path, "preset = \"nord\"\n").expect("seed nord theme.toml");
        let store = ThemeStore::load_from_paths(None, Some(user_path));
        let mut ext_patch = std::collections::BTreeMap::new();
        ext_patch.insert(
            "neovim".to_owned(),
            std::collections::BTreeMap::from([("colorscheme".to_owned(), "nordic".to_owned())]),
        );
        store
            .persist_user_override(&ThemeOverride {
                ansi: Some(AnsiOverride {
                    magenta: Some(Rgba::from_rgb8(0xd0, 0x70, 0xc0)),
                    ..AnsiOverride::default()
                }),
                external: ext_patch,
                ..ThemeOverride::default()
            })
            .expect("persist ansi and external override");
        let reloaded = store.reload();
        assert_eq!(
            reloaded.tokens.resolved_ansi().magenta,
            Rgba::from_rgb8(0xd0, 0x70, 0xc0)
        );
        assert_eq!(
            reloaded
                .tokens
                .external
                .get("neovim")
                .and_then(|m| m.get("colorscheme"))
                .map(String::as_str),
            Some("nordic")
        );
        assert_eq!(
            reloaded
                .tokens
                .external
                .get("zed")
                .and_then(|m| m.get("theme"))
                .map(String::as_str),
            Some("Nord")
        );
    }

    #[test]
    fn all_bundled_presets_include_curated_ansi_and_external_hints() {
        for preset in bundled_presets() {
            assert!(
                preset.ansi.is_some(),
                "preset `{}` must ship a curated [ansi] palette",
                preset.name
            );
            for target in ["neovim", "zed", "vscode"] {
                let hints = preset.external.get(target).unwrap_or_else(|| {
                    panic!("preset `{}` missing [external.{target}]", preset.name)
                });
                assert!(
                    !hints.is_empty(),
                    "preset `{}` [external.{target}] must not be empty",
                    preset.name
                );
            }
        }
    }

    #[test]
    fn standalone_custom_theme_does_not_inherit_arctic_dusk_ansi_or_external() {
        let dir = TempDir::new().expect("tempdir");
        let themes_dir = dir.path().join("themes");
        fs::create_dir_all(&themes_dir).expect("mkdir themes");

        fs::write(
            themes_dir.join("obsidian-rose.toml"),
            r##"
name = "obsidian-rose"
is_light = false

[surface]
base = "#18141c"
accent = "#e0569c"

[text]
strong = "#f5edf8"
base = "#dccfe3"
muted = "#9e8ea8"
accent = "#f072b4"
danger = "#ff5c7c"
warning = "#f4b961"
success = "#6bd490"
"##,
        )
        .expect("write standalone custom theme");

        let (slug, tokens) =
            resolve_theme_in_dirs("obsidian-rose", std::slice::from_ref(&themes_dir))
                .expect("custom theme must resolve");
        assert_eq!(slug, "obsidian-rose");
        assert!(
            tokens.ansi.is_none(),
            "standalone custom theme without [ansi] must not inherit Arctic Dusk's explicit ANSI palette"
        );
        assert!(
            tokens.external.is_empty(),
            "standalone custom theme without [external] must not inherit Everforest Dark hints"
        );

        // Derived ANSI must reflect the custom theme's own palette rather than Arctic Dusk.
        let derived = tokens.resolved_ansi();
        assert_ne!(derived, AnsiPalette::kylver_default());
        assert_eq!(
            derived.red,
            Rgba::from_hex("#ff5c7c").expect("valid custom danger hex")
        );
    }

    #[test]
    fn persist_user_override_external_suppression_survives_reload_and_normalized_merges_trimmed_targets()
     {
        let dir = TempDir::new().expect("tempdir");
        let user_path = dir.path().join("theme.toml");
        fs::write(&user_path, "preset = \"tokyo-night\"\n").expect("seed tokyo-night theme.toml");

        let store = ThemeStore::load_from_paths(None, Some(user_path.clone()));
        assert_eq!(
            store
                .snapshot()
                .tokens
                .external
                .get("neovim")
                .and_then(|m| m.get("colorscheme"))
                .map(String::as_str),
            Some("tokyonight-night")
        );

        // Explicitly suppress inherited `neovim.colorscheme` with `""`.
        let mut suppress = std::collections::BTreeMap::new();
        suppress.insert(
            "neovim".to_owned(),
            std::collections::BTreeMap::from([("colorscheme".to_owned(), String::new())]),
        );
        store
            .persist_user_override(&ThemeOverride {
                external: suppress,
                ..ThemeOverride::default()
            })
            .expect("persist external suppression");

        // The empty string suppression must remain persisted in theme.toml so reload does not
        // resurrect Tokyo Night's `colorscheme`.
        let raw = fs::read_to_string(&user_path).expect("read theme.toml");
        assert!(
            raw.contains("colorscheme = \"\""),
            "expected explicit empty suppression in theme.toml, got:\n{raw}"
        );

        let reloaded = store.reload();
        assert_eq!(
            reloaded
                .tokens
                .external
                .get("neovim")
                .and_then(|m| m.get("colorscheme")),
            None,
            "suppressed inherited external hint must not resurrect on reload"
        );
        assert_eq!(
            reloaded
                .tokens
                .external
                .get("neovim")
                .and_then(|m| m.get("background"))
                .map(String::as_str),
            Some("dark"),
            "sibling external hints must survive"
        );
        assert_eq!(
            reloaded
                .tokens
                .external
                .get("zed")
                .and_then(|m| m.get("theme"))
                .map(String::as_str),
            Some("Tokyo Night")
        );

        // SemanticTokens::normalized() must merge colliding trimmed target keys instead of
        // overwriting one target sub-map with the other.
        let mut tokens = SemanticTokens::dark_default();
        tokens.external.clear();
        tokens.external.insert(
            " neovim ".to_owned(),
            std::collections::BTreeMap::from([("colorscheme".to_owned(), "kanagawa".to_owned())]),
        );
        tokens.external.insert(
            "neovim".to_owned(),
            std::collections::BTreeMap::from([("background".to_owned(), "dark".to_owned())]),
        );
        let normalized = tokens.normalized();
        let nvim = normalized
            .external
            .get("neovim")
            .expect("merged neovim hints present");
        assert_eq!(
            nvim.get("colorscheme").map(String::as_str),
            Some("kanagawa")
        );
        assert_eq!(nvim.get("background").map(String::as_str), Some("dark"));
    }
}
