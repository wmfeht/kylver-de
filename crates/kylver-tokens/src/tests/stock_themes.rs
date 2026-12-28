// SPDX-License-Identifier: MIT

use std::fs;
use std::path::PathBuf;

use tempfile::TempDir;

use crate::*;

fn repo_data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data")
}

#[test]
fn fresh_install_catalog_has_nine_stock_themes_without_duplicates() {
    let data_themes = repo_data_dir().join("themes");
    let names = available_theme_names_in_dirs(std::slice::from_ref(&data_themes));
    assert_eq!(
        names,
        vec![
            "everfjord",
            "everforest",
            "tokyo-night",
            "kylver-dark",
            "catppuccin-mocha",
            "nord",
            "gruvbox-dark",
            "kylver-light",
            "osaka-jade",
        ]
    );
    let catalog = available_theme_catalog_in_dirs(std::slice::from_ref(&data_themes));
    assert_eq!(catalog.len(), 9);
    assert!(!catalog.iter().any(|entry| entry.slug == "default"));
}

#[test]
fn bundled_data_theme_files_match_rust_presets() {
    let data_themes = repo_data_dir().join("themes");

    let default_ov =
        ThemeOverride::from_toml_file(&data_themes.join("default.toml")).expect("parse default");
    let mut from_default = SemanticTokens::default();
    let preset_slug = default_ov.apply_to(&mut from_default);
    assert_eq!(preset_slug.as_deref(), Some("everfjord"));
    assert_eq!(from_default.normalized(), everfjord().normalized());

    let (_, from_osaka) =
        resolve_theme_in_dirs("osaka-jade", std::slice::from_ref(&data_themes)).expect("osaka");
    assert_eq!(from_osaka.normalized(), osaka_jade().normalized());
}

#[test]
fn all_nine_stock_themes_ship_four_wallpapers_and_resolve_starting_image() {
    let wallpapers_dir = repo_data_dir().join("wallpapers");
    let roots = vec![wallpapers_dir.clone()];

    for slug in BUNDLED_PRESET_NAMES {
        let entries = discover_wallpapers_in_dirs(&roots, Some(slug), false);
        assert_eq!(
            entries.len(),
            4,
            "stock theme `{slug}` must ship exactly 4 wallpapers"
        );
        let expected_file = starting_wallpaper_filename(slug).expect("starting wallpaper");
        let resolved = resolve_theme_wallpaper_fallback(&roots, slug, None, false)
            .expect("starting image must resolve");
        assert!(
            resolved.ends_with(expected_file),
            "stock theme `{slug}` expected starting `{expected_file}`, got `{resolved}`"
        );
    }
}

#[test]
fn legacy_kylver_slug_migrates_cleanly_while_preserving_personal_themes_and_siblings() {
    let dir = TempDir::new().expect("tempdir");
    let user_path = dir.path().join("theme.toml");
    let themes_dir = dir.path().join("themes");
    fs::create_dir_all(&themes_dir).expect("mkdir themes");

    // Legacy theme.toml with `preset = "kylver"` resolves to everfjord.
    fs::write(&user_path, "preset = \"kylver\"\n").expect("write legacy theme.toml");
    let store = ThemeStore::load_from_paths(None, Some(user_path.clone()));
    assert_eq!(store.snapshot().active_preset, "everfjord");
    assert_eq!(store.snapshot().tokens.name, "everfjord");

    // Explicit reset writes canonical `everfjord`.
    store.reset_user_overrides().expect("reset overrides");
    let raw = fs::read_to_string(&user_path).expect("read rewritten theme.toml");
    assert!(raw.contains("preset = \"everfjord\""), "got:\n{raw}");

    // Sibling slugs kylver-dark and kylver-light are never redirected.
    assert_eq!(canonical_stock_slug("kylver-dark"), "kylver-dark");
    assert_eq!(canonical_stock_slug("kylver-light"), "kylver-light");
    let (dark_slug, _) = resolve_theme_in_dirs("kylver-dark", &[]).expect("kylver-dark");
    let (light_slug, _) = resolve_theme_in_dirs("kylver-light", &[]).expect("kylver-light");
    assert_eq!(dark_slug, "kylver-dark");
    assert_eq!(light_slug, "kylver-light");

    // Personal theme inheriting `preset = "kylver"` resolves cleanly against everfjord.
    fs::write(
        themes_dir.join("custom.toml"),
        "preset = \"kylver\"\n[surface]\naccent = \"#123456\"\n",
    )
    .expect("write custom.toml");
    let (custom_slug, custom_tokens) =
        resolve_theme_in_dirs("custom", std::slice::from_ref(&themes_dir)).expect("custom");
    assert_eq!(custom_slug, "custom");
    assert_eq!(
        custom_tokens.surface.accent,
        Rgba::from_rgb8(0x12, 0x34, 0x56)
    );
    assert_eq!(custom_tokens.surface.base, everfjord().surface.base);

    // Personal `themes/kylver.toml` keeps precedence and is not treated as a stock slug.
    fs::write(
        themes_dir.join("kylver.toml"),
        "preset = \"kylver\"\nname = \"My Legacy Kylver\"\n[surface]\naccent = \"#654321\"\n",
    )
    .expect("write personal kylver.toml");
    assert!(resolve_stock_theme_in_dirs("kylver", &[]).is_none());
    let (personal_slug, personal_tokens) =
        resolve_theme_in_dirs("kylver", std::slice::from_ref(&themes_dir)).expect("personal");
    assert_eq!(personal_slug, "kylver");
    assert_eq!(personal_tokens.name, "My Legacy Kylver");
    assert_eq!(
        personal_tokens.surface.accent,
        Rgba::from_rgb8(0x65, 0x43, 0x21)
    );
}

#[test]
fn wallpaper_fallback_chain_legacy_dir_and_explicit_clear() {
    let dir = TempDir::new().expect("tempdir");
    let wp_root = dir.path().join("wallpapers");
    let legacy_dir = wp_root.join("kylver");
    fs::create_dir_all(&legacy_dir).expect("mkdir legacy wallpapers");

    let custom_img = legacy_dir.join("02-custom.webp");
    fs::write(&custom_img, b"img").expect("write custom img");

    // Legacy `wallpapers/kylver/` entries are discovered under `everfjord`.
    let discovered =
        discover_wallpapers_in_dirs(std::slice::from_ref(&wp_root), Some("everfjord"), false);
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].path, custom_img);

    // Fallback: missing selected -> another readable entry when starting image is absent.
    let missing = dir.path().join("missing.webp");
    let fallback = resolve_theme_wallpaper_fallback(
        std::slice::from_ref(&wp_root),
        "everfjord",
        Some(missing.to_string_lossy().as_ref()),
        false,
    );
    assert_eq!(
        fallback.as_deref(),
        Some(custom_img.to_string_lossy().as_ref())
    );

    // When starting image exists, missing selected falls back to starting image first.
    let start_img = wp_root
        .join("everfjord")
        .join(starting_wallpaper_filename("everfjord").expect("start"));
    fs::create_dir_all(start_img.parent().expect("parent")).expect("mkdir everfjord wp");
    fs::write(&start_img, b"start").expect("write start");
    let fallback_start = resolve_theme_wallpaper_fallback(
        std::slice::from_ref(&wp_root),
        "everfjord",
        Some(missing.to_string_lossy().as_ref()),
        false,
    );
    assert_eq!(
        fallback_start.as_deref(),
        Some(start_img.to_string_lossy().as_ref())
    );

    // Valid selected image wins over starting image.
    let selected_ok = resolve_theme_wallpaper_fallback(
        std::slice::from_ref(&wp_root),
        "everfjord",
        Some(custom_img.to_string_lossy().as_ref()),
        false,
    );
    assert_eq!(
        selected_ok.as_deref(),
        Some(custom_img.to_string_lossy().as_ref())
    );

    // Explicit clear stays cleared (base surface color).
    let cleared =
        resolve_theme_wallpaper_fallback(std::slice::from_ref(&wp_root), "everfjord", None, true);
    assert_eq!(cleared, None);

    // No readable entries for a theme -> None (base surface color).
    let empty_theme =
        resolve_theme_wallpaper_fallback(std::slice::from_ref(&wp_root), "nord", None, false);
    assert_eq!(empty_theme, None);
}
