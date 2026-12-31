// SPDX-License-Identifier: MIT

use super::*;
use kylver_tokens::ThemeTone;

#[test]
fn reload_syncs_committed_changes_even_when_the_shell_already_previews_them() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = ServicePaths::in_dir(dir.path());
    let theme_path = paths.user_theme.clone().expect("user theme");
    let hub = ServiceHub::with_paths(paths);
    hub.apply_theme_preset("nord").expect("set nord");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    *hub.inner.sync_trigger_tx.lock().expect("sync trigger") = Some(tx);
    hub.update_config(|cfg| {
        cfg.theme_variants
            .insert("kylver-light".into(), ThemeTone::Contrast);
    })
    .expect("save variant");
    hub.preview_theme_preset(Some("kylver-light"))
        .expect("preview");
    hub.reload_theme();
    assert!(rx.try_recv().is_err(), "discarding a preview must not sync");

    let preview = hub
        .preview_theme_preset(Some("kylver-light"))
        .expect("preview again");
    fs::write(theme_path, "preset = \"kylver-light\"\n").expect("commit preview");
    assert_eq!(hub.reload_theme(), preview);
    assert_eq!(rx.try_recv(), Ok(false));
    assert_eq!(
        hub.sync_runtime_inputs().tokens,
        preset_by_name("kylver-light").expect("base preset")
    );
}

#[test]
fn watcher_reload_preserves_preview_when_disk_unchanged_and_clears_when_disk_changes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = ServicePaths::in_dir(dir.path());
    let theme_path = paths.user_theme.clone().expect("user theme");
    fs::create_dir_all(theme_path.parent().expect("parent")).expect("mkdir");
    fs::write(&theme_path, "preset = \"nord\"\n").expect("write nord");

    let hub = ServiceHub::with_paths(paths);
    let _ = hub
        .preview_theme_preset(Some("tokyo-night"))
        .expect("preview tokyo-night");

    let (snap, changed) = hub.inner.reload_theme_from_watcher();
    assert!(!changed);
    assert_eq!(snap.active_preset, "tokyo-night");
    assert_eq!(hub.preview_theme_slug().as_deref(), Some("tokyo-night"));
    assert_eq!(hub.snapshot().theme.active_preset, "tokyo-night");

    fs::write(&theme_path, "preset = \"gruvbox-dark\"\n").expect("write gruvbox");
    let (snap, changed) = hub.inner.reload_theme_from_watcher();
    assert!(changed);
    assert_eq!(snap.active_preset, "gruvbox-dark");
    assert_eq!(hub.preview_theme_slug(), None);
    assert_eq!(hub.snapshot().theme.active_preset, "gruvbox-dark");
}

#[test]
fn shell_theme_variants_follow_previews_and_reload_without_tinting_sync_inputs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = ServicePaths::in_dir(dir.path());
    let hub = ServiceHub::with_paths(paths.clone());
    let base = hub.apply_theme_preset("nord").expect("set nord");
    let wakeups = count_wakeups(&hub, &[ServiceSlice::Theme]);
    hub.update_config(|cfg| {
        cfg.theme_variants.insert("nord".into(), ThemeTone::Darker);
        cfg.theme_variants
            .insert("kylver-light".into(), ThemeTone::Contrast);
    })
    .expect("save variants");
    let darker = hub.snapshot().theme;
    assert!(darker.revision > base.revision);
    assert_eq!(darker.tokens, base.tokens.with_tone(ThemeTone::Darker));
    let reloaded = hub.reload_theme();
    assert_eq!(reloaded, darker);
    assert_eq!(wakeups.load(Ordering::Acquire), 1);
    let restarted = ServiceHub::with_paths(paths);
    assert_eq!(restarted.snapshot().theme.tokens, darker.tokens);

    let preview = hub
        .preview_theme_preset(Some("kylver-light"))
        .expect("preview");
    let light = preset_by_name("kylver-light").expect("light preset");
    assert_eq!(preview.tokens, light.with_tone(ThemeTone::Contrast));
    assert_eq!(hub.inner.sync_runtime_inputs().tokens, base.tokens);
    let restored = hub.preview_theme_preset(None).expect("restore");
    assert_eq!(restored.tokens, darker.tokens);
    assert!(restored.revision > preview.revision);
    assert_eq!(wakeups.load(Ordering::Acquire), 3);

    hub.set_config(ShellConfig::default());
    assert_eq!(hub.snapshot().theme.tokens, base.tokens);
    hub.reload_config();
    assert_eq!(hub.snapshot().theme.tokens, darker.tokens);
    assert_eq!(wakeups.load(Ordering::Acquire), 5);
}

#[test]
fn service_hub_hot_reloads_shell_toml_and_persists_pins_in_tempdir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = ServicePaths::in_dir(dir.path());
    let app_dir = paths.app_dirs[0].clone();
    fs::create_dir_all(&app_dir).expect("mkdir apps");
    fs::write(
        app_dir.join("foot.desktop"),
        "[Desktop Entry]\nType=Application\nName=Foot\nExec=foot\n",
    )
    .expect("write foot.desktop");
    fs::write(
        app_dir.join("firefox.desktop"),
        "[Desktop Entry]\nType=Application\nName=Firefox\nExec=firefox %u\n",
    )
    .expect("write firefox.desktop");

    let config_path = paths
        .shell_config
        .clone()
        .expect("shell_config path present");
    let pins_path = paths.pins.clone().expect("pins path present");

    let hub = ServiceHub::with_paths(paths);
    assert_eq!(hub.snapshot().launcher.apps.len(), 2);
    // Default pins seeded automatically when pins.toml doesn't exist yet.
    assert!(hub.snapshot().launcher.pins.is_pinned("apps.foot"));

    assert!(hub.unpin_item("apps.foot").expect("unpin foot"));
    assert!(!hub.snapshot().launcher.pins.is_pinned("apps.foot"));
    assert!(pins_path.is_file());

    let config_hits = count_wakeups(&hub, &[ServiceSlice::Config]);

    hub.start_background_watchers();

    let next_cfg = ShellConfig {
        bar: BarConfig {
            position: BarPosition::Bottom,
            background: BarBackgroundMode::Glassy,
            floating: true,
            show_clock: true,
            show_window_title: false,
            bar_height_scale: 1.2,
            ..BarConfig::default()
        },
        launcher: LauncherConfig {
            max_recent: 12,
            show_open_windows: true,
            ..LauncherConfig::default()
        },
        ..ShellConfig::default()
    };
    next_cfg
        .save_atomic(&config_path)
        .expect("save shell.toml atomically");

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while config_hits.load(Ordering::Acquire) == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }

    assert!(
        config_hits.load(Ordering::Acquire) >= 1,
        "notify watcher must reload shell.toml"
    );
    assert_eq!(hub.snapshot().config, next_cfg);

    // Malformed TOML reload keeps last valid config.
    fs::write(&config_path, "[[[broken").expect("write malformed");
    assert_eq!(hub.reload_config(), next_cfg);

    hub.stop();
}

#[test]
fn service_hub_layers_system_and_user_shell_config_and_persists_only_to_user_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = ServicePaths::in_dir(dir.path());
    assert_eq!(
        paths.system_shell_configs,
        vec![dir.path().join("system/shell.toml")]
    );
    assert!(ServicePaths::offline().system_shell_configs.is_empty());

    let sys_cfg = dir.path().join("system/shell.toml");
    let user_cfg = dir.path().join("config/shell.toml");
    fs::create_dir_all(sys_cfg.parent().expect("sys parent")).expect("mkdir sys");
    fs::create_dir_all(user_cfg.parent().expect("user parent")).expect("mkdir user");
    let sys_content = "[bar]\nfloating = true\n\n[idle]\nlock_secs = 600\n";
    fs::write(&sys_cfg, sys_content).expect("write system shell.toml");
    fs::write(&user_cfg, "[bar]\nposition = \"bottom\"\n").expect("write user shell.toml");

    let hub = ServiceHub::with_paths(paths);
    let initial = hub.snapshot().config;
    assert!(initial.bar.floating);
    assert_eq!(initial.idle.lock_secs, 600);
    assert_eq!(initial.bar.position, BarPosition::Bottom);

    // Mutating via update_config persists ONLY to user_cfg; sys_cfg stays untouched.
    let updated = hub
        .update_config(|cfg| {
            cfg.bar.position = BarPosition::Left;
        })
        .expect("update_config");
    assert_eq!(updated.bar.position, BarPosition::Left);
    assert!(updated.bar.floating);
    assert_eq!(
        fs::read_to_string(&sys_cfg).expect("read system shell.toml"),
        sys_content
    );
    let user_written = fs::read_to_string(&user_cfg).expect("read user shell.toml");
    assert!(user_written.contains("position = \"left\""));
    assert!(!user_written.contains("floating"));
    assert!(!user_written.contains("lock_secs"));
}

#[test]
fn update_config_preserves_stash_overview_and_system_inheritance() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = ServicePaths::in_dir(dir.path());
    let sys_cfg = dir.path().join("system/shell.toml");
    let user_cfg = dir.path().join("config/shell.toml");
    fs::create_dir_all(sys_cfg.parent().expect("sys parent")).expect("mkdir sys");
    fs::create_dir_all(user_cfg.parent().expect("user parent")).expect("mkdir user");
    fs::write(
        &sys_cfg,
        "[bar]\nfloating = true\n\n[idle]\nlock_secs = 600\n",
    )
    .expect("write system shell.toml");
    fs::write(
        &user_cfg,
        "[stash]\nenable_freeze = false\nfreeze_grace_ms = 1200\nnever_suspend = [\"example.player\"]\nnever_freeze = [\"example.editor\"]\n[overview]\ncell_size = 190.0\nmax_ghost_cards = 0\n[launcher]\nbackdrop_dim = 36\n",
    )
    .expect("write user shell.toml");

    let hub = ServiceHub::with_paths(paths);
    let updated = hub
        .update_config(|cfg| cfg.launcher.backdrop_dim = 45)
        .expect("update_config");
    assert_eq!(updated.launcher.backdrop_dim, 45);
    assert!(updated.bar.floating);

    let written = fs::read_to_string(&user_cfg).expect("read user shell.toml");
    for expected in [
        "enable_freeze = false",
        "freeze_grace_ms = 1200",
        "never_suspend = [\"example.player\"]",
        "never_freeze = [\"example.editor\"]",
        "cell_size = 190.0",
        "max_ghost_cards = 0",
        "backdrop_dim = 45",
    ] {
        assert!(
            written.contains(expected),
            "missing `{expected}`:\n{written}"
        );
    }
    for omitted in ["[bar]", "[idle]"] {
        assert!(
            !written.contains(omitted),
            "unexpected `{omitted}`:\n{written}"
        );
    }
}

#[test]
fn update_config_reloads_prior_external_edits_into_snapshot() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = ServicePaths::in_dir(dir.path());
    let user_cfg = dir.path().join("config/shell.toml");
    fs::create_dir_all(user_cfg.parent().expect("user parent")).expect("mkdir user");
    fs::write(&user_cfg, "[launcher]\nbackdrop_dim = 36\n").expect("seed shell.toml");

    let hub = ServiceHub::with_paths(paths);
    assert_eq!(hub.snapshot().config.launcher.backdrop_dim, 36);
    assert!(!hub.snapshot().config.bar.floating);

    // Simulate an external writer updating a different key before update_config runs.
    fs::write(
        &user_cfg,
        "[launcher]\nbackdrop_dim = 36\n[bar]\nfloating = true\n",
    )
    .expect("external edit");

    let updated = hub
        .update_config(|cfg| cfg.launcher.backdrop_dim = 55)
        .expect("update_config");
    let snap_cfg = hub.snapshot().config;
    assert_eq!(
        (
            updated.launcher.backdrop_dim,
            updated.bar.floating,
            snap_cfg.launcher.backdrop_dim,
            snap_cfg.bar.floating,
        ),
        (55, true, 55, true)
    );
}

#[test]
fn service_hub_command_history_records_and_clears_offline_and_persisted() {
    // 1. Offline mode updates in-memory only and survives refresh_launcher().
    let offline = ServiceHub::offline();
    assert!(!offline.is_session_services_running());
    assert!(!offline.record_command_history("   ", false).expect("blank"));
    let rev0 = offline.snapshot().slices.launcher;
    assert!(
        offline
            .record_command_history("htop", true)
            .expect("record offline")
    );
    let snap1 = offline.snapshot();
    assert!(snap1.slices.launcher > rev0);
    assert_eq!(snap1.launcher.command_history.entries.len(), 1);
    assert_eq!(snap1.launcher.command_history.entries[0].command, "htop");
    assert!(snap1.launcher.command_history.entries[0].terminal);

    offline.refresh_launcher();
    assert_eq!(offline.snapshot().launcher.command_history.entries.len(), 1);

    let cleared = offline.clear_command_history().expect("clear offline");
    assert_eq!(cleared, 1);
    assert!(offline.snapshot().launcher.command_history.is_empty());

    // 2. in_dir mode persists to state/command-history.json atomically.
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let hist_path = paths
        .command_history
        .clone()
        .expect("in_dir command_history path");
    let hub = ServiceHub::with_paths(paths);
    assert!(
        hub.record_command_history("foot --title test", false)
            .expect("record persisted")
    );
    assert!(hist_path.is_file());
    let reloaded = CommandHistoryStore::load_from_path(&hist_path);
    assert_eq!(reloaded.entries.len(), 1);
    assert_eq!(reloaded.entries[0].command, "foot --title test");

    let cleared_disk = hub.clear_command_history().expect("clear persisted");
    assert_eq!(cleared_disk, 1);
    assert!(CommandHistoryStore::load_from_path(&hist_path).is_empty());
}

#[test]
fn service_hub_loads_switches_and_reloads_window_decoration_packs_live() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let bundled_decorations = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../decorations");
    let custom_decorations = tmp.path().join("custom-decorations");
    std::fs::create_dir_all(&custom_decorations).expect("mkdir custom decorations");

    let mut paths = ServicePaths::in_dir(tmp.path());
    paths.decoration_dirs = vec![bundled_decorations, custom_decorations.clone()];
    let hub = ServiceHub::with_paths(paths);

    let min_snap = check_bundled_packs(&hub);
    let user_pack_dir = write_custom_pack(&custom_decorations);
    let mut custom_tokens = min_snap.theme.tokens.clone();
    custom_tokens.decoration = "user.custom".to_owned();
    let custom_toml = toml::to_string_pretty(&custom_tokens).expect("serialize custom tokens");
    hub.apply_theme_toml(&custom_toml)
        .expect("apply custom pack");
    let custom_snap = hub.snapshot();
    assert_eq!(custom_snap.decoration.pack_id, "user.custom");
    assert_eq!(
        custom_snap.decoration.spec.borders[0].widths.max_width(),
        4.0
    );

    // Editing the pack on disk and invoking `reload_decorations` bumps the theme slice live.
    let rev_custom = custom_snap.slices.theme;
    std::fs::write(
        user_pack_dir.join("decoration.luau"),
        r#"
return {
    base = {
        border = { width = 6, color = "text.success" },
        shadows = {},
        glow = {},
    },
    rules = {},
}
"#,
    )
    .expect("update decoration.luau");
    let reloaded = hub.reload_decorations();
    assert_eq!(reloaded.spec.borders[0].widths.max_width(), 6.0);
    let after_reload = hub.snapshot();
    assert!(after_reload.slices.theme > rev_custom);
    assert_eq!(
        after_reload.decoration.spec.borders[0].widths.max_width(),
        6.0
    );

    hub.stop();
}

fn check_bundled_packs(hub: &ServiceHub) -> ShellSnapshot {
    // Initial snapshot resolves bundled `kylver.default`.
    let initial = hub.snapshot();
    assert_eq!(initial.decoration.pack_id, "kylver.default");
    assert!(initial.decoration.spec.enabled);
    assert!(initial.decoration.spec.borders.is_empty());
    assert_eq!(initial.decoration.spec.shadows.len(), 2);
    assert!(initial.decoration.spec.glows.is_empty());
    let rev_before = initial.slices.theme;

    // Switching to `kylver.neon` via `apply_theme_toml` updates decoration spec and bumps
    // `ServiceSlice::Theme` live.
    let mut neon_tokens = initial.theme.tokens.clone();
    neon_tokens.decoration = "kylver.neon".to_owned();
    let neon_toml = toml::to_string_pretty(&neon_tokens).expect("serialize neon tokens");
    hub.apply_theme_toml(&neon_toml)
        .expect("apply neon theme toml");
    let neon_snap = hub.snapshot();
    assert_eq!(neon_snap.decoration.pack_id, "kylver.neon");
    assert!(neon_snap.slices.theme > rev_before);
    assert!(matches!(
        neon_snap.decoration.spec.borders[0].paint,
        kylver_core::BorderPaint::Gradient(_)
    ));

    // Switching to `kylver.minimal` drops shadows and glows cleanly.
    let mut min_tokens = neon_snap.theme.tokens.clone();
    min_tokens.decoration = "kylver.minimal".to_owned();
    let min_toml = toml::to_string_pretty(&min_tokens).expect("serialize minimal tokens");
    hub.apply_theme_toml(&min_toml)
        .expect("apply minimal theme toml");
    let min_snap = hub.snapshot();
    assert_eq!(min_snap.decoration.pack_id, "kylver.minimal");
    assert!(min_snap.decoration.spec.shadows.is_empty());
    assert!(min_snap.decoration.spec.glows.is_empty());
    min_snap
}

fn write_custom_pack(custom_decorations: &Path) -> PathBuf {
    // Adding a custom pack on disk and reloading picks it up live without restart.
    let user_pack_dir = custom_decorations.join("custom");
    std::fs::create_dir_all(&user_pack_dir).expect("mkdir user pack");
    std::fs::write(
        user_pack_dir.join("manifest.toml"),
        r#"
id = "user.custom"
name = "Custom"
version = "0.1.0"
kind = "decoration"
entry = "decoration.luau"
"#,
    )
    .expect("write manifest");
    std::fs::write(
        user_pack_dir.join("decoration.luau"),
        r#"
return {
    base = {
        border = { width = 4, color = "border.danger" },
        shadows = {},
        glow = {},
    },
    rules = {},
}
"#,
    )
    .expect("write decoration.luau");
    user_pack_dir
}

fn two_outputs_snapshot() -> CompositorSnapshot {
    CompositorSnapshot {
        outputs: vec![
            kylver_protocol::ipc::OutputSummary {
                name: "DP-1".to_owned(),
                width: 1920,
                height: 1080,
                x: 0,
                enabled: true,
                ..kylver_protocol::ipc::OutputSummary::default()
            },
            kylver_protocol::ipc::OutputSummary {
                name: "eDP-1".to_owned(),
                width: 1920,
                height: 1080,
                x: 1920,
                enabled: true,
                ..kylver_protocol::ipc::OutputSummary::default()
            },
        ],
        ..CompositorSnapshot::default()
    }
}

struct WallpaperReloadFixture {
    _dir: tempfile::TempDir,
    hub: ServiceHub,
    writer: ServiceHub,
    wakeups: Arc<AtomicUsize>,
    rx: tokio::sync::mpsc::UnboundedReceiver<bool>,
    wp_a: String,
    wp_b: String,
    wp_span: String,
}

impl WallpaperReloadFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ServicePaths::in_dir(dir.path());
        let wp_dir = paths.wallpaper_dirs[0].clone();
        fs::create_dir_all(&wp_dir).expect("mkdir wallpapers");
        let make = |name: &str| {
            let path = wp_dir.join(name);
            fs::write(&path, name.as_bytes()).expect("write wallpaper");
            path.to_string_lossy().into_owned()
        };
        let (wp_a, wp_b, wp_span) = (make("a.png"), make("b.png"), make("span.png"));
        let hub = ServiceHub::with_paths(paths.clone());
        hub.apply_theme_preset("nord").expect("set nord");
        hub.update_compositor_snapshot(two_outputs_snapshot());
        hub.set_wallpaper(&wp_a, None).expect("set default a");
        let writer = ServiceHub::with_paths(paths);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        *hub.inner.sync_trigger_tx.lock().expect("sync trigger") = Some(tx);
        let wakeups = count_wakeups(&hub, &[ServiceSlice::Theme]);
        Self {
            _dir: dir,
            hub,
            writer,
            wakeups,
            rx,
            wp_a,
            wp_b,
            wp_span,
        }
    }

    fn reload_and_check(&mut self, expected_wakeups: usize, mode: kylver_tokens::WallpaperMode) {
        self.hub.reload_theme();
        assert_eq!(
            (
                self.hub.wallpaper_mode(),
                self.hub.wallpaper_outputs().mode,
                self.wakeups.load(Ordering::Acquire),
                self.rx.try_recv(),
            ),
            (mode, mode.as_str().to_owned(), expected_wakeups, Ok(false))
        );
    }
}

#[test]
fn reload_theme_updates_wallpaper_outputs_when_only_wallpaper_config_changes() {
    use kylver_tokens::WallpaperMode;
    let mut f = WallpaperReloadFixture::new();
    let base_tokens = f.hub.snapshot().theme.tokens;

    f.writer
        .set_wallpaper_mode(WallpaperMode::PerMonitor)
        .expect("writer per-monitor");
    f.reload_and_check(1, WallpaperMode::PerMonitor);
    assert_eq!(f.hub.snapshot().theme.tokens, base_tokens);

    f.writer
        .set_wallpaper_targeted(
            &f.wp_b,
            None,
            Some("eDP-1"),
            Some(WallpaperMode::PerMonitor),
        )
        .expect("writer override edp-1");
    f.reload_and_check(2, WallpaperMode::PerMonitor);
    let info = f.hub.wallpaper_outputs();
    assert_eq!(
        (
            info.outputs[0].wallpaper.as_deref(),
            info.outputs[0].source.as_str(),
            info.outputs[1].wallpaper.as_deref(),
            info.outputs[1].source.as_str(),
        ),
        (
            Some(f.wp_a.as_str()),
            "fallback",
            Some(f.wp_b.as_str()),
            "override",
        )
    );

    f.writer
        .set_wallpaper_targeted(&f.wp_span, None, None, Some(WallpaperMode::Span))
        .expect("writer span");
    f.reload_and_check(3, WallpaperMode::Span);
    assert_eq!(
        f.hub.wallpaper_outputs().span_wallpaper.as_deref(),
        Some(f.wp_span.as_str())
    );
}
