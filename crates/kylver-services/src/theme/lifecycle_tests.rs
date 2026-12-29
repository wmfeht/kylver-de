// SPDX-License-Identifier: MIT

use std::fs;
use tempfile::TempDir;

use kylver_tokens::{
    BorderStyleOverride, MonitorSelector, StyleColorRef, WallpaperFit, WallpaperMode,
    WindowStyleState, WindowStylesOverride, resolve_window_style,
};

use super::*;

fn setup_test_service() -> (TempDir, ThemeService) {
    let tmp = TempDir::new().expect("tempdir");
    let sys_dir = tmp.path().join("sys/kylver");
    let user_dir = tmp.path().join("config/kylver");
    let state_dir = tmp.path().join("state/kylver");
    fs::create_dir_all(sys_dir.join("themes")).expect("mkdir sys themes");
    fs::create_dir_all(sys_dir.join("wallpapers/everfjord")).expect("mkdir sys wallpapers");
    fs::create_dir_all(user_dir.join("themes")).expect("mkdir user themes");
    fs::create_dir_all(user_dir.join("wallpapers")).expect("mkdir user wallpapers");
    fs::create_dir_all(&state_dir).expect("mkdir state");

    fs::write(sys_dir.join("wallpapers/everfjord/dawn.png"), b"PNG-DAWN").expect("dawn");
    fs::write(sys_dir.join("wallpapers/everfjord/dusk.png"), b"PNG-DUSK").expect("dusk");

    let service = ThemeService::from_layers_full(
        vec![sys_dir.join("theme.toml")],
        Some(user_dir.join("theme.toml")),
        vec![sys_dir.join("themes"), user_dir.join("themes")],
        Some(state_dir.join("wallpapers.toml")),
        vec![user_dir.join("wallpapers"), sys_dir.join("wallpapers")],
    );
    (tmp, service)
}

#[test]
fn first_edit_creates_complete_personal_alias_and_noop_creates_nothing() {
    let (tmp, service) = setup_test_service();
    let alias_path = tmp.path().join("config/kylver/themes/everfjord.toml");

    // Submitting an unchanged value (including default window styles) must not create a user copy.
    let current = service.committed_snapshot();
    service
        .save_theme_patch(&ThemeOverride {
            roundness: Some(current.tokens.roundness),
            ..ThemeOverride::default()
        })
        .expect("noop save");
    let mut noop_ws = WindowStylesOverride::default();
    noop_ws.for_state_mut(WindowStyleState::Dragging).border = Some(BorderStyleOverride {
        color: Some(StyleColorRef::token("text.warning")),
        thickness: Some(3.0),
        edges: Some(kylver_tokens::BorderEdges::Top),
        ..BorderStyleOverride::default()
    });
    service
        .save_window_styles(&noop_ws)
        .expect("noop window styles save");
    assert!(!alias_path.exists());
    assert!(!service.is_modified_stock_alias("everfjord"));

    // Editing Dragging border color creates a full user copy marked Modified.
    let mut ws = WindowStylesOverride::default();
    ws.for_state_mut(WindowStyleState::Dragging).border = Some(BorderStyleOverride {
        color: Some(StyleColorRef::token("border.accent")),
        ..BorderStyleOverride::default()
    });
    let updated = service.save_window_styles(&ws).expect("save window styles");
    assert!(alias_path.exists());
    assert!(service.is_modified_stock_alias("everfjord"));
    assert_eq!(updated.tokens.origin_stock.as_deref(), Some("everfjord"));

    let resolved = resolve_window_style(WindowStyleState::Dragging, &updated.tokens);
    assert_eq!(
        resolved.border.color_ref,
        StyleColorRef::token("border.accent")
    );

    // Only one library entry appears, marked Modified.
    let entries = service.list_theme_entries();
    let everfjord_entries: Vec<_> = entries.iter().filter(|e| e.slug == "everfjord").collect();
    assert_eq!(everfjord_entries.len(), 1);
    assert_eq!(everfjord_entries[0].ownership, ThemeOwnership::Modified);

    // Switching away to tokyo-night loads tokyo-night's own styles, and switching back restores alias.
    let tn = service
        .apply_preset("tokyo-night")
        .expect("switch tokyo-night");
    assert_eq!(
        resolve_window_style(WindowStyleState::Dragging, &tn.tokens)
            .border
            .color_ref,
        StyleColorRef::hex_rgb(0xc7, 0xa9, 0xff)
    );
    let back = service
        .apply_preset("everfjord")
        .expect("switch back to everfjord");
    assert_eq!(
        resolve_window_style(WindowStyleState::Dragging, &back.tokens)
            .border
            .color_ref,
        StyleColorRef::token("border.accent")
    );
}

#[test]
fn clone_copies_all_bundled_wallpapers_and_survives_source_reset() {
    let (tmp, service) = setup_test_service();
    let dawn_sys = tmp.path().join("sys/kylver/wallpapers/everfjord/dawn.png");

    // Set a per-monitor wallpaper on everfjord and make an edit so everfjord is Modified.
    service
        .set_wallpaper_mode(WallpaperMode::PerMonitor)
        .expect("set mode");
    service
        .set_wallpaper_targeted(
            dawn_sys.to_str().expect("utf-8 dawn wallpaper path"),
            Some(WallpaperFit::Contain),
            Some("DP-1"),
            None,
        )
        .expect("set monitor wp");
    let mut ws = WindowStylesOverride::default();
    ws.for_state_mut(WindowStyleState::Dragging).border = Some(BorderStyleOverride {
        color: Some(StyleColorRef::hex_rgb(0xc5, 0xa3, 0xff)),
        ..BorderStyleOverride::default()
    });
    service.save_window_styles(&ws).expect("modify everfjord");

    // Clone the modified theme.
    let (clone_slug, cloned_snap) = service
        .clone_theme("everfjord", "Everfjord Studio")
        .expect("clone theme");
    assert_eq!(clone_slug, "everfjord-studio");
    assert_eq!(cloned_snap.active_preset, "everfjord-studio");
    assert_eq!(cloned_snap.tokens.name, "Everfjord Studio");
    assert_eq!(cloned_snap.tokens.origin_stock, None);
    assert_eq!(cloned_snap.tokens.cloned_from.as_deref(), Some("Everfjord"));

    // Both bundled wallpapers (including unused dusk.png) were copied exactly once (no duplicates).
    let clone_wp_dir = tmp.path().join("config/kylver/wallpapers/everfjord-studio");
    let copied_count = fs::read_dir(&clone_wp_dir)
        .expect("read clone wp dir")
        .count();
    assert_eq!(copied_count, 2);
    assert!(clone_wp_dir.join("dawn.png").is_file());
    assert!(clone_wp_dir.join("dusk.png").is_file());
    assert_eq!(cloned_snap.wallpaper_config.mode, WallpaperMode::PerMonitor);
    let dp1 = cloned_snap
        .wallpaper_config
        .outputs
        .iter()
        .find(|o| o.monitor == MonitorSelector::by_connector("DP-1"))
        .expect("DP-1 selection copied");
    assert!(dp1.path.contains("everfjord-studio"));
    assert_eq!(dp1.fit, WallpaperFit::Contain);

    assert_clone_survives_source_reset(&tmp, &service, &clone_wp_dir);
}

fn assert_clone_survives_source_reset(
    tmp: &TempDir,
    service: &ThemeService,
    clone_wp_dir: &std::path::Path,
) {
    let err = service
        .clone_theme("everfjord", "everfjord_studio")
        .expect_err("duplicate slug must fail");
    assert!(err.to_string().contains("already exists"));

    let restored = service
        .reset_theme_to_stock("everfjord")
        .expect("reset everfjord");
    assert!(!service.is_modified_stock_alias("everfjord"));
    assert!(
        !tmp.path()
            .join("config/kylver/themes/everfjord.toml")
            .exists()
    );
    assert!(clone_wp_dir.join("dawn.png").is_file());
    assert!(clone_wp_dir.join("dusk.png").is_file());
    assert!(
        tmp.path()
            .join("config/kylver/themes/everfjord-studio.toml")
            .is_file()
    );
    assert_eq!(restored.active_preset, "everfjord-studio");

    let stock = service
        .apply_preset("everfjord")
        .expect("switch to stock everfjord");
    assert_eq!(
        resolve_window_style(WindowStyleState::Dragging, &stock.tokens)
            .border
            .color_ref,
        StyleColorRef::token("text.warning")
    );
}

#[test]
fn persist_active_theme_copy_refuses_to_overwrite_invalid_theme_toml() {
    let (tmp, service) = setup_test_service();
    let user_theme = tmp.path().join("config/kylver/theme.toml");
    let invalid = "preset = \"everfjord\"\nwallpaper_fit = \"tiled\"\n";
    fs::write(&user_theme, invalid).expect("write invalid theme.toml");
    let _ = service.reload();

    let err = service
        .save_theme_patch(&ThemeOverride {
            roundness: Some(1.6),
            ..ThemeOverride::default()
        })
        .expect_err("must refuse overwriting invalid theme.toml");
    assert!(err.to_string().contains("theme.toml"), "{err}");
    assert_eq!(fs::read_to_string(&user_theme).expect("read"), invalid);

    fs::remove_file(&user_theme).expect("remove invalid user theme.toml");
    let alias_path = tmp.path().join("config/kylver/themes/everfjord.toml");
    let invalid_alias = "roundness = \"invalid\"\n";
    fs::write(&alias_path, invalid_alias).expect("write invalid alias");
    let alias_err = service
        .save_theme_patch(&ThemeOverride {
            roundness: Some(1.6),
            ..ThemeOverride::default()
        })
        .expect_err("must refuse overwriting invalid alias file");
    assert!(alias_err.to_string().contains("everfjord.toml"));
    assert_eq!(
        fs::read_to_string(&alias_path).expect("read alias"),
        invalid_alias
    );
}

#[test]
fn save_bar_background_color_persists_switches_and_resets_to_theme_default() {
    let (tmp, service) = setup_test_service();
    let alias_path = tmp.path().join("config/kylver/themes/everfjord.toml");

    // Resetting when already None is a no-op and creates no alias copy.
    service
        .save_bar_background_color(None)
        .expect("noop clear bar bg");
    assert!(!alias_path.exists());

    // Saving a theme token color persists across reloads and creates an alias copy.
    let token_ref = StyleColorRef::token("surface.elevated");
    let saved = service
        .save_bar_background_color(Some(&token_ref))
        .expect("save token bar bg");
    assert_eq!(saved.tokens.bar_background_color, Some(token_ref.clone()));
    assert!(alias_path.exists());
    assert_eq!(
        service.reload().tokens.bar_background_color,
        Some(token_ref.clone())
    );

    // Switching themes keeps each theme's bar background independent.
    let tn = service
        .apply_preset("tokyo-night")
        .expect("switch to tokyo-night");
    assert_eq!(tn.tokens.bar_background_color, None);

    // Returning to everfjord restores its saved token color.
    let back = service
        .apply_preset("everfjord")
        .expect("switch back to everfjord");
    assert_eq!(back.tokens.bar_background_color, Some(token_ref));

    // Saving a custom hex color updates and persists cleanly.
    let hex_ref = StyleColorRef::hex_rgb(0xF4, 0xF6, 0xFA);
    let updated = service
        .save_bar_background_color(Some(&hex_ref))
        .expect("save hex bar bg");
    assert_eq!(updated.tokens.bar_background_color, Some(hex_ref.clone()));
    assert_eq!(service.reload().tokens.bar_background_color, Some(hex_ref));

    // Resetting to None clears the override and persists cleanly.
    let reset = service
        .save_bar_background_color(None)
        .expect("reset bar bg to default");
    assert_eq!(reset.tokens.bar_background_color, None);
    assert_eq!(service.reload().tokens.bar_background_color, None);

    // Direct user theme.toml override with hex color loads cleanly.
    let user_theme = tmp.path().join("config/kylver/theme.toml");
    fs::write(
        &user_theme,
        "preset = \"everfjord\"\nbar_background_color = \"#123456\"\n",
    )
    .expect("write theme.toml");
    assert_eq!(
        service.reload().tokens.bar_background_color,
        Some(StyleColorRef::hex_rgb(0x12, 0x34, 0x56))
    );
}
