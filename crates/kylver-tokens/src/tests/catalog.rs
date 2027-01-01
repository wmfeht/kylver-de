// SPDX-License-Identifier: MIT

use crate::*;
use std::fs;
use tempfile::TempDir;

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
    assert_everforest_colors(&snap.tokens);

    // Persisting roundness & decoration survives reload.
    store
        .persist_user_roundness(1.5)
        .expect("persist roundness");
    store
        .persist_user_decoration("kylver.left")
        .expect("persist decoration");
    let reloaded = store.reload();
    assert_eq!(reloaded.active_preset, "everforest");
    assert!((reloaded.tokens.roundness - 1.5).abs() < 1e-6);
    assert_eq!(reloaded.tokens.decoration, "kylver.left");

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
    assert_wallpaper(&ef_list[0], "everforest", "Misty Pines");
    assert_wallpaper(&ef_list[1], "", "Alpine Lake");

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
fn theme_store_available_theme_catalog_lists_builtins_and_custom_themes() {
    let dir = TempDir::new().expect("tempdir");
    let themes_dir = dir.path().join("themes");
    fs::create_dir_all(&themes_dir).expect("mkdir themes");
    let user_path = dir.path().join("theme.toml");

    let custom_studio_path = themes_dir.join("moss-studio.toml");
    fs::write(
        &custom_studio_path,
        r##"
name = "moss-studio"
[surface]
base = "#2d353b"
accent = "#7fbbb3"
"##,
    )
    .expect("write moss-studio.toml");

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
    fs::write(themes_dir.join("broken.toml"), "[[[invalid toml").expect("write malformed theme");

    let store = ThemeStore::load_from_paths(None, Some(user_path));
    let catalog = store.available_theme_catalog();

    // 9 bundled presets + 1 valid custom theme (`moss-studio`).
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
        .find(|entry| entry.slug == "moss-studio")
        .expect("moss-studio must be present");
    assert!(ef.is_custom);
    assert_eq!(ef.path.as_deref(), Some(custom_studio_path.as_path()));
    assert_everforest_colors(&ef.tokens);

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

fn assert_everforest_colors(tokens: &SemanticTokens) {
    assert_eq!(tokens.surface.base.to_hex_rgb(), "#2d353b");
    assert_eq!(tokens.surface.accent.to_hex_rgb(), "#7fbbb3");
}

fn assert_wallpaper(entry: &WallpaperEntry, slug: &str, label: &str) {
    assert_eq!(entry.theme_slug, slug);
    assert_eq!(entry.label, label);
}
