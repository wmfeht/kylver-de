// SPDX-License-Identifier: MIT

use super::*;

fn assert_valid_hex_rgb(value: &str, field: &str) {
    assert_eq!(
        value.len(),
        7,
        "expected #rrggbb for {field}, got {value:?}"
    );
    assert!(
        value.starts_with('#') && value[1..].bytes().all(|b| b.is_ascii_hexdigit()),
        "expected valid hex RGB for {field}, got {value:?}"
    );
}

fn assert_full_palette(palette: &ThemePaletteSummary) {
    assert_valid_hex_rgb(&palette.background, "background");
    assert_valid_hex_rgb(&palette.dark_background, "dark_background");
    assert_valid_hex_rgb(&palette.darker_background, "darker_background");
    assert_valid_hex_rgb(&palette.lighter_background, "lighter_background");
    assert_valid_hex_rgb(&palette.foreground, "foreground");
    assert_valid_hex_rgb(&palette.accent, "accent");
    assert_valid_hex_rgb(&palette.selection, "selection");
    assert_valid_hex_rgb(&palette.muted, "muted");
    assert_valid_hex_rgb(&palette.red, "red");
    assert_valid_hex_rgb(&palette.orange, "orange");
    assert_valid_hex_rgb(&palette.yellow, "yellow");
    assert_valid_hex_rgb(&palette.green, "green");
    assert_valid_hex_rgb(&palette.cyan, "cyan");
    assert_valid_hex_rgb(&palette.blue, "blue");
    assert_valid_hex_rgb(&palette.magenta, "magenta");
}

fn seed_catalog(dir: &Path) -> PathBuf {
    let sys_themes = dir.join("system/themes");
    let user_themes = dir.join("config/themes");
    let wallpapers_root = dir.join("config/wallpapers");
    fs::create_dir_all(&sys_themes).expect("mkdir sys themes");
    fs::create_dir_all(&user_themes).expect("mkdir user themes");
    fs::create_dir_all(wallpapers_root.join("moss-studio")).expect("mkdir theme wallpapers");

    // System-provided theme (non-bundled, non-user -> is_stock=true, deletable=false).
    fs::write(
        sys_themes.join("solarized.toml"),
        "name = \"Solarized Dark\"\n[surface]\naccent = \"#268bd2\"\n",
    )
    .expect("write system solarized");

    // Active user theme -> is_user=true, is_stock=false, is_active=true, deletable=false.
    fs::write(
        user_themes.join("moss-studio.toml"),
        "name = \"Moss Studio\"\n[surface]\nbase = \"#2b3339\"\naccent = \"#a7c080\"\n",
    )
    .expect("write moss-studio");

    // Inactive user theme -> is_user=true, is_stock=false, is_active=false, deletable=true.
    fs::write(
        user_themes.join("sunset_glow.toml"),
        "is_light = true\n[surface]\nbase = \"#fff4eb\"\naccent = \"#e06c3a\"\n",
    )
    .expect("write sunset_glow");

    // User override of bundled stock preset -> is_user=true, is_stock=true, deletable=false.
    fs::write(
        user_themes.join("tokyo-night.toml"),
        "preset = \"tokyo-night\"\n[surface]\naccent = \"#ff77aa\"\n",
    )
    .expect("write tokyo-night override");

    // Active persisted theme is `moss-studio`.
    fs::write(dir.join("config/theme.toml"), "preset = \"moss-studio\"\n")
        .expect("write user theme.toml");

    // Theme-matched wallpapers for `moss-studio` + one global wallpaper that must not pollute
    // themes without their own subdir.
    let wp_a = wallpapers_root.join("moss-studio/01-pine.png");
    let wp_b = wallpapers_root.join("moss-studio/02-mist.jpg");
    let wp_global = wallpapers_root.join("global-sky.png");
    fs::write(&wp_a, b"fake-png-bytes-1234").expect("write wp_a");
    fs::write(&wp_b, b"fake-jpg-bytes").expect("write wp_b");
    fs::write(&wp_global, b"global-png").expect("write global");
    wp_a
}

fn assert_stock(entry: &ThemeCatalogEntry) {
    assert!(entry.is_stock);
    assert!(!entry.deletable);
}

fn assert_unmodified_stock(entry: &ThemeCatalogEntry) {
    assert!(entry.is_stock);
    assert!(!entry.is_user);
    assert!(!entry.deletable);
}

fn assert_user_theme(entry: &ThemeCatalogEntry) {
    assert!(entry.is_user);
    assert!(!entry.is_stock);
}

fn assert_no_preview(entry: &ThemeCatalogEntry) {
    assert_eq!(entry.background_count, 0);
    assert!(entry.preview_path.is_none());
    assert!(entry.preview_file_size.is_none());
}

fn assert_stock_entries(entries: &[ThemeCatalogEntry]) {
    // Bundled dark theme (unmodified stock).
    let nord = entries
        .iter()
        .find(|e| e.slug == "nord")
        .expect("nord entry");
    assert_eq!(nord.name, "Nord");
    assert_unmodified_stock(nord);
    assert!(!nord.is_active);
    assert!(!nord.is_light);
    assert_eq!(nord.dir, "");
    assert_no_preview(nord);
    assert!(nord.thumbnail_path.is_none());

    // Bundled light theme.
    let light = entries
        .iter()
        .find(|e| e.slug == "kylver-light")
        .expect("kylver-light entry");
    assert_eq!(light.name, "Kylver Light");
    assert!(light.is_light);
    assert_stock(light);

    // User override of stock preset: is_user=true, is_stock=true, deletable=false.
    let tokyo = entries
        .iter()
        .find(|e| e.slug == "tokyo-night")
        .expect("tokyo-night entry");
    assert!(tokyo.is_user);
    assert_stock(tokyo);
    assert_eq!(tokyo.palette.accent, "#ff77aa");

    // System-provided custom theme: is_stock=true, is_user=false, deletable=false.
    let solarized = entries
        .iter()
        .find(|e| e.slug == "solarized")
        .expect("solarized entry");
    assert_eq!(solarized.name, "Solarized Dark");
    assert_unmodified_stock(solarized);
}

fn assert_everforest_preview(everforest: &ThemeCatalogEntry, wp_a: &Path) {
    assert_eq!(everforest.background_count, 2);
    assert_eq!(
        everforest.preview_path.as_deref(),
        Some(
            fs::canonicalize(wp_a)
                .expect("canon wp_a")
                .to_string_lossy()
                .as_ref()
        )
    );
    assert_eq!(everforest.preview_file_size, Some(19));
}

fn assert_palette_json(everforest: &ThemeCatalogEntry) {
    // Verify JSON field names match `types/kylver-shell.d.luau`.
    let json_val = serde_json::to_value(everforest).expect("serialize ThemeCatalogEntry");
    let palette_obj = json_val
        .get("palette")
        .and_then(serde_json::Value::as_object)
        .expect("palette object");
    for key in [
        "background",
        "dark_background",
        "darker_background",
        "lighter_background",
        "foreground",
        "accent",
        "selection",
        "muted",
        "red",
        "orange",
        "yellow",
        "green",
        "cyan",
        "blue",
        "magenta",
    ] {
        assert!(
            palette_obj.contains_key(key),
            "missing palette key `{key}` in serialized JSON"
        );
    }
}

fn assert_current_theme(current: &ThemeCurrentInfo) {
    assert_eq!(current.slug, "moss-studio");
    assert_eq!(current.name, "Moss Studio");
    assert!(!current.is_light);
}

#[test]
fn list_theme_entries_populates_palette_flags_and_theme_wallpapers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = crate::ServicePaths::in_dir(dir.path());
    let wp_a = seed_catalog(dir.path());
    let hub = crate::ServiceHub::with_paths(paths);
    let entries = hub.list_theme_entries();
    assert!(entries.len() >= BUNDLED_PRESET_NAMES.len() + 3);

    for entry in &entries {
        assert_full_palette(&entry.palette);
    }

    assert_stock_entries(&entries);
    // Active user theme: is_user=true, is_stock=false, is_active=true, deletable=false.
    let moss_studio = entries
        .iter()
        .find(|e| e.slug == "moss-studio")
        .expect("moss-studio entry");
    assert_eq!(moss_studio.name, "Moss Studio");
    assert_user_theme(moss_studio);
    assert!(moss_studio.is_active);
    assert!(!moss_studio.deletable);
    assert_everforest_preview(moss_studio, &wp_a);
    assert!(moss_studio.thumbnail_path.is_none());
    assert_eq!(moss_studio.palette.background, "#2b3339");
    assert_eq!(moss_studio.palette.accent, "#a7c080");

    // Inactive user theme: is_user=true, is_stock=false, is_active=false, deletable=true.
    let sunset = entries
        .iter()
        .find(|e| e.slug == "sunset-glow")
        .expect("sunset-glow entry");
    assert_eq!(sunset.name, "Sunset Glow");
    assert_user_theme(sunset);
    assert!(!sunset.is_active);
    assert!(sunset.deletable);
    assert!(sunset.is_light);

    assert_palette_json(moss_studio);

    // Current theme info reflects persisted active theme and resolves its first readable wallpaper.
    let current = hub.current_theme_info();
    assert_current_theme(&current);
    assert_eq!(
        current.background.as_deref(),
        Some(
            fs::canonicalize(&wp_a)
                .expect("canon wp_a")
                .to_string_lossy()
                .as_ref()
        )
    );

    // Setting a wallpaper explicitly preserves `ThemeCurrentInfo.background`.
    let _ = hub
        .set_wallpaper(&wp_a.to_string_lossy(), None)
        .expect("set wallpaper");
    let current_with_bg = hub.current_theme_info();
    assert_eq!(
        current_with_bg.background.as_deref(),
        Some(
            fs::canonicalize(&wp_a)
                .expect("canon wp_a")
                .to_string_lossy()
                .as_ref()
        )
    );
}

fn assert_bundled_palettes(snap: &crate::ShellSnapshot) {
    // Dark bundled preset.
    let tokyo = snap
        .launcher
        .theme_palettes
        .get("tokyo-night")
        .expect("tokyo-night palette in launcher snapshot");
    assert_full_palette(tokyo);
    assert_eq!(tokyo.background, "#1a1b26");
    assert_eq!(tokyo.accent, "#7aa2f7");
    assert_eq!(tokyo.foreground, "#c0caf5");

    // Light bundled preset.
    let light = snap
        .launcher
        .theme_palettes
        .get("kylver-light")
        .expect("kylver-light palette in launcher snapshot");
    assert_full_palette(light);
    let light_tokens = preset_by_name("kylver-light").expect("kylver-light preset");
    assert_eq!(light.background, light_tokens.surface.base.to_hex_rgb());
    assert_eq!(light.foreground, light_tokens.text.strong.to_hex_rgb());
    assert_eq!(light.accent, light_tokens.surface.accent.to_hex_rgb());
}

fn assert_sunset_surfaces(custom: &ThemePaletteSummary) {
    assert_eq!(custom.background, "#1c1418");
    assert_eq!(custom.lighter_background, "#2f2229");
}

fn assert_sunset_status_colors(custom: &ThemePaletteSummary) {
    assert_eq!(custom.red, "#e05a6d");
    assert_eq!(custom.yellow, "#f2c14e");
    assert_eq!(custom.green, "#7bc47f");
}

#[test]
fn launcher_theme_palettes_include_dark_light_and_custom_themes_and_reload() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = crate::ServicePaths::in_dir(dir.path());
    let user_themes = dir.path().join("config/themes");
    fs::create_dir_all(&user_themes).expect("mkdir user themes");

    let custom_file = user_themes.join("my-sunset.toml");
    fs::write(
        &custom_file,
        r##"
name = "My Sunset"
is_light = false

[surface]
base = "#1c1418"
elevated = "#2f2229"
accent = "#e87a5d"

[text]
strong = "#f5e6d3"
danger = "#e05a6d"
warning = "#f2c14e"
success = "#7bc47f"
"##,
    )
    .expect("write custom theme");

    let hub = crate::ServiceHub::with_paths(paths);
    let snap = hub.snapshot();

    assert_bundled_palettes(&snap);
    // Custom user theme.
    let custom = snap
        .launcher
        .theme_palettes
        .get("my-sunset")
        .expect("my-sunset palette in launcher snapshot");
    assert_full_palette(custom);
    assert_sunset_surfaces(custom);
    assert_eq!(custom.foreground, "#f5e6d3");
    assert_eq!(custom.accent, "#e87a5d");
    assert_sunset_status_colors(custom);

    // Updating custom theme on disk and calling reload_theme refreshes launcher theme_palettes.
    fs::write(
        &custom_file,
        r##"
name = "My Sunset"
is_light = false

[surface]
base = "#241920"
elevated = "#382832"
accent = "#ff8c69"

[text]
strong = "#fff2e0"
"##,
    )
    .expect("update custom theme");

    let _ = hub.reload_theme();
    let reloaded = hub.snapshot();
    let updated_custom = reloaded
        .launcher
        .theme_palettes
        .get("my-sunset")
        .expect("updated my-sunset palette");
    assert_eq!(updated_custom.background, "#241920");
    assert_eq!(updated_custom.accent, "#ff8c69");
    assert_eq!(updated_custom.foreground, "#fff2e0");
}

#[test]
fn stock_catalog_preview_wallpaper_matches_compositor_starting_image_for_all_nine_themes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let store = ThemeStore::load_from_layers_full(
        Vec::new(),
        Some(dir.path().join("theme.toml")),
        vec![data_dir.join("themes")],
        Some(dir.path().join("wallpapers.toml")),
        vec![data_dir.join("wallpapers")],
    );
    let service = ThemeService::from_store_direct(store);
    let catalog = service.list_theme_entries();
    assert_eq!(catalog.len(), 9);

    for entry in &catalog {
        assert_eq!(
            entry.background_count, 4,
            "stock theme `{}` must report 4 wallpapers",
            entry.slug
        );
        let preview_wp = entry
            .preview_path
            .as_deref()
            .expect("stock theme must have a preview wallpaper");
        let expected_file =
            kylver_tokens::starting_wallpaper_filename(&entry.slug).expect("starting image");
        assert!(
            preview_wp.ends_with(expected_file),
            "catalog preview for `{}` expected `{expected_file}`, got `{preview_wp}`",
            entry.slug
        );
        let preview_snap = service
            .preview_theme_preset(Some(&entry.slug))
            .expect("preview stock preset");
        assert_eq!(
            preview_snap.tokens.wallpaper.as_deref(),
            Some(preview_wp),
            "preview snapshot wallpaper must match catalog preview for `{}`",
            entry.slug
        );
    }
}
