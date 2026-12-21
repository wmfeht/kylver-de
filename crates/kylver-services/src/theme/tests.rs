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

#[test]
fn import_wallpaper_copies_deduplicates_avoids_clobber_and_validates() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src_dir = dir.path().join("downloads");
    let lib_dir = dir.path().join("config/kylver/wallpapers");
    fs::create_dir_all(&src_dir).expect("mkdir src");

    let src = src_dir.join("lake.png");
    fs::write(&src, b"png-data-one").expect("write lake.png");

    let imported = super::import_wallpaper_to_dir(&src, &lib_dir).expect("import first");
    assert_eq!(
        imported.parent(),
        Some(lib_dir.canonicalize().expect("canon lib").as_path())
    );
    assert_eq!(fs::read(&imported).expect("read imported"), b"png-data-one");

    // Re-importing the exact same content returns the existing copy without creating duplicates.
    let repeat = super::import_wallpaper_to_dir(&src, &lib_dir).expect("import repeat");
    assert_eq!(repeat, imported);

    // Importing a file already inside the library returns it in place.
    let in_place = super::import_wallpaper_to_dir(&imported, &lib_dir).expect("import in place");
    assert_eq!(in_place, imported);

    // Moving/removing the original leaves the copied library file intact.
    fs::remove_file(&src).expect("remove source");
    assert_eq!(fs::read(&imported).expect("still present"), b"png-data-one");

    // A different file with the same name gets a unique suffix instead of overwriting.
    let other = src_dir.join("lake.png");
    fs::write(&other, b"png-data-two").expect("write different lake.png");
    let second = super::import_wallpaper_to_dir(&other, &lib_dir).expect("import second");
    assert_ne!(second, imported);
    assert_eq!(
        fs::read(&imported).expect("first unchanged"),
        b"png-data-one"
    );
    assert_eq!(fs::read(&second).expect("second written"), b"png-data-two");

    // Unsupported extension is rejected cleanly.
    let txt = src_dir.join("notes.txt");
    fs::write(&txt, b"hello").expect("write txt");
    assert!(super::import_wallpaper_to_dir(&txt, &lib_dir).is_err());
}

#[test]
fn decode_file_uri_handles_escapes_localhost_and_rejects_invalid() {
    use super::decode_file_uri;
    use std::path::PathBuf;

    assert_eq!(
        decode_file_uri("file:///home/user/My%20Walls/sunset%231.png"),
        Some(PathBuf::from("/home/user/My Walls/sunset#1.png"))
    );
    assert_eq!(
        decode_file_uri("file://localhost/tmp/wall.webp"),
        Some(PathBuf::from("/tmp/wall.webp"))
    );
    assert_eq!(decode_file_uri("file://evil.example/a.png"), None);
    assert_eq!(decode_file_uri("https://example.com/a.png"), None);
    assert_eq!(decode_file_uri("file:///tmp/bad%00name.png"), None);
    assert_eq!(decode_file_uri("file:///tmp/trailing%2"), None);
}

#[test]
fn service_hub_wallpaper_dirs_and_watcher_refresh_when_image_arrives() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().expect("tempdir");
    let custom_cfg = dir.path().join("custom-cfg/kylver/wallpapers");
    let custom_pics = dir.path().join("MyPictures/Wallpapers");
    let sys_dir = PathBuf::from(super::SYSTEM_WALLPAPERS_DIR);

    let mut paths = crate::ServicePaths::in_dir(dir.path());
    paths.wallpaper_dirs = vec![custom_cfg.clone(), custom_pics.clone(), sys_dir.clone()];

    let hub = crate::ServiceHub::with_paths(paths);
    assert_eq!(
        hub.wallpaper_dirs(),
        vec![custom_cfg.clone(), custom_pics.clone(), sys_dir]
    );
    assert_eq!(
        hub.user_wallpaper_dirs(),
        vec![custom_cfg.clone(), custom_pics.clone()]
    );
    assert_eq!(hub.primary_wallpaper_dir(), Some(custom_cfg.clone()));

    let theme_events = Arc::new(AtomicUsize::new(0));
    let theme_events_cb = Arc::clone(&theme_events);
    hub.subscribe_slices(&[crate::ServiceSlice::Theme], move |_| {
        theme_events_cb.fetch_add(1, Ordering::AcqRel);
    });
    hub.start_background_watchers();

    // Create the missing primary wallpaper dir and add an image; watcher must notify Theme slice.
    fs::create_dir_all(&custom_cfg).expect("create custom_cfg");
    let img_path = custom_cfg.join("arrival.png");
    fs::write(&img_path, b"fake-png").expect("write arrival.png");

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if theme_events.load(Ordering::Acquire) > 0 && hub.list_wallpapers(None, false).len() == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    assert!(
        theme_events.load(Ordering::Acquire) >= 1,
        "adding a wallpaper image must notify ServiceSlice::Theme subscribers"
    );
    assert_eq!(hub.list_wallpapers(None, false).len(), 1);
    hub.stop();
}
