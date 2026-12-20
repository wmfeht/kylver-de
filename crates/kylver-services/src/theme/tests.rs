// SPDX-License-Identifier: MIT

use std::fs;

use super::*;

mod catalog;
mod preview;
mod removal;

#[test]
fn applies_toml_overrides_and_presets_cleanly() {
    let svc = ThemeService::offline();
    let initial = svc.snapshot();
    assert_eq!(initial.active_preset, DEFAULT_PRESET_NAME);

    let after_preset = svc.apply_preset("tokyo-night").expect("apply preset");
    assert_eq!(after_preset.active_preset, "tokyo-night");
    assert!(after_preset.revision > initial.revision);

    let after_toml = svc
        .apply_toml("roundness = 150\n[surface]\naccent = \"#ff55aa\"\n")
        .expect("apply toml");
    assert!((after_toml.tokens.roundness - 1.5).abs() < 1e-6);
    assert_eq!(after_toml.tokens.surface.accent.to_hex_rgb(), "#ff55aa");
    assert_invalid_updates_rejected(&svc);
}

fn assert_invalid_updates_rejected(svc: &ThemeService) {
    assert!(svc.apply_toml("[[[invalid").is_err());
    assert!(svc.apply_preset("no-such-preset").is_err());
}

#[test]
fn reloads_from_explicit_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    let user_path = dir.path().join("theme.toml");
    fs::write(&user_path, "preset = \"nord\"\n").expect("write nord");

    let svc = ThemeService::from_paths(None, Some(user_path.clone()));
    assert_eq!(svc.snapshot().active_preset, "nord");

    fs::write(&user_path, "preset = \"gruvbox-dark\"\n").expect("write gruvbox");
    let reloaded = svc.reload();
    assert_eq!(reloaded.active_preset, "gruvbox-dark");

    // Custom named theme in sibling `themes/` directory is discovered and persisted on apply.
    let themes_dir = dir.path().join("themes");
    fs::create_dir_all(&themes_dir).expect("mkdir themes");
    fs::write(
        themes_dir.join("everforest.toml"),
        "name = \"everforest\"\ndecoration = \"everforest\"\n[surface]\naccent = \"#7fbbb3\"\n",
    )
    .expect("write everforest");

    assert!(svc.available_themes().contains(&"everforest".to_owned()));
    let applied = svc.apply_preset("everforest").expect("apply everforest");
    assert_eq!(applied.active_preset, "everforest");
    assert_eq!(applied.tokens.decoration, "everforest");
    assert_eq!(applied.tokens.surface.accent.to_hex_rgb(), "#7fbbb3");
    let persisted = fs::read_to_string(&user_path).expect("read persisted theme.toml");
    assert!(persisted.contains("preset = \"everforest\""));
}

#[test]
fn load_default_with_env_layers_xdg_data_dirs_data_home_and_user_config() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sys_share = dir.path().join("usr/share");
    let home = dir.path().join("home/alice");
    let data_home = home.join(".local/share");
    let config_home = home.join(".config");

    let sys_kylver = sys_share.join("kylver");
    let data_kylver = data_home.join("kylver");
    let cfg_kylver = config_home.join("kylver");
    fs::create_dir_all(sys_kylver.join("themes")).expect("mkdir sys");
    fs::create_dir_all(data_kylver.join("themes")).expect("mkdir data");
    fs::create_dir_all(&cfg_kylver).expect("mkdir cfg");

    fs::write(
        sys_kylver.join("theme.toml"),
        "preset = \"tokyo-night\"\n[space]\nbar_height = 38.0\n",
    )
    .expect("write sys theme.toml");
    fs::write(data_kylver.join("theme.toml"), "roundness = 160\n").expect("write data theme.toml");
    fs::write(
        cfg_kylver.join("theme.toml"),
        "[surface]\naccent = \"#aa55ff\"\n",
    )
    .expect("write cfg theme.toml");

    let env = kylver_tokens::XdgEnv {
        home: Some(home),
        xdg_data_dirs: Some(sys_share.display().to_string()),
        ..kylver_tokens::XdgEnv::default()
    };

    let svc = ThemeService::load_default_with_env(&env);
    let snap = svc.snapshot();
    assert_eq!(snap.active_preset, "tokyo-night");
    assert_eq!(snap.tokens.space.bar_height, 38.0);
    assert_user_overrides(&snap.tokens);
    for layer in [sys_kylver, data_kylver, cfg_kylver] {
        assert!(svc.watched_paths().contains(&layer.join("theme.toml")));
    }
}

fn assert_user_overrides(tokens: &SemanticTokens) {
    assert!((tokens.roundness - 1.6).abs() < 1e-6);
    assert_eq!(tokens.surface.accent.to_hex_rgb(), "#aa55ff");
}

#[test]
fn reload_theme_does_not_notify_theme_slice_when_theme_is_unchanged() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_dir = dir.path().join("config");
    fs::create_dir_all(&cfg_dir).expect("mkdir config");
    fs::write(cfg_dir.join("theme.toml"), "preset = \"nord\"\n").expect("write theme.toml");

    let paths = crate::ServicePaths::in_dir(dir.path());
    let hub = crate::ServiceHub::with_paths(paths);

    let theme_events = Arc::new(AtomicUsize::new(0));
    let theme_events_cb = Arc::clone(&theme_events);
    hub.subscribe_slices(&[crate::ServiceSlice::Theme], move |_| {
        theme_events_cb.fetch_add(1, Ordering::AcqRel);
    });

    // Reloading with identical disk state must not broadcast Theme slice changes.
    let _ = hub.reload_theme();
    assert_eq!(
        theme_events.load(Ordering::Acquire),
        0,
        "unchanged reload_theme must not notify Theme subscribers"
    );

    // Changing the active preset on disk must broadcast once.
    fs::write(cfg_dir.join("theme.toml"), "preset = \"tokyo-night\"\n").expect("update theme.toml");
    let _ = hub.reload_theme();
    assert_eq!(
        theme_events.load(Ordering::Acquire),
        1,
        "changed reload_theme must notify Theme subscribers"
    );
}
