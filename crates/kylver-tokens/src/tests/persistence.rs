// SPDX-License-Identifier: MIT

use super::*;
use std::fs;
use tempfile::TempDir;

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
    persist_style_patch(&store);

    assert_unrelated_keys(&user_path);

    let snap = store.reload();
    assert_eq!(snap.active_preset, "tokyo-night");
    assert!((snap.tokens.roundness - MAX_ROUNDNESS).abs() < 1e-6);
    assert_eq!(snap.tokens.base_radius, 6.0);
    assert_wallpaper(&snap);
    assert_eq!(snap.tokens.typography.sans, "IBM Plex Sans");
    assert_eq!(snap.tokens.typography.base_size, 14.0);
    assert_opacity(&snap);
    assert_backdrop(&snap);
    assert_glow(&snap);
    assert_enabled_shadow(&snap.tokens.effects);
    assert_custom_borders(&snap.tokens.effects);
    assert!(!snap.tokens.effects.dock_use_at_rest);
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

fn persist_style_patch(store: &ThemeStore) {
    store
        .persist_user_override(&ThemeOverride {
            roundness: Some(3.5),
            base_radius: Some(6.0),
            wallpaper: Some("/tmp/kylver-test-wp.png".to_owned()),
            wallpaper_fit: Some(WallpaperFit::Contain),
            typography: Some(TypeOverride {
                sans: Some("IBM Plex Sans".to_owned()),
                mono: Some("FiraCode Nerd Font".to_owned()),
                base_size: Some(14.0),
            }),
            transparency: Some(TransparencyOverride {
                enabled: Some(true),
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
                dock_use_at_rest: Some(false),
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
}

fn assert_unrelated_keys(user_path: &std::path::Path) {
    // Unrelated user keys and sections must survive intact.
    let raw = fs::read_to_string(user_path).expect("read updated theme.toml");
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
}

fn assert_wallpaper(snap: &ThemeSnapshot) {
    assert_eq!(
        snap.tokens.wallpaper.as_deref(),
        Some("/tmp/kylver-test-wp.png")
    );
    assert_eq!(snap.tokens.wallpaper_fit, WallpaperFit::Contain);
}

fn assert_opacity(snap: &ThemeSnapshot) {
    assert_eq!(snap.tokens.transparency.enabled, Some(true));
    assert!((snap.tokens.transparency.surface_opacity - 0.85).abs() < 1e-6);
    assert!((snap.tokens.transparency.raised_opacity - 0.90).abs() < 1e-6);
    assert!(!snap.tokens.transparency.frosted_glass);
}

fn assert_backdrop(snap: &ThemeSnapshot) {
    assert_eq!(snap.tokens.transparency.backdrop_blur, 12.0);
    assert!((snap.tokens.transparency.unfocused_multiplier - 1.25).abs() < 1e-6);
}

fn assert_glow(snap: &ThemeSnapshot) {
    assert_eq!(snap.tokens.effects.glow_blur, 28.0);
    assert_eq!(snap.tokens.effects.glow_enabled, Some(false));
    assert!(snap.tokens.effects.bar_glow);
}

#[test]
fn persist_user_wallpaper_update_leaves_wallpapers_toml_untouched_when_theme_toml_is_malformed() {
    let dir = TempDir::new().expect("tempdir");
    let theme_path = dir.path().join("theme.toml");
    let state_path = dir.path().join("wallpapers.toml");

    let initial_wallpapers = "[themes.nord]\npath = \"/wp/original.png\"\nfit = \"cover\"\n";
    fs::write(&state_path, initial_wallpapers).expect("write initial wallpapers.toml");
    fs::write(&theme_path, "preset = [unclosed\n").expect("write malformed theme.toml");

    let store = ThemeStore::load_from_paths_full(
        None,
        Some(theme_path),
        Vec::new(),
        Some(state_path.clone()),
        Vec::new(),
    );

    let err = store
        .persist_user_wallpaper_update("nord", true, |entry| {
            entry.path = "/wp/should-not-persist.png".to_owned();
            entry.fit = WallpaperFit::Stretch;
        })
        .expect_err("malformed theme.toml must fail");
    assert!(matches!(err, TokenError::InvalidToml(_)));

    let after = fs::read_to_string(&state_path).expect("read wallpapers.toml");
    assert_eq!(after, initial_wallpapers);
}

#[test]
fn persist_user_override_roundtrips_window_style_border_effect() {
    let dir = TempDir::new().expect("tempdir");
    let theme_path = dir.path().join("theme.toml");
    let store = ThemeStore::load_from_paths(None, Some(theme_path.clone()));

    let mut patch = ThemeOverride::default();
    patch
        .window_styles
        .get_or_insert_with(crate::WindowStylesOverride::default)
        .for_state_mut(crate::WindowStyleState::Focused)
        .border = Some(crate::BorderStyleOverride {
        enabled: Some(true),
        effect: Some(crate::BorderEffect::PlasmaLightning),
        ..crate::BorderStyleOverride::default()
    });
    store
        .persist_user_override(&patch)
        .expect("persist plasma border effect");

    let reloaded = ThemeStore::load_from_paths(None, Some(theme_path));
    let resolved = crate::resolve_window_style(
        crate::WindowStyleState::Focused,
        &reloaded.snapshot().tokens,
    );
    assert_eq!(resolved.border.effect, crate::BorderEffect::PlasmaLightning);
    assert!(resolved.border.is_visible());
}
